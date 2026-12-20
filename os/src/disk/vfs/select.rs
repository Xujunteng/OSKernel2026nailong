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

    // Visit a descriptor only once even when several sets request it.
    // Ignore padding bits in the last native word, including on retries.
    fn requested_fds(&self) -> impl Iterator<Item = usize> + '_ {
        (0..self.nfds.div_ceil(64)).flat_map(|word| {
            let offset = word * 8;
            let width = (self.nfds - word * 64).min(64);
            let mut bits = self.requested.iter().fold(0u64, |bits, set| {
                bits | u64::from_le_bytes(set[offset..offset + 8].try_into().unwrap())
            }) & (u64::MAX >> (64 - width));
            core::iter::from_fn(move || {
                if bits == 0 {
                    return None;
                }
                let fd = word * 64 + bits.trailing_zeros() as usize;
                bits &= bits - 1;
                Some(fd)
            })
        })
    }

    #[cfg(target_arch = "loongarch64")]
    pub(crate) fn has_fds(&self) -> bool {
        self.requested_fds().next().is_some()
    }

    /// A pipe controller can wait on one descriptor while its children
    /// exchange data on unrelated pipes. Filter notifications against the
    /// immutable select snapshot without reading the caller's memory again.
    pub(crate) fn pipe_interest(&self, files: &FileState) -> Option<super::LocalFdWait> {
        let mut one = None;
        for fd in 0..self.nfds {
            let requested = |set: usize| self.requested[set][fd / 8] & (1 << (fd % 8)) != 0;
            let read = requested(0);
            let write = requested(1);
            // Anonymous pipes cannot signal out-of-band data. The same
            // fd in exceptfds adds no new event; never ignore another fd.
            if requested(2) && !read && !write {
                return None;
            }
            if read || write {
                if one.is_some() || read == write {
                    return None;
                }
                let file = files.open_file(fd).ok()?.1;
                let mask = match (file.object, read) {
                    (super::Object::PipeRead(_), true) => super::POLLIN | super::POLLRDNORM,
                    (super::Object::PipeWrite(_), false) => super::POLLOUT | super::POLLWRNORM,
                    _ => return None,
                };
                one = Some((fd as i32, mask));
            }
        }
        Some(super::LocalFdWait {
            poll: Some(one?),
            pipes: files.pipes.poll_generation,
            ..files.local_fd_wait()
        })
    }

    pub(crate) fn ready<U: User>(
        &self,
        files: &FileState,
        expired: bool,
    ) -> Result<(Option<usize>, bool)> {
        // Work on the validated snapshot. An all-regular read or write set
        // is ready immediately. Preserve the usual mask, timeout and copyout
        // handling, and fall through untouched for mixed sets or bad fds.
        let single = match self.addresses {
            [r, 0, 0] if r != 0 => Some(0),
            [0, w, 0] if w != 0 => Some(1),
            _ => None,
        };
        let bytes = self.nfds.div_ceil(64) * 8;
        if let Some(index) = single {
            let mut set = self.requested[index];
            if let Some(count) = files.regular_ready(self.nfds, &mut set[..bytes]) {
                U::store(self.addresses[index], &set[..bytes])?;
                return Ok((Some(count), false));
            }
        }
        let mut result = [[0; BYTES]; 3];
        let mut count = 0;
        let mut sockets = false;
        let mut tcp_polled = false;
        for fd in self.requested_fds() {
            let index = fd / 8;
            let bit = 1 << (fd % 8);
            let (ready, always, socket) = files.fd_events(fd, &mut tcp_polled)?;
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
        for (set, addr) in result.iter().zip(self.addresses) {
            if bytes != 0 && addr != 0 {
                U::store(addr, &set[..bytes])?;
            }
        }
        Ok((Some(count), sockets))
    }
}

/// Hint for a sleeping select, keyed by socket identity instead of fd.
/// No user pointers survive. Regular polling still handles wire events,
/// faults, signals, fd reuse and the original deadline.
#[cfg(any(target_arch = "riscv64", target_arch = "loongarch64"))]
#[derive(Default)]
pub(crate) struct SocketWatch {
    keys: alloc::vec::Vec<(crate::ipv4::SocketId, bool, bool, bool)>,
    epoch: usize,
    tcp_progress: usize,
}

#[cfg(any(target_arch = "riscv64", target_arch = "loongarch64"))]
impl SocketWatch {
    pub(crate) fn watch(&mut self, files: &FileState, select: &Select) {
        self.keys.clear();
        self.epoch = crate::ipv4::pressure_epoch();
        self.tcp_progress = crate::ipv4::tcp::local_progress();
        for fd in select.requested_fds() {
            let Ok((_, file)) = files.open_file(fd) else {
                continue;
            };
            let super::Object::Socket(socket) = file.object else {
                continue;
            };
            let wants = |set: usize| select.requested[set][fd / 8] & (1 << (fd % 8)) != 0;
            let (id, tcp) = socket.wait_key();
            if self.keys.try_reserve(1).is_err() {
                break;
            }
            self.keys.push((id, tcp, wants(0), wants(1)));
        }
    }

    // Keep an idle select asleep only for an intact, all-IPv4 request.
    // Re-read every descriptor in the waiter's own table on this tick.
    // A changed binding, incomplete snapshot or mixed set needs a full retry.
    #[cfg(target_arch = "loongarch64")]
    pub(crate) fn still_waiting(&self, files: &FileState, tid: usize, select: &Select) -> bool {
        if self.keys.is_empty() {
            return false;
        }
        let Some(table) = files.table_for_waiter(tid) else {
            return false;
        };
        let mut keys = self.keys.iter();
        let mut polled = false;
        for fd in select.requested_fds() {
            let Some(&(id, tcp, read, write)) = keys.next() else {
                return false;
            };
            let Ok(entry) = files.fd_in(table, fd) else {
                return false;
            };
            let Some(file) = files.files[entry.slot()] else {
                return false;
            };
            let super::Object::Socket(socket) = file.object else {
                return false;
            };
            if socket.wait_key() != (id, tcp) || file.flags & super::O_PATH != 0 {
                return false;
            }
            let (ready, always) = socket.events(&mut polled);
            if always != 0
                || (read && ready & super::POLLIN != 0)
                || (write && ready & super::POLLOUT != 0)
            {
                return false;
            }
        }
        keys.next().is_none()
    }

    pub(crate) fn changed(&mut self) -> bool {
        let epoch = crate::ipv4::pressure_epoch();
        let tcp = crate::ipv4::tcp::local_progress();
        if (self.epoch == epoch && self.tcp_progress == tcp) || self.keys.is_empty() {
            return false;
        }
        self.epoch = epoch;
        self.tcp_progress = tcp;
        self.keys.iter().any(|&(id, tcp, read, write)| {
            if !tcp {
                return read && crate::ipv4::udp::queued(id) == Some(true);
            }
            let mut polled = true;
            let (r, w, _, hup, err) = crate::ipv4::tcp::events(id, &mut polled);
            (read && (r || hup || err)) || (write && (w || err))
        })
    }
}

impl FileState {
    /// A read or write set of regular files is ready immediately. As in
    /// Select::ready, ignore bits above nfds and clear them in the result.
    /// Do not change the caller's set unless the whole request qualifies.
    pub(crate) fn regular_ready(&self, n: usize, set: &mut [u8]) -> Option<usize> {
        if n > MAX_FDS || set.len() != n.div_ceil(64) * 8 {
            return None;
        }
        let entries = &self.table().entries;
        let mut count = 0;
        for (index, word) in set.chunks_exact(8).enumerate() {
            let width = (n - index * 64).min(64);
            let requested =
                u64::from_le_bytes(word.try_into().unwrap()) & (u64::MAX >> (64 - width));
            let cached = &entries.regular[index];
            let mut bits = requested & !cached.get();
            while bits != 0 {
                let fd = index * 64 + bits.trailing_zeros() as usize;
                let file = self.files[entries.get(fd)?.slot()].as_ref()?;
                if !file.regular_seek || file.flags & super::O_PATH != 0 {
                    return None;
                }
                bits &= bits - 1;
            }
            cached.set(cached.get() | requested);
            count += requested.count_ones() as usize;
        }
        if count == 0 {
            return None;
        }
        if !n.is_multiple_of(8) {
            set[n / 8] &= (1 << (n % 8)) - 1;
        }
        set[n.div_ceil(8)..].fill(0);
        Some(count)
    }
}
