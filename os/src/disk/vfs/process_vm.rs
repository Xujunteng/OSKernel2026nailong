// SPDX-License-Identifier: GPL-3.0-only
//! process_vm_readv within the caller's address space. In particular libc
//! can copy an ABI header without faulting in the caller on a bad pointer.
use super::{EFAULT, EINVAL, ENOMEM, ENOSYS, FileState, MAX_RW_COUNT, Result, User, read_iovec};
use alloc::vec::Vec;

// Snapshot both descriptor arrays before writing any data: a destination
// is allowed to overlap either array. Check payloads lazily for short reads.
fn vectors<U: User>(base: usize, count: usize) -> Result<Vec<(usize, usize)>> {
    let mut list = Vec::new();
    list.try_reserve_exact(count).map_err(|_| ENOMEM)?;
    let mut total = 0usize;
    for i in 0..count {
        let (ptr, len) = read_iovec::<U>(base.checked_add(i * 16).ok_or(EFAULT)?)?;
        total = total.checked_add(len).ok_or(EINVAL)?;
        if total > isize::MAX as usize {
            return Err(EINVAL);
        }
        if len != 0 {
            list.push((ptr, len));
        }
    }
    Ok(list)
}

impl FileState {
    pub(super) fn process_vm_readv<U: User>(
        &self,
        [pid, local, lc, remote, rc, flags]: [usize; 6],
    ) -> Result<usize> {
        if flags != 0 || lc > 1024 || rc > 1024 {
            return Err(EINVAL);
        }
        let pid = pid as u32 as usize;
        if pid != self.processes[self.active].pid && pid != self.tasks[self.current].tid {
            // No cross-process page access or ptrace permission checks yet.
            return Err(ENOSYS);
        }
        if lc == 0 || rc == 0 {
            return Ok(0);
        }
        let dst = vectors::<U>(local, lc)?;
        let src = vectors::<U>(remote, rc)?;
        let mut buf = [0u8; 256];
        let mut copied = 0;
        let (mut i, mut j, mut x, mut y) = (0, 0, 0, 0);
        while i < dst.len() && j < src.len() && copied < MAX_RW_COUNT {
            let (out, size) = dst[i];
            let (input, len) = src[j];
            let mut step = || -> Result<usize> {
                let to = out.checked_add(x).ok_or(EFAULT)?;
                let from = input.checked_add(y).ok_or(EFAULT)?;
                let n = (size - x)
                    .min(len - y)
                    .min(MAX_RW_COUNT - copied)
                    .min(buf.len())
                    .min(4096 - to % 4096)
                    .min(4096 - from % 4096);
                U::load(from, &mut buf[..n])?;
                U::store(to, &buf[..n])?;
                Ok(n)
            };
            let n = match step() {
                Ok(n) => n,
                Err(_) if copied != 0 => break,
                Err(e) => return Err(e),
            };
            copied += n;
            x += n;
            y += n;
            if x == size {
                i += 1;
                x = 0;
            }
            if y == len {
                j += 1;
                y = 0;
            }
        }
        Ok(copied)
    }
}
