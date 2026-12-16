// SPDX-License-Identifier: GPL-3.0-only
//! User memory checked by both IPv4 and local socket syscalls.
use super::{EFAULT, EINVAL, Result, User, read_iovec};
use alloc::vec::Vec;
const EMSGSIZE: isize = -90;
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

    pub(super) fn gather<U: User>(&self, bytes: &mut [u8]) -> Result<()> {
        let mut cursor = 0;
        for &(ptr, len) in self.first.iter().chain(&self.rest) {
            if len != 0 {
                U::load(ptr, &mut bytes[cursor..cursor + len])?;
            }
            cursor += len;
        }
        Ok(())
    }

    pub(super) fn scatter<U: User>(&self, mut bytes: &[u8]) -> Result<()> {
        for &(ptr, len) in self.first.iter().chain(&self.rest) {
            let (chunk, rest) = bytes.split_at(len.min(bytes.len()));
            if !chunk.is_empty() {
                U::store(ptr, chunk)?;
            }
            bytes = rest;
            if bytes.is_empty() {
                break;
            }
        }
        Ok(())
    }
}
