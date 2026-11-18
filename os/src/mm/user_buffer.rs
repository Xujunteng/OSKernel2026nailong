//! Checked access to the current task's user buffers for console I/O.
// SPDX-License-Identifier: GPL-3.0-only

use super::address::USER_ADDRESS_END;
use super::user_buffer_policy::{UserAccess, UserBufferError, checked_end};
use super::{MemorySet, PTEFlags, PhysAddr, VirtAddr};
use crate::config::PAGE_SIZE;

impl MemorySet {
    // Caller holds the task's address space throughout this walk. All user
    // frames have a kernel identity mapping; each callback stays within one.
    fn visit_user_chunks(
        &self,
        mut addr: usize,
        len: usize,
        access: UserAccess,
        mut visit: impl FnMut(usize, usize),
    ) -> Result<(), UserBufferError> {
        let end = checked_end(addr, len, USER_ADDRESS_END)?;
        while addr < end {
            let va = VirtAddr::from(addr);
            let pte = self
                .translate(va.floor())
                .filter(|pte| {
                    access.allowed(
                        pte.is_valid(),
                        pte.flags().contains(PTEFlags::U),
                        pte.readable(),
                        pte.writable(),
                    )
                })
                .ok_or(UserBufferError)?;
            let offset = va.page_offset();
            let size = (PAGE_SIZE - offset).min(end - addr);
            let page = PhysAddr::from(pte.ppn()).0;
            visit(page + offset, size);
            addr += size;
        }
        Ok(())
    }

    /// Call the consumer only after every page is known to be user-readable.
    pub(crate) fn read_user_buffer(
        &self,
        addr: usize,
        len: usize,
        mut consume: impl FnMut(&[u8]),
    ) -> Result<(), UserBufferError> {
        self.visit_user_chunks(addr, len, UserAccess::Read, |_, _| {})?;
        self.visit_user_chunks(addr, len, UserAccess::Read, |data, size| {
            // SAFETY: the address space owns the checked frame. On this
            // single hart the current task is stopped for the syscall. The
            // console consumer cannot outlive the slice or modify its mapping.
            consume(unsafe { core::slice::from_raw_parts(data as *const u8, size) });
        })
    }

    /// Check the entire destination before polling for input or yielding.
    pub(crate) fn check_user_write(&self, addr: usize, len: usize) -> Result<(), UserBufferError> {
        self.visit_user_chunks(addr, len, UserAccess::Write, |_, _| {})
    }

    /// Revalidate the destination while delivering a single console byte.
    pub(crate) fn put_user_byte(&mut self, addr: usize, byte: u8) -> Result<(), UserBufferError> {
        self.visit_user_chunks(addr, 1, UserAccess::Write, |data, _| {
            // SAFETY: one byte lies inside a live writable user frame. The
            // caller has exclusive access to the current task's address space.
            unsafe { (data as *mut u8).write(byte) };
        })
    }
}
