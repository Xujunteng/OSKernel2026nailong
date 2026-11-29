// SPDX-License-Identifier: GPL-3.0-only
//! The native 64-bit Linux pselect6 fd sets. Snapshot the input once;
//! select overwrites the user sets only on successful completion.
use super::{EFAULT, EINVAL, FileState, MAX_FDS, Result, User};

const BYTES: usize = MAX_FDS.div_ceil(64) * 8;

#[derive(Clone, Copy)]
pub(crate) struct Select {
    requested: [[u8; BYTES]; 3],
    nfds: usize,
    addresses: [usize; 3],
}

impl Select {
    pub(crate) fn load<U: User>(n: usize, addresses: [usize; 3]) -> Result<Self> {
        let nfds = usize::try_from(n as i32).map_err(|_| EINVAL)?.min(MAX_FDS);
        let mut requested = [[0; BYTES]; 3];
        let bytes = nfds.div_ceil(64) * 8;
        for (set, addr) in requested.iter_mut().zip(addresses) {
            if bytes != 0 && addr != 0 {
                if !U::check(addr, bytes, true) {
                    return Err(EFAULT);
                }
                U::load(addr, &mut set[..bytes])?;
            }
        }
        Ok(Self {
            requested,
            nfds,
            addresses,
        })
    }

    /// Argument six points to {sigmask, sizeof(kernel_sigset_t)}.
    pub(crate) fn signal_arg<U: User>(address: usize) -> Result<(usize, usize)> {
        let mut pair = [0; 16];
        if address != 0 {
            U::load(address, &mut pair)?;
        }
        Ok((
            usize::from_ne_bytes(pair[..8].try_into().unwrap()),
            usize::from_ne_bytes(pair[8..].try_into().unwrap()),
        ))
    }

    #[cfg(target_arch = "loongarch64")]
    pub(crate) fn has_fds(&self) -> bool {
        self.requested.iter().flatten().any(|&byte| byte != 0)
    }

    pub(crate) fn ready<U: User>(
        &self,
        files: &FileState,
        expired: bool,
    ) -> Result<(Option<usize>, bool)> {
        let mut result = [[0; BYTES]; 3];
        let mut count = 0;
        let mut sockets = false;
        for fd in 0..self.nfds {
            let index = fd / 8;
            let bit = 1 << (fd % 8);
            if !self.requested.iter().any(|set| set[index] & bit != 0) {
                continue;
            }
            let (ready, always, socket) = files.fd_events(fd)?;
            sockets |= socket;
            let events = ready | always;
            let ready_sets = [
                events & (super::POLLIN | super::POLLRDNORM | super::POLLHUP | super::POLLERR) != 0,
                events & (super::POLLOUT | super::POLLWRNORM | super::POLLERR) != 0,
                false, // No current file type signals exceptional/OOB data.
            ];
            for ((out, wanted), ready) in result.iter_mut().zip(&self.requested).zip(ready_sets) {
                if ready && wanted[index] & bit != 0 {
                    out[index] |= bit;
                    count += 1;
                }
            }
        }
        if count == 0 && !expired {
            return Ok((None, sockets));
        }
        let bytes = self.nfds.div_ceil(64) * 8;
        for (set, addr) in result.iter().zip(self.addresses) {
            if bytes != 0 && addr != 0 {
                U::store(addr, &set[..bytes])?;
            }
        }
        Ok((Some(count), sockets))
    }
}
