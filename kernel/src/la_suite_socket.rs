// SPDX-License-Identifier: GPL-3.0-only
//! Retry a blocked socket syscall on the boot hart without retaining VFS borrows.
use super::{State, Task, UserMemory, constant_clock};
use crate::vfs::{FileState, rv_socket::Attempt};

pub(super) enum Step {
    Complete,
    Yield,
    Blocked,
    Reply(crate::ipv4::SocketId),
    Datagram(crate::ipv4::udp::Sent),
    Batch(alloc::vec::Vec<crate::ipv4::udp::Sent>),
}

impl super::Tasks<'_> {
    pub(super) fn wake_socket_readers(&mut self, receiver: crate::ipv4::SocketId) -> bool {
        let mut woke = false;
        for slot in self.used_slots() {
            let task = &mut self.slots[slot];
            // A signal handler can itself sleep while the original read is
            // restartable. Match the interrupted PC/SP as well as the socket.
            if matches!(task.state, State::Sleeping(_))
                && task.retrying_socket()
                && matches!(task.context.regs[11], 63 | 65 | 207 | 212 | 243)
                && task.socket_wait.is_some_and(|w| w.socket == receiver)
            {
                task.make_ready();
                woke = true;
            }
        }
        woke
    }
}

#[derive(Clone, Copy)]
pub(super) struct Retry {
    socket: crate::ipv4::SocketId,
    tcp_send: Option<bool>,
    progress: usize,
    end: u64,
    pc: usize,
    sp: usize,
}

impl Task {
    pub(super) fn receive_result(&mut self, error: isize) -> isize {
        if self.context.regs[11] == 243
            && let Some(batch) = self.receive_batch.take()
            && batch.done > 0
        {
            return batch.done as isize;
        }
        error
    }

    // A restartable wait may still be saved while a handler is executing.
    // Do not advance the handler's PC or borrow the interrupted socket there.
    pub(super) fn retrying_socket(&self) -> bool {
        self.socket_wait
            .is_some_and(|w| w.pc == self.context.pc && w.sp == self.context.regs[3])
    }

    pub(super) fn socket_changed(&mut self) -> bool {
        if !self.retrying_socket() {
            return false;
        }
        let Some(w) = self.socket_wait.as_mut() else {
            return false;
        };
        let Some(send) = w.tcp_send else { return false };
        let now = crate::ipv4::tcp::local_progress();
        if w.progress == now {
            return false;
        }
        w.progress = now;
        crate::ipv4::tcp::retry_ready(w.socket, send)
    }

    pub(super) fn try_socket(
        &mut self,
        files: &mut FileState,
        call: usize,
        args: [usize; 6],
        hz: u64,
        tgid: usize,
    ) -> Option<Step> {
        if !matches!(call, 63..=66 | 198 | 200..=212 | 242 | 243 | 269) {
            return None;
        }
        let previous = if self.retrying_socket() {
            self.socket_wait.take()
        } else {
            None
        };
        let expected = previous.map(|w| w.socket);
        let result = if call == 243 {
            let batch = self.receive_batch.get_or_insert_default();
            let result =
                files.receive_many::<UserMemory>(args, expected, batch, hz, constant_clock::ticks);
            if matches!(result, Ok(Some(Attempt::Done(_)))) {
                self.receive_batch = None;
            }
            result
        } else if matches!(call, 206 | 207)
            && args[4] != 0
            // SAFETY: PLV3 is stopped and this task's mappings are pinned.
            // A blocking result saves the socket ID, never a page pointer.
            && let Some(done) = unsafe {
                files.addressed_datagram(call, args, expected, super::socket_buffer)
            }
        {
            done
        } else {
            files.socket_call::<UserMemory>(call, args, expected)
        };
        match result {
            Ok(None) => return None,
            Ok(Some(Attempt::Done(n))) => {
                self.complete_syscall(n as isize);
                if matches!(call, 64 | 66 | 206 | 211)
                    && (1..=4096).contains(&n)
                    && let Some(receiver) = files.reply_reader(args[0], n)
                {
                    return Some(Step::Reply(receiver));
                }
            }
            Ok(Some(Attempt::Yield(n))) => {
                self.complete_syscall(n as isize);
                return Some(Step::Yield);
            }
            Ok(Some(Attempt::Batch(n, datagrams))) => {
                self.complete_syscall(n as isize);
                return Some(Step::Batch(datagrams));
            }
            Ok(Some(Attempt::Datagram(sent))) => {
                self.complete_syscall(sent.bytes as isize);
                return Some(Step::Datagram(sent));
            }
            Ok(Some(Attempt::WaitLocal(generation))) => {
                self.save_unix_wait(files, call, &args);
                if call == 243
                    && let Some(end) = self.receive_batch.and_then(|b| b.end)
                {
                    self.state = State::LeaseWait {
                        seen: generation,
                        deadline: end,
                    };
                    return Some(Step::Blocked);
                }
                self.state = files
                    .local_io_wait(call, args[0])
                    .map_or(State::PipeWait(generation), State::LocalIoWait);
                return Some(Step::Blocked);
            }
            Err(errno) => {
                let flags = match call {
                    206 | 269 => args[3],
                    211 => args[2], // sendmsg
                    _ => 0,
                };
                if errno == -32 && flags & 0x4000 == 0 {
                    let _ = self
                        .signals
                        .send(13, super::SignalInfo::process(tgid), true);
                }
                let rc = self.receive_result(errno);
                self.complete_syscall(rc);
            }
            Ok(Some(Attempt::Wait {
                socket,
                tcp_send,
                timeout_us,
            })) => {
                let now = constant_clock::ticks();
                let end = previous.map(|w| w.end).unwrap_or_else(|| {
                    timeout_us.map_or(u64::MAX, |us| {
                        let ticks = (u128::from(us) * u128::from(hz)).div_ceil(1_000_000);
                        now.saturating_add(ticks.min(u128::from(u64::MAX)) as u64)
                    })
                });
                let end = if call == 243 {
                    self.receive_batch
                        .and_then(|b| b.end)
                        .map_or(end, |d| d.min(end))
                } else {
                    end
                };
                if now < end {
                    self.socket_wait = Some(Retry {
                        socket,
                        tcp_send,
                        progress: crate::ipv4::tcp::local_progress(),
                        end,
                        pc: self.context.pc,
                        sp: self.context.regs[3],
                    });
                    self.state = State::Sleeping(end.min(now.saturating_add((hz / 1000).max(1))));
                    return Some(Step::Blocked);
                }
                let rc = self.receive_result(if call == 203 { -115 } else { -11 });
                self.complete_syscall(rc);
            }
        }
        Some(Step::Complete)
    }
}
