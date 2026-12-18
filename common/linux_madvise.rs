// SPDX-License-Identifier: GPL-3.0-only
//! Linux madvise for both disk suites. Validate logical VMAs, not just
//! present PTEs. A guard mapping and an untouched file page are both mapped.
//! ABI reference: Linux v6.12 mm/madvise.c.

use super::{Change, EINVAL, ENOMEM, HEAP_PAGES, PAGE, PRIVATE_ANON, VmLayout, reservations};
use core::ops::Range;

const NORMAL: i32 = 0;
const RANDOM: i32 = 1;
const SEQUENTIAL: i32 = 2;
const WILLNEED: i32 = 3;
const DONTNEED: i32 = 4;
const FREE: i32 = 8;
const REMOVE: i32 = 9;
const DONTFORK: i32 = 10;
const DOFORK: i32 = 11;
const WIPEONFORK: i32 = 18;
const KEEPONFORK: i32 = 19;

// The two spare bits between PROT_* and PRIVATE_ANON. Replacement and
// munmap clear them with the old VMA, mprotect changes only the low bits.
pub(super) const OMIT: u8 = 1 << 3;
const WIPE: u8 = 1 << 4;

#[derive(Debug, PartialEq)]
pub(crate) enum Advice {
    Done,
    Prefetch(Range<usize>),
    Discard(Range<usize>),
    Remove(Range<usize>),
}

impl VmLayout {
    pub(crate) fn wipe_on_fork(&self, addr: usize) -> bool {
        if addr >= reservations::START && self.can_reserve() {
            return self.reservations.fork_flags(addr) & WIPE != 0;
        }
        addr.checked_sub(self.base)
            .and_then(|offset| self.pages.get(offset / PAGE))
            .is_some_and(|page| page & WIPE != 0)
    }

    // Called on the copied layout only. The parent keeps both flags.
    pub(super) fn omit_child_pages(&mut self, end: usize) {
        if !self.has_omissions {
            return;
        }
        for (i, page) in self.pages[..end].iter_mut().enumerate() {
            if *page & OMIT != 0 {
                *page = 0;
                if i >= HEAP_PAGES {
                    self.first_free = self.first_free.min(i);
                }
            }
        }
        self.has_omissions = false;
    }

    pub(crate) fn madvise(
        &mut self,
        [start, length, behavior, ..]: [usize; 6],
        user_end: usize,
        locked: impl FnOnce(&Range<usize>) -> bool,
        image: impl FnMut(usize) -> bool,
    ) -> Result<Advice, isize> {
        // Linux takes an int, even on the LP64 syscall ABI. Reject absent
        // facilities (KSM, THP, hardware poisoning, etc.) even on probes.
        let behavior = behavior as i32;
        if !matches!(
            behavior,
            NORMAL
                | RANDOM
                | SEQUENTIAL
                | WILLNEED
                | DONTNEED
                | FREE
                | REMOVE
                | DONTFORK
                | DOFORK
                | WIPEONFORK
                | KEEPONFORK
        ) || !start.is_multiple_of(PAGE)
        {
            return Err(EINVAL);
        }
        let end = length
            .checked_next_multiple_of(PAGE)
            .and_then(|size| start.checked_add(size))
            .ok_or(EINVAL)?;
        if start == end {
            return Ok(Advice::Done);
        }
        if end > user_end {
            return Err(ENOMEM);
        }
        let range = start..end;
        if matches!(behavior, FREE | REMOVE | DONTNEED) && locked(&range) {
            return Err(EINVAL);
        }

        let flags = match behavior {
            DONTFORK => Some((OMIT, OMIT)),
            DOFORK => Some((OMIT, 0)),
            WIPEONFORK => Some((WIPE, WIPE)),
            KEEPONFORK => Some((WIPE, 0)),
            _ => None,
        };
        if start >= reservations::START && self.can_reserve() {
            // Sparse VMAs include private anonymous reservations and large
            // shared files. Validate whole spans without faulting their data.
            if !self.reservations.covers(&range) {
                return Err(ENOMEM);
            }
            if (matches!(behavior, FREE | WIPEONFORK)
                && !self.reservations.all_file_kind(&range, false))
                || (behavior == REMOVE && !self.reservations.all_file_kind(&range, true))
            {
                return Err(EINVAL);
            }
            if let Some((mask, value)) = flags {
                self.reservations = self
                    .reservations
                    .edit(range, Change::Advise { mask, value })?;
                return Ok(Advice::Done);
            }
        } else if self.page_prot(start).is_some() {
            let first = (start - self.base) / PAGE;
            let last = first + range.len() / PAGE;
            for i in first..last {
                let page = *self.pages.get(i).filter(|&&p| p != 0).ok_or(ENOMEM)?;
                if matches!(behavior, FREE | WIPEONFORK) && page & PRIVATE_ANON == 0 {
                    return Err(EINVAL);
                }
                if behavior == REMOVE && page & PRIVATE_ANON != 0 {
                    return Err(EINVAL);
                }
            }
            if let Some((mask, value)) = flags {
                for page in &mut self.pages[first..last] {
                    *page = (*page & !mask) | value;
                }
                self.has_omissions |= value == OMIT;
                return Ok(Advice::Done);
            }
        } else {
            // ELF and initial stack have separate owners. Neither can be
            // removed from the child's VmLayout, nor treated as a RAM file.
            if !range.clone().step_by(PAGE).all(image) {
                return Err(ENOMEM);
            }
            if flags.is_some() || matches!(behavior, REMOVE | FREE) {
                return Err(EINVAL);
            }
        }

        Ok(match behavior {
            // Demand paging is the default and already avoids read-ahead
            // for random access. Prime a small window for sequential access.
            NORMAL | RANDOM => Advice::Done,
            SEQUENTIAL => Advice::Prefetch(start..end.min(start.saturating_add(8 * PAGE))),
            WILLNEED => Advice::Prefetch(range),
            // With no swap, reclaim MADV_FREE pages immediately.
            FREE | DONTNEED => Advice::Discard(range),
            REMOVE => Advice::Remove(range),
            _ => unreachable!(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{MAP_ANONYMOUS, MAP_FIXED, MAP_PRIVATE, MAP_SHARED};

    const BASE: usize = 0x40_0000;
    const LIMIT: usize = 1 << 38;
    const ANON: usize = MAP_PRIVATE | MAP_ANONYMOUS;

    fn map(vm: &mut VmLayout, n: usize, flags: usize) -> usize {
        let a = vm.mmap([0, n * PAGE, 3, flags, 3, 0], |_, _, _| Ok(()));
        assert!(a > 0);
        a as usize
    }

    fn advise(vm: &mut VmLayout, addr: usize, size: usize, op: i32) -> Result<Advice, isize> {
        vm.madvise(
            [addr, size, op as usize, 0, 0, 0],
            LIMIT,
            |_| false,
            |_| false,
        )
    }

    #[test]
    fn alignment_overflow_unknown_operations_and_unmapped_pages() {
        let mut vm = VmLayout::new(BASE);
        let a = map(&mut vm, 3, ANON);
        assert_eq!(advise(&mut vm, a + 1, 0, NORMAL), Err(EINVAL));
        assert_eq!(advise(&mut vm, a, usize::MAX, FREE), Err(EINVAL));
        assert_eq!(
            advise(&mut vm, usize::MAX - PAGE + 1, PAGE, WILLNEED),
            Err(EINVAL)
        );
        assert_eq!(advise(&mut vm, LIMIT, 1, NORMAL), Err(ENOMEM));
        assert_eq!(advise(&mut vm, 0, 0, NORMAL), Ok(Advice::Done));
        for op in [-1, 5, 12, 13, 14, 15, 100, 101, 4096] {
            assert_eq!(advise(&mut vm, 0, 0, op), Err(EINVAL));
        }
        assert_eq!(vm.munmap(a + PAGE, 1, |_| {}), 0);
        for op in [NORMAL, WILLNEED, DONTNEED, WIPEONFORK, DONTFORK] {
            assert_eq!(advise(&mut vm, a, PAGE + 1, op), Err(ENOMEM));
        }
        assert!(!vm.wipe_on_fork(a));
        assert_eq!(
            advise(&mut vm, a, PAGE, DONTNEED),
            Ok(Advice::Discard(a..a + PAGE))
        );
    }

    #[test]
    fn check_locks_mapping_kind_and_permission_preservation() {
        let mut vm = VmLayout::new(BASE);
        let a = map(&mut vm, 2, ANON);
        let b = map(&mut vm, 1, MAP_SHARED);
        let c = map(&mut vm, 1, MAP_PRIVATE);
        let d = map(&mut vm, 1, MAP_SHARED | MAP_ANONYMOUS);
        for addr in [b, c, d] {
            for op in [FREE, WIPEONFORK] {
                assert_eq!(advise(&mut vm, addr, 2 * PAGE, op), Err(EINVAL));
            }
            assert_eq!(
                advise(&mut vm, addr, 1, DONTNEED),
                Ok(Advice::Discard(addr..addr + PAGE))
            );
        }
        for op in [FREE, DONTNEED, REMOVE] {
            assert_eq!(
                vm.madvise(
                    [b, 1, op as usize, 0, 0, 0],
                    LIMIT,
                    |r| r.contains(&b),
                    |_| false
                ),
                Err(EINVAL)
            );
        }
        assert_eq!(advise(&mut vm, a, 1, REMOVE), Err(EINVAL));
        assert_eq!(
            advise(&mut vm, b, 1, REMOVE),
            Ok(Advice::Remove(b..b + PAGE))
        );
        assert_eq!(vm.mprotect(a, 2 * PAGE, 0, |_, _| Ok(())), 0);
        for op in [WILLNEED, SEQUENTIAL] {
            assert_eq!(
                advise(&mut vm, a, PAGE + 1, op),
                Ok(Advice::Prefetch(a..a + 2 * PAGE))
            );
        }
        assert_eq!(
            advise(&mut vm, a, PAGE + 1, FREE),
            Ok(Advice::Discard(a..a + 2 * PAGE))
        );
        assert_eq!(vm.page_prot(a), Some(0));
        assert!(vm.page_shared(b) && vm.page_shared(d));
    }

    #[test]
    fn inherit_wipe_across_generations_cancel_and_replace() {
        let mut parent = VmLayout::new(BASE);
        let a = map(&mut parent, 4, ANON);
        let b = a + PAGE;
        let c = b + PAGE;
        let d = c + PAGE;
        let done = Ok(Advice::Done);
        assert_eq!(advise(&mut parent, a, 0, WIPEONFORK), done);
        assert!(!parent.wipe_on_fork(a));
        assert_eq!(advise(&mut parent, a, 3 * PAGE, WIPEONFORK), done);
        assert_eq!(advise(&mut parent, b, PAGE, KEEPONFORK), done);
        assert_eq!(advise(&mut parent, c, 2 * PAGE, DONTFORK), done);
        assert_eq!(advise(&mut parent, c, 1, DOFORK), done);
        assert_eq!(parent.mprotect(c, 1, 0, |_, _| Ok(())), 0);
        let mut child = VmLayout::new(BASE);
        let mut grandchild = VmLayout::new(BASE);
        parent.fork_into(&mut child);
        child.fork_into(&mut grandchild);
        for vm in [&child, &grandchild] {
            assert!(vm.wipe_on_fork(a) && vm.wipe_on_fork(c));
            assert!(!vm.wipe_on_fork(b));
            assert_eq!(vm.page_prot(c), Some(0));
            assert_eq!(vm.page_prot(d), None);
        }
        assert_eq!(parent.page_prot(d), Some(3));
        assert_eq!(map(&mut child, 1, ANON), d);
        assert_eq!(
            parent.mmap([a, PAGE, 1, ANON | MAP_FIXED, 0, 0], |_, _, _| Ok(())),
            a as isize
        );
        assert!(!parent.wipe_on_fork(a));
        assert_eq!(child.munmap(c, PAGE, |_| {}), 0);
        assert!(!child.wipe_on_fork(c));
        child.clear_slot();
        assert!(!child.wipe_on_fork(a));
    }

    #[test]
    fn sparse_file_advice_keeps_the_backing_and_turns_off_inheritance_only_on_request() {
        let mut vm = VmLayout::new(BASE);
        let a = reservations::START;
        let len = 100 << 20;
        assert_eq!(
            vm.mmap([a, len, 3, MAP_SHARED | MAP_FIXED, 8, 0], |_, _, _| Ok(())),
            a as isize
        );
        assert_eq!(advise(&mut vm, a, PAGE, WIPEONFORK), Err(EINVAL));
        assert_eq!(advise(&mut vm, a, PAGE, FREE), Err(EINVAL));
        assert_eq!(
            advise(&mut vm, a, len, DONTNEED),
            Ok(Advice::Discard(a..a + len))
        );
        assert_eq!(
            advise(&mut vm, a, PAGE, REMOVE),
            Ok(Advice::Remove(a..a + PAGE))
        );
        assert_eq!(advise(&mut vm, a, PAGE, DONTFORK), Ok(Advice::Done));
        let mut child = VmLayout::new(BASE);
        vm.fork_into(&mut child);
        assert_eq!(child.page_prot(a), None);
        assert!(child.page_shared(a + PAGE));
        assert!(vm.page_shared(a));
    }

    #[test]
    fn sparse_splits_retain_protection_and_child_holes() {
        let mut parent = VmLayout::new(BASE);
        let a = reservations::START;
        assert_eq!(
            parent.mmap([a, 1 << 30, 0, ANON | MAP_FIXED, 0, 0], |_, _, _| Ok(())),
            a as isize
        );
        assert_eq!(
            advise(&mut parent, a, 1 << 30, WILLNEED),
            Ok(Advice::Prefetch(a..a + (1 << 30)))
        );
        assert_eq!(
            advise(&mut parent, a + PAGE, 2 * PAGE, WIPEONFORK),
            Ok(Advice::Done)
        );
        assert_eq!(parent.mprotect(a + PAGE, PAGE, 3, |_, _| Ok(())), 0);
        assert_eq!(
            advise(&mut parent, a + 2 * PAGE, PAGE, DONTFORK),
            Ok(Advice::Done)
        );
        let mut child = VmLayout::new(BASE);
        parent.fork_into(&mut child);
        assert_eq!(child.page_prot(a + PAGE), Some(3));
        assert!(child.wipe_on_fork(a + PAGE));
        assert_eq!(child.page_prot(a + 2 * PAGE), None);
        assert_eq!(child.page_prot(a + 3 * PAGE), Some(0));
        assert_eq!(advise(&mut child, a, 3 * PAGE, NORMAL), Err(ENOMEM));
        assert_eq!(advise(&mut child, a, 4 * PAGE, KEEPONFORK), Err(ENOMEM));
        assert!(child.wipe_on_fork(a + PAGE));
        assert_eq!(parent.page_prot(a + 2 * PAGE), Some(0));
    }
}
