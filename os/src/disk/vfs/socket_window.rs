// SPDX-License-Identifier: GPL-3.0-only
//! A bounded view for one non-blocking socket operation. The two physical
//! fragments need not be consecutive, even if the user addresses are.
use super::{EFAULT, Result};

const PAGE: usize = 4096;

pub(super) struct Window {
    first: *mut u8,
    next: *mut u8,
    split: usize,
    len: usize,
    write: bool,
}

impl Window {
    /// # Safety
    /// Each successful lookup must expose disjoint-from-kernel RAM, with
    /// the requested access, until the last use of this view. A view must
    /// not escape this syscall, schedule, fault in a page or change roots.
    pub(super) unsafe fn new(
        ptr: usize,
        len: usize,
        write: bool,
        lookup: &impl Fn(usize, usize, bool) -> Option<*mut u8>,
    ) -> Option<Self> {
        if !(1..=PAGE).contains(&len) {
            return None;
        }
        ptr.checked_add(len)?;
        let split = len.min(PAGE - ptr % PAGE);
        let first = lookup(ptr, split, write)?;
        let next = if split < len {
            lookup(ptr + split, len - split, write)?
        } else {
            core::ptr::null_mut()
        };
        Some(Self {
            first,
            next,
            split,
            len,
            write,
        })
    }

    fn visit(
        &self,
        off: usize,
        len: usize,
        write: bool,
        mut copy: impl FnMut(*mut u8, usize, usize),
    ) -> Result<()> {
        if self.write != write || off > self.len || len > self.len - off {
            return Err(EFAULT);
        }
        let n = self.split.saturating_sub(off).min(len);
        if n > 0 {
            // SAFETY: off < split, and the first n bytes stay in that page.
            copy(unsafe { self.first.add(off) }, 0, n);
        }
        if len > n {
            // SAFETY: only a checked second fragment can reach this branch.
            copy(unsafe { self.next.add(off + n - self.split) }, n, len - n);
        }
        Ok(())
    }

    pub(super) fn load(&self, off: usize, dst: &mut [u8]) -> Result<()> {
        self.visit(off, dst.len(), false, |p, i, n| {
            // SAFETY: the kernel output is disjoint from this user fragment.
            unsafe { super::super::fast_copy_bytes(p, dst.as_mut_ptr().add(i), n) };
        })
    }

    pub(super) fn store(&self, off: usize, src: &[u8]) -> Result<()> {
        self.visit(off, src.len(), true, |p, i, n| {
            // SAFETY: both pages were checked for writes before any store.
            unsafe { super::super::fast_copy_bytes(src.as_ptr().add(i), p, n) };
        })
    }
}
