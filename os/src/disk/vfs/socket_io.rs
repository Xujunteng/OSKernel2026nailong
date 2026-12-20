// SPDX-License-Identifier: GPL-3.0-only
//! User memory checked by both IPv4 and local socket syscalls.
use super::{EFAULT, EINVAL, Result, User, read_iovec};
use alloc::vec::Vec;
pub(super) const EMSGSIZE: isize = -90;
/// Linux value-result buffers copy only the caller's capacity and return the
/// full result length, including for a zero-capacity query.
pub(super) struct Output {
    ptr: usize,
    len_ptr: usize,
    pub(super) size: usize,
}

impl Output {
    pub(super) fn check<U: User>(ptr: usize, len_ptr: usize, full: usize) -> Result<Self> {
        let mut len = [0; 4];
        U::load(len_ptr, &mut len)?;
        let capacity = i32::from_ne_bytes(len);
        if capacity < 0 {
            return Err(EINVAL);
        }
        let size = (capacity as usize).min(full);
        if !U::check(len_ptr, 4, true) || (size != 0 && !U::check(ptr, size, true)) {
            return Err(EFAULT);
        }
        Ok(Self { ptr, len_ptr, size })
    }

    pub(super) fn store<U: User>(&self, bytes: &[u8], reported: usize) -> Result<()> {
        if self.size != 0 {
            U::store(self.ptr, &bytes[..self.size])?;
        }
        U::store(self.len_ptr, &(reported as u32).to_ne_bytes())
    }
}
/// Datagram writes must remain atomic. Streams may transfer a prefix. Validate
/// the scatter/gather output before consuming bytes from either socket.
pub(super) struct Buffers {
    // Keep the common scalar case inline. Larger vectors still have all
    // their ranges checked before the first byte moves.
    first: Option<(usize, usize)>,
    rest: Vec<(usize, usize)>,
    pub(super) capacity: usize,
}

impl Buffers {
    pub(super) fn from_user<U: User>(
        ptr: usize,
        len: usize,
        vectored: bool,
        send: bool,
        limit: usize,
        atomic: bool,
    ) -> Result<Self> {
        let count = if vectored { len } else { 1 };
        if count > 1024 {
            return Err(EINVAL);
        }
        let mut first = None;
        let mut rest = Vec::new();
        rest.try_reserve_exact(count.saturating_sub(1))
            .map_err(|_| -12isize)?;
        let mut capacity: usize = 0;
        for index in 0..count {
            let (addr, size) = if vectored {
                read_iovec::<U>(ptr.checked_add(index * 16).ok_or(EFAULT)?)?
            } else {
                (ptr, len)
            };
            if atomic && size > limit - capacity {
                return Err(EMSGSIZE);
            }
            let part = size.min(limit - capacity);
            if part != 0 && !U::check(addr, part, !send) {
                return Err(EFAULT);
            }
            if index == 0 {
                first = Some((addr, part));
            } else {
                rest.push((addr, part));
            }
            capacity += part;
        }
        Ok(Self {
            first,
            rest,
            capacity,
        })
    }

    pub(super) fn buffer(&self) -> Result<Vec<u8>> {
        let mut bytes = Vec::new();
        bytes
            .try_reserve_exact(self.capacity)
            .map_err(|_| -12isize)?;
        bytes.resize(self.capacity, 0);
        Ok(bytes)
    }

    /// TCP can accept a prefix of the already validated vector.
    pub(super) fn gather<U: User>(&self, bytes: &mut [u8]) -> Result<()> {
        self.gather_at::<U>(0, bytes)
    }

    pub(super) fn gather_at<U: User>(&self, mut offset: usize, mut bytes: &mut [u8]) -> Result<()> {
        debug_assert!(offset + bytes.len() <= self.capacity);
        for &(ptr, len) in self.first.iter().chain(&self.rest) {
            if offset >= len {
                offset -= len;
                continue;
            }
            let (chunk, rest) = bytes.split_at_mut((len - offset).min(bytes.len()));
            if !chunk.is_empty() {
                U::load(ptr.checked_add(offset).ok_or(EFAULT)?, chunk)?;
            }
            offset = 0;
            bytes = rest;
            if bytes.is_empty() {
                break;
            }
        }
        // A recycled datagram must never expose a previous payload.
        if !bytes.is_empty() {
            return Err(EFAULT);
        }
        Ok(())
    }

    pub(super) fn scatter<U: User>(&self, bytes: &[u8]) -> Result<()> {
        self.scatter_at::<U>(0, bytes)
    }

    pub(super) fn scatter_at<U: User>(&self, mut offset: usize, mut bytes: &[u8]) -> Result<()> {
        for &(ptr, len) in self.first.iter().chain(&self.rest) {
            if offset >= len {
                offset -= len;
                continue;
            }
            let (chunk, rest) = bytes.split_at((len - offset).min(bytes.len()));
            if !chunk.is_empty() {
                U::store(ptr.checked_add(offset).ok_or(EFAULT)?, chunk)?;
            }
            offset = 0;
            bytes = rest;
            if bytes.is_empty() {
                break;
            }
        }
        Ok(())
    }
}

/// RV64 and LA64 share the LP64 msghdr layout. Ignore padding, never copy
/// uninitialized bytes, and update only the three value-result fields.
#[derive(Clone, Copy)]
pub(super) struct Message {
    pub(super) ptr: usize,
    pub(super) name: usize,
    pub(super) namelen: usize,
    pub(super) iov: usize,
    pub(super) count: usize,
    pub(super) control: usize,
    pub(super) space: usize,
}

impl Message {
    pub(super) fn load<U: User>(ptr: usize, send: bool) -> Result<Self> {
        let mut raw = [0; 56];
        if ptr == 0 || ptr.checked_add(raw.len()).is_none() {
            return Err(EFAULT);
        }
        U::load(ptr, &mut raw)?;
        let word = |off: usize| usize::from_ne_bytes(raw[off..off + 8].try_into().unwrap());
        let count = word(24);
        if count > 1024 {
            return Err(EMSGSIZE);
        }
        let name = word(0);
        let namelen = if name == 0 { 0 } else { word(8) as i32 };
        if namelen < 0 {
            return Err(EINVAL);
        }
        if count != 0 && word(16) == 0 {
            return Err(EFAULT);
        }
        if !send && (!U::check(ptr + 8, 4, true) || !U::check(ptr + 40, 12, true)) {
            return Err(EFAULT);
        }
        Ok(Self {
            ptr,
            name,
            namelen: namelen as usize,
            iov: word(16),
            count,
            control: word(32),
            space: word(40),
        })
    }
    // Compare a stream send with the original iovecs, before Buffers clips
    // their lengths to PIPE_BUF or the TCP ring. Datagram sends are atomic.
    pub(super) fn stream_send_len<U: User>(ptr: usize, stream_send: bool) -> Result<usize> {
        if !stream_send {
            return Ok(0);
        }
        let msg = Self::load::<U>(ptr, true)?;
        let mut total = 0usize;
        for i in 0..msg.count {
            let (_, len) = read_iovec::<U>(msg.iov.checked_add(i * 16).ok_or(EFAULT)?)?;
            total = total.saturating_add(len);
        }
        Ok(total)
    }

    pub(super) fn finish<U: User>(&self, used: usize, flags: usize) -> Result<()> {
        U::store(self.ptr + 40, &used.to_ne_bytes())?;
        U::store(self.ptr + 48, &(flags as u32).to_ne_bytes())
    }
}

#[cfg(any(target_arch = "riscv64", target_arch = "loongarch64"))]
impl Message {
    /// TCP accepts SOL_SOCKET/SCM_RIGHTS framing but never transfers
    /// descriptor references across the network. Reject other unsupported
    /// controls instead of pretending to apply a transport option.
    pub(super) fn inet_control<U: User>(&self) -> Result<()> {
        if self.space > 65536 {
            return Err(-105);
        }
        if self.control == 0
            || self.control.checked_add(self.space).is_none()
            || !U::check(self.control, self.space, false)
        {
            return Err(EFAULT);
        }
        let mut offset = 0;
        while offset + 16 <= self.space {
            let mut bytes = [0; 16];
            U::load(self.control + offset, &mut bytes)?;
            let len = usize::from_ne_bytes(bytes[..8].try_into().unwrap());
            if len < 16 || len > self.space - offset {
                return Err(EINVAL);
            }
            if bytes[8..12] != 1i32.to_ne_bytes() || bytes[12..] != 1i32.to_ne_bytes() {
                return Err(-95);
            }
            offset += len.next_multiple_of(8);
        }
        Ok(())
    }
}

/// Both ABIs use a 56-byte msghdr and a padded 32-bit length in each
/// mmsghdr. After any delivery, return the completed prefix on a fault
/// or an empty/full queue. Never restart at a previously consumed entry.
pub(super) fn send_batch<U: User>(
    [base, count, flags]: [usize; 3],
    mut transfer: impl FnMut(usize, usize) -> core::result::Result<(usize, bool), super::IoError>,
) -> super::IoResult {
    const DONTWAIT: usize = 0x40;
    let limit = (count as u32 as usize).min(1024);
    for index in 0..limit {
        let mut attempt = || -> core::result::Result<bool, super::IoError> {
            if base == 0 {
                return Err(EFAULT.into());
            }
            let ptr = base.checked_add(index * 64).ok_or(EFAULT)?;
            if ptr.checked_add(60).is_none() || !U::check(ptr + 56, 4, true) {
                return Err(EFAULT.into());
            }
            let (n, stop) = transfer(ptr, if index == 0 { flags } else { flags | DONTWAIT })?;
            U::store(ptr + 56, &(n as u32).to_ne_bytes())?;
            Ok(stop)
        };

        match attempt() {
            Err(_) if index != 0 => return Ok(index),
            Err(e) => return Err(e),
            Ok(true) => return Ok(index + 1),
            Ok(_) => {}
        }
    }
    Ok(limit)
}
