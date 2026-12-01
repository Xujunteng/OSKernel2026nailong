// SPDX-License-Identifier: GPL-3.0-only
//! Linux pselect6 and ppoll for the LA single-hart disk kernel. Keep the original
//! requests and deadline while the caller sleeps between readiness snapshots.
use super::{State, Task, User, UserMemory, constant_clock};
use crate::vfs::{FileState, MAX_FDS};

const BYTES: usize = MAX_FDS.div_ceil(64) * 8;

#[derive(Clone, Copy)]
pub(super) struct Wait {
    interest: Interest,
    timeout: usize,
    deadline: u64,
    hz: u64,
    old_mask: u64,
}

#[derive(Clone, Copy)]
enum Interest {
    Select {
        requested: [[u8; BYTES]; 3],
        nfds: usize,
        addresses: [usize; 3],
    },
    Poll {
        fds: usize,
        nfds: usize,
    },
}

impl Interest {
    fn select(n: usize, addresses: [usize; 3]) -> Result<Self, isize> {
        let nfds = usize::try_from(n as i32)
            .map_err(|_| -22isize)?
            .min(MAX_FDS);
        let mut requested = [[0; BYTES]; 3];
        let bytes = nfds.div_ceil(64) * 8;
        for (set, addr) in requested.iter_mut().zip(addresses) {
            if bytes != 0 && addr != 0 {
                if !UserMemory::check(addr, bytes, true) {
                    return Err(-14);
                }
                UserMemory::load(addr, &mut set[..bytes])?;
            }
        }
        Ok(Self::Select {
            requested,
            nfds,
            addresses,
        })
    }

    fn has_fds(&self) -> bool {
        match self {
            Self::Select { requested, .. } => requested.iter().flatten().any(|&byte| byte != 0),
            Self::Poll { nfds, .. } => *nfds != 0,
        }
    }

    fn ready(&self, files: &FileState, expired: bool) -> Result<Option<usize>, isize> {
        let (requested, nfds, addresses) = match self {
            Self::Select {
                requested,
                nfds,
                addresses,
            } => (requested, *nfds, addresses),
            Self::Poll { fds, nfds } => {
                return files
                    .poll_ready::<UserMemory>(*fds, *nfds, expired)
                    .map(|(count, _)| count);
            }
        };
        let mut result = [[0; BYTES]; 3];
        let mut count = 0;
        for fd in 0..nfds {
            let index = fd / 8;
            let bit = 1 << (fd % 8);
            if !requested.iter().any(|set| set[index] & bit != 0) {
                continue;
            }
            let events = files.select_events(fd)?;
            for ((out, requested), ready) in result.iter_mut().zip(requested.iter()).zip(events) {
                if ready && requested[index] & bit != 0 {
                    out[index] |= bit;
                    count += 1;
                }
            }
        }
        if count == 0 && !expired {
            return Ok(None);
        }
        let bytes = nfds.div_ceil(64) * 8;
        for (set, addr) in result.iter().zip(*addresses) {
            if bytes != 0 && addr != 0 {
                UserMemory::store(addr, &set[..bytes])?;
            }
        }
        Ok(Some(count))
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
        let (interest, timeout, mask, mask_size) = if id == 72 {
            let [nfds, r, w, e, timeout, sigarg] = args;
            let mut arg = [0; 16];
            if sigarg != 0 {
                UserMemory::load(sigarg, &mut arg)?;
            }
            (
                Interest::select(nfds, [r, w, e])?,
                timeout,
                usize::from_le_bytes(arg[..8].try_into().unwrap()),
                usize::from_le_bytes(arg[8..].try_into().unwrap()),
            )
        } else {
            let [fds, nfds, timeout, mask, size, _] = args;
            let nfds = nfds as u32 as usize;
            if nfds > nofile {
                return Err(-22);
            }
            (Interest::Poll { fds, nfds }, timeout, mask, size)
        };
        let deadline = if timeout == 0 {
            u64::MAX
        } else {
            crate::linux_sleep::deadline(timeout, constant_clock::ticks(), hz, UserMemory::load)?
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
            timeout,
            deadline,
            hz,
            old_mask,
        })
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
    ) -> bool {
        let wait = match self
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
            Ok(None) => {
                self.select_wait = Some(wait);
                if self.signals.caught_ready().is_some() || self.signals.fatal().is_some() {
                    return true;
                }
                let next = if wait.interest.has_fds() {
                    let refresh = constant_clock::ticks().saturating_add((hz / 1000).max(1));
                    wait.deadline.min(refresh)
                } else {
                    wait.deadline
                };
                self.state = State::Sleeping(next);
                return false;
            }
            Ok(Some(count)) => count as isize,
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
