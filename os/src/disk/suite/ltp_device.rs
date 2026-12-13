// SPDX-License-Identifier: GPL-3.0-only
//! LTP may format its device. Accept only blank media, including the last sector.
use super::ext4::ReadAt;
use alloc::vec;

pub(crate) fn blank_scratch(disk: &mut impl ReadAt) -> bool {
    let size = disk.size_bytes();
    if !disk.can_write() || size == 0 {
        return false;
    }
    // Read one full VirtIO transfer at a time without using the kernel stack.
    let mut buffer = vec![0; 64 * 1024];
    let mut offset = 0;
    while offset < size {
        let n = (size - offset).min(buffer.len() as u64) as usize;
        let chunk = &mut buffer[..n];
        if disk.read_at(offset, chunk).is_err() || chunk.iter().any(|&b| b != 0) {
            return false;
        }
        offset += n as u64;
    }
    true
}
