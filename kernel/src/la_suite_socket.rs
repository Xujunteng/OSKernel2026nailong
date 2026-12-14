// SPDX-License-Identifier: GPL-3.0-only
//! Retry a blocked socket syscall on the boot hart without retaining VFS borrows.
use super::{State, Task, UserMemory, constant_clock};
use crate::vfs::{FileState, rv_socket::Attempt};

#[derive(Clone, Copy)]
pub(super) struct Retry {
    socket: crate::ipv4::SocketId,
    end: u64,
    pc: usize,
    sp: usize,
}

impl Task {
    // A restartable wait may still be saved while a handler is executing.
    // Do not advance the handler's PC or borrow the interrupted socket there.
    pub(super) fn retrying_socket(&self) -> bool {
        self.socket_wait
            .is_some_and(|w| w.pc == self.context.pc && w.sp == self.context.regs[3])
    }

    pub(super) fn try_socket(
        &mut self,
        files: &mut FileState,
        call: usize,
        args: [usize; 6],
        hz: u64,
        tgid: usize,
    ) -> Option<bool> {
        if !matches!(call, 63..=66 | 198 | 200..=210 | 242) {
            return None;
        }
        let previous = if self.retrying_socket() {
            self.socket_wait.take()
        } else {
            None
        };
        let result = files.socket_call::<UserMemory>(call, args, previous.map(|w| w.socket));
        match result {
            Ok(None) => return None,
            Ok(Some(Attempt::Done(n))) => self.complete_syscall(n as isize),
            Ok(Some(Attempt::WaitLocal(generation))) => {
                self.state = files
                    .local_io_wait(call, args[0])
                    .map_or(State::PipeWait(generation), State::LocalIoWait);
                return Some(false);
            }
            Err(errno) => {
                if errno == -32 && (call != 206 || args[3] & 0x4000 == 0) {
                    let _ = self
                        .signals
                        .send(13, super::SignalInfo::process(tgid), true);
                }
                self.complete_syscall(errno);
            }
            Ok(Some(Attempt::Wait { socket, timeout_us })) => {
                let now = constant_clock::ticks();
                let end = previous.map(|w| w.end).unwrap_or_else(|| {
                    timeout_us.map_or(u64::MAX, |us| {
                        let ticks = (u128::from(us) * u128::from(hz)).div_ceil(1_000_000);
                        now.saturating_add(ticks.min(u128::from(u64::MAX)) as u64)
                    })
                });
                if now < end {
                    self.socket_wait = Some(Retry {
                        socket,
                        end,
                        pc: self.context.pc,
                        sp: self.context.regs[3],
                    });
                    self.state = State::Sleeping(end.min(now.saturating_add((hz / 1000).max(1))));
                    return Some(false);
                }
                self.complete_syscall(if call == 203 { -115 } else { -11 });
            }
        }
        Some(true)
    }
}
