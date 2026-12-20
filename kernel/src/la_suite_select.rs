// SPDX-License-Identifier: GPL-3.0-only
//! Linux pselect6 and ppoll for the LA single-hart disk kernel. Keep the original
//! requests and deadline while the caller sleeps between readiness snapshots.
use super::{State, Task, User, UserMemory, constant_clock};
use crate::vfs::{FileState, LocalFdWait, select::Select};
use alloc::{boxed::Box, vec::Vec};

/// For a single ready set, only padding bits need to be cleared. Avoid
/// allocating a wait record, but require writable output
/// and fall back before changing anything for a real mask, timeout or wait.
pub(super) fn resident_ready(files: &FileState, args: &[usize]) -> Option<usize> {
    let &[n, read, write, except, timeout, sigarg] = args else {
        return None;
    };
    if !(1..=256).contains(&n) || except != 0 || (read == 0) == (write == 0) {
        return None;
    }
    // SAFETY: PLV3 is stopped. Each read stays inside a checked, resident
    // private page and uses alignment one, including for unaligned pointers.
    unsafe {
        if sigarg != 0 {
            let mask = super::resident(sigarg, 16, false)?;
            if mask.cast::<[u8; 8]>().read() != [0; 8] {
                return None;
            }
        }
        if timeout != 0 {
            let ts = super::resident(timeout, 16, false)?;
            if ts.cast::<[u8; 16]>().read() != [0; 16] {
                return None;
            }
        }
        let len = n.div_ceil(64) * 8;
        let set = read | write;
        super::resident(set, len, false)?;
        let output = super::resident(set, len, true)?;
        files.regular_ready(n, core::slice::from_raw_parts_mut(output, len))
    }
}

pub(super) struct Wait {
    interest: Interest,
    local_events: Option<LocalFdWait>,
    network: crate::vfs::select::SocketWatch,
    timeout: usize,
    deadline: u64,
    hz: u64,
    old_mask: u64,
}

enum Interest {
    Select(Box<[Select; 1]>),
    Poll {
        fds: usize,
        nfds: usize,
    },
    Epoll {
        epfd: usize,
        events: usize,
        maxevents: usize,
    },
}

impl Interest {
    fn has_fds(&self) -> bool {
        match self {
            Self::Select(request) => request[0].has_fds(),
            Self::Poll { nfds, .. } => *nfds != 0,
            Self::Epoll { .. } => true,
        }
    }

    fn ready(&self, files: &FileState, expired: bool) -> Result<(Option<usize>, bool), isize> {
        match self {
            Self::Select(request) => request[0].ready::<UserMemory>(files, expired),
            Self::Poll { fds, nfds } => files.poll_ready::<UserMemory>(*fds, *nfds, expired),
            Self::Epoll {
                epfd,
                events,
                maxevents,
            } => files.epoll_ready::<UserMemory>(*epfd, *events, *maxevents, expired),
        }
    }
}
impl Wait {
    fn new(
        task: &mut Task,
        id: usize,
        args: [usize; 6],
        nofile: usize,
        hz: u64,
    ) -> Result<Self, isize> {
        let (interest, timeout, deadline, mask, mask_size) = if id == 72 {
            let [nfds, r, w, e, timeout, sigarg] = args;
            let (mask, size) = Select::signal_arg::<UserMemory>(sigarg)?;
            let deadline = if timeout == 0 {
                u64::MAX
            } else {
                crate::linux_sleep::deadline(
                    timeout,
                    constant_clock::ticks(),
                    hz,
                    UserMemory::load,
                )?
            };
            let select = Select::load::<UserMemory>(nfds, [r, w, e])?;
            let mut boxed = Vec::new();
            boxed.try_reserve_exact(1).map_err(|_| -12isize)?;
            boxed.push(select);
            let select: Box<[Select; 1]> = boxed
                .into_boxed_slice()
                .try_into()
                .ok()
                .expect("single select entry");
            (Interest::Select(select), timeout, deadline, mask, size)
        } else if id == 73 {
            let [fds, nfds, timeout, mask, size, _] = args;
            let nfds = nfds as u32 as usize;
            if nfds > nofile {
                return Err(-22);
            }
            let deadline = if timeout == 0 {
                u64::MAX
            } else {
                crate::linux_sleep::deadline(
                    timeout,
                    constant_clock::ticks(),
                    hz,
                    UserMemory::load,
                )?
            };
            (Interest::Poll { fds, nfds }, timeout, deadline, mask, size)
        } else {
            let [epfd, events, maxevents, time_arg, mask, size] = args;
            let maxevents = maxevents as i32;
            if maxevents <= 0 {
                return Err(-22);
            }
            let deadline = if id == 22 {
                let ms = time_arg as i32;
                if ms < 0 {
                    u64::MAX
                } else {
                    let now = constant_clock::ticks();
                    let ticks = (u128::from(ms as u64) * u128::from(hz)).div_ceil(1000) as u64;
                    now.saturating_add(ticks)
                }
            } else if time_arg == 0 {
                u64::MAX
            } else {
                crate::linux_sleep::deadline(
                    time_arg,
                    constant_clock::ticks(),
                    hz,
                    UserMemory::load,
                )?
            };
            (
                Interest::Epoll {
                    epfd,
                    events,
                    maxevents: maxevents as usize,
                },
                0,
                deadline,
                mask,
                size,
            )
        };
        let old_mask = task.signals.blocked;
        if mask != 0 {
            if mask_size != 8 {
                return Err(-22);
            }
            let mut value = [0; 8];
            UserMemory::load(mask, &mut value)?;
            task.signals.restore_mask(u64::from_le_bytes(value));
        }
        Ok(Self {
            interest,
            local_events: None,
            network: Default::default(),
            timeout,
            deadline,
            hz,
            old_mask,
        })
    }
    // A poll interval is not the caller's deadline. Poll the device on
    // schedule, but only restore the waiting address space for a real
    // retry. Completion and copyout stay on the normal syscall path.
    pub(super) fn refresh_network(&self, files: &FileState, tid: usize, now: u64) -> Option<u64> {
        let Interest::Select(request) = &self.interest else {
            return None;
        };
        if self.deadline <= now
            || files.next_timerfd_wait_ns().is_some()
            || !self.network.still_waiting(files, tid, &request[0])
        {
            return None;
        }
        let current = constant_clock::ticks();
        (current < self.deadline).then(|| self.poll_deadline(current))
    }

    fn poll_deadline(&self, now: u64) -> u64 {
        self.deadline
            .min(now.saturating_add((self.hz / 1000).max(1)))
    }

    pub(super) fn independent_poll(&self, files: &FileState) -> bool {
        self.local_events
            .is_some_and(|wait| wait.independent_poll(files))
    }

    pub(super) fn local_poll(&self) -> Option<LocalFdWait> {
        self.local_events
    }

    pub(super) fn local_change(&mut self, files: &FileState) -> bool {
        self.network.changed()
            || self
                .local_events
                .as_mut()
                .is_some_and(|events| events.changed(files))
    }

    /// Linux updates a writable raw timespec with time remaining. libc may
    /// supply its own copy. A read-only timeout does not invalidate the wait.
    fn write_remaining(&self) {
        if self.timeout != 0 {
            let ticks = self.deadline.saturating_sub(constant_clock::ticks());
            let seconds = ticks / self.hz;
            let nanos = (u128::from(ticks % self.hz) * 1_000_000_000 / u128::from(self.hz)) as u64;
            let mut out = [0; 16];
            out[..8].copy_from_slice(&seconds.to_le_bytes());
            out[8..].copy_from_slice(&nanos.to_le_bytes());
            let _ = UserMemory::store(self.timeout, &out);
        }
    }
}

impl Task {
    pub(super) fn wait_fds(
        &mut self,
        files: &FileState,
        id: usize,
        args: [usize; 6],
        nofile: usize,
        hz: u64,
        shared: u64,
    ) -> bool {
        let mut wait = match self
            .select_wait
            .take()
            .map(Ok)
            .unwrap_or_else(|| Wait::new(self, id, args, nofile, hz))
        {
            Ok(wait) => wait,
            Err(errno) => {
                self.complete_syscall(errno);
                return true;
            }
        };
        let result = match wait
            .interest
            .ready(files, constant_clock::ticks() >= wait.deadline)
        {
            Ok((None, network)) => {
                // Local pipe and Unix stream transitions share the VFS generation.
                // External network readiness still needs periodic device polling.
                if network && let Interest::Select(request) = &wait.interest {
                    wait.network.watch(files, &request[0]);
                }
                wait.local_events = match &wait.interest {
                    Interest::Select(request) if !network && request[0].has_fds() => Some(
                        request[0]
                            .pipe_interest(files)
                            .unwrap_or_else(|| files.local_fd_wait()),
                    ),
                    Interest::Poll { fds, nfds: 1 } if !network => {
                        Some(files.local_poll_wait::<UserMemory>(*fds))
                    }
                    interest if interest.has_fds() && !network => Some(files.local_fd_wait()),
                    _ => None,
                };
                let mut next = if network {
                    wait.poll_deadline(constant_clock::ticks())
                } else {
                    wait.deadline
                };
                self.select_wait = Some(wait);
                if self.signals.caught_ready(shared).is_some()
                    || self.signals.fatal(shared).is_some()
                {
                    return true;
                }
                if let Some(rem_ns) = files.next_timerfd_wait_ns() {
                    let ticks = (u128::from(rem_ns) * u128::from(hz))
                        .div_ceil(1_000_000_000)
                        .min(u128::from(u64::MAX)) as u64;
                    let tfd_wake = constant_clock::ticks().saturating_add(ticks);
                    next = next.min(tfd_wake);
                }
                self.state = State::Sleeping(next);
                return false;
            }
            Ok((Some(count), _)) => count as isize,
            Err(errno) => errno,
        };
        wait.write_remaining();
        self.signals.restore_mask(wait.old_mask);
        self.complete_syscall(result);
        true
    }

    pub(super) fn interrupt_select(&mut self) -> u64 {
        if let Some(wait) = self.select_wait.take() {
            wait.write_remaining();
            self.complete_syscall(-4);
            // Delivery uses the temporary mask, rt_sigreturn restores the original one.
            wait.old_mask
        } else {
            self.signals.blocked
        }
    }
}
