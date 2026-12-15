// SPDX-License-Identifier: GPL-3.0-only
//! Single-hart translation lifetime. Zero cannot be a user page-table root.
use core::sync::atomic::{AtomicUsize, Ordering::Relaxed};

#[cfg(not(test))]
pub(super) static USER_TLB: CachedRoot = CachedRoot::new();

// SYSCALL instructions are word aligned. This sentinel cannot be a syscall PC.
const TIMER: usize = 1;

pub(crate) struct CachedRoot {
    root: AtomicUsize,
    continuation: AtomicUsize,
}

impl CachedRoot {
    pub(crate) const fn new() -> Self {
        Self {
            root: AtomicUsize::new(0),
            continuation: AtomicUsize::new(0),
        }
    }

    pub(crate) fn resume_parent(&self, root: usize, pc: usize) {
        self.root.store(root, Relaxed);
        self.continuation.store(pc, Relaxed);
    }

    pub(crate) fn changed(&self) {
        self.root.store(0, Relaxed);
    }

    // Only allow ordinary returns from clocks, waits, descriptor control,
    // signal masks and task identity calls. In particular never
    // preserve a temporary invalid NX refill across a fault or a signal.
    pub(crate) fn trapped(&self, code: usize, id: usize, pc: usize) {
        if code == 11
            && matches!(
                id,
                20..=22
                    | 57
                    | 72
                    | 73
                    | 96
                    | 99
                    | 101
                    | 113
                    | 115
                    | 135
                    | 169
                    | 172
                    | 173
                    | 178
                    | 260
                    | 441
            )
        {
            self.continuation.store(pc, Relaxed);
        } else {
            self.changed();
        }
    }

    pub(crate) fn timer(&self) {
        self.continuation.store(TIMER, Relaxed);
    }

    pub(crate) fn needs_flush(
        &self,
        root: usize,
        pc: usize,
        can_fetch: impl FnOnce() -> bool,
    ) -> bool {
        debug_assert_ne!(root, 0);
        // Only the boot hart accesses this state with interrupts masked.
        // The caller fences page-table writes before hardware can use them.
        let call = self.continuation.swap(0, Relaxed);
        if self.root.swap(root, Relaxed) != root || call == 0 {
            return true;
        }
        // A timer can select a sibling thread or deliver a signal. Never
        // resume on a cached NX translation. A fresh ASID lets the refill
        // handler reject that fetch safely, even on QEMU 9.2.1.
        if call == TIMER {
            return !can_fetch();
        }
        (pc != call && pc != call.wrapping_add(4)) || (pc >> 12 != call >> 12)
    }
}

#[cfg(test)]
fn unexpected_fetch() -> bool {
    panic!("unexpected fetch check")
}

#[test]
fn reuse_requires_an_unchanged_root() {
    let cache = CachedRoot::new();
    assert!(cache.needs_flush(0x200000, 0x1000, unexpected_fetch));
    cache.trapped(11, 115, 0x1000);
    assert!(!cache.needs_flush(0x200000, 0x1004, unexpected_fetch));
    cache.trapped(11, 115, 0x1000);
    assert!(cache.needs_flush(0x400000, 0x1004, unexpected_fetch));
    cache.trapped(11, 115, 0x1000);
    cache.changed();
    cache.changed();
    assert!(cache.needs_flush(0x400000, 0x1004, unexpected_fetch));
}

#[test]
fn only_return_to_an_eligible_syscall_continuation() {
    let cache = CachedRoot::new();
    assert!(cache.needs_flush(4096, 0x1000, unexpected_fetch));
    cache.trapped(11, 113, 0x1000);
    assert!(!cache.needs_flush(4096, 0x1004, unexpected_fetch));
    cache.trapped(11, 22, 0x1004);
    assert!(!cache.needs_flush(4096, 0x1004, unexpected_fetch));
    for (code, id, pc, next) in [
        (11, 113, 0x1004, 0x1100), // signal handler
        (0, 113, 0x1004, 0x1004),  // unclassified interrupt
        (3, 115, 0x1004, 0x1004),  // page fault
        (11, 221, 0x1004, 0x1008), // exec
        (11, 113, 0x1ffc, 0x2000), // new fetch page
    ] {
        cache.trapped(code, id, pc);
        assert!(cache.needs_flush(4096, next, unexpected_fetch));
    }
}

#[test]
fn changed_mapping_or_wrong_continuation_always_flushes() {
    let cache = CachedRoot::new();
    assert!(cache.needs_flush(4096, 0x4000, unexpected_fetch));
    for nr in [20, 21, 57, 96, 99, 135, 172, 173, 178, 260] {
        cache.trapped(11, nr, 0x4000);
        assert!(!cache.needs_flush(4096, 0x4004, unexpected_fetch));
        cache.trapped(11, nr, 0x4000);
        cache.changed();
        assert!(cache.needs_flush(4096, 0x4004, unexpected_fetch));
        cache.trapped(11, nr, 0x4000);
        assert!(cache.needs_flush(4096, 0x4008, unexpected_fetch));
    }
    for nr in [139, 215, 220, 221, 222, 226] {
        cache.trapped(11, nr, 0x4000);
        assert!(cache.needs_flush(4096, 0x4004, unexpected_fetch));
    }
}

// All user PTEs have G=0. The boot hart starts with ASID zero and
// a flushed TLB. Allocate a fresh tag for each invalidation until rollover.
// CSR.ASIDBITS is read-only on LA64 (Vol. 1, Address Space Identifier).
pub(crate) fn next_asid(csr: usize) -> Option<usize> {
    let bits = (csr >> 16) & 255;
    if !(1..=10).contains(&bits) {
        return None;
    }
    let mask = (1usize << bits) - 1;
    let current = csr & mask;
    (current < mask).then_some(current + 1)
}

#[test]
fn asid_reuse_requires_flush() {
    for bits in 1..=10 {
        for id in 0..(1 << bits) - 1 {
            assert_eq!(next_asid((bits << 16) | id), Some(id + 1));
        }
        assert_eq!(next_asid((bits << 16) | ((1 << bits) - 1)), None);
    }
    assert_eq!(next_asid(0), None);
    assert_eq!(next_asid(11 << 16), None);
}

// Fresh tags always come from the high-water mark, even when temporarily
// returning to an older parent tag. Never hand out the child's tag twice.
pub(crate) struct Tags {
    high: AtomicUsize,
    saved: AtomicUsize,
}

impl Tags {
    pub(crate) const fn new() -> Self {
        Self {
            high: AtomicUsize::new(0),
            saved: AtomicUsize::new(0),
        }
    }

    pub(crate) fn park(&self, csr: usize) {
        self.saved.store(csr & 1023, Relaxed);
    }

    pub(crate) fn take(&self) -> Option<usize> {
        let tag = self.saved.swap(0, Relaxed);
        (tag != 0).then_some(tag)
    }

    pub(crate) fn fresh(&self, csr: usize) -> Option<usize> {
        let next = next_asid((csr & !1023) | self.high.load(Relaxed));
        if next.is_none() {
            self.saved.store(0, Relaxed);
        }
        self.high.store(next.unwrap_or_default(), Relaxed);
        next
    }
}
#[test]
fn resuming_a_parent_does_not_reissue_the_child_tag() {
    let tags = Tags::new();
    let csr = 2 << 16;
    assert_eq!(tags.fresh(csr), Some(1));
    tags.park(csr | 1);
    assert_eq!(tags.fresh(csr | 1), Some(2));
    assert_eq!(tags.take(), Some(1));
    assert_eq!(tags.take(), None);
    assert_eq!(tags.fresh(csr | 1), Some(3));
    tags.park(csr | 3);
    assert_eq!(tags.fresh(csr | 3), None);
    assert_eq!(tags.take(), None);
    assert_eq!(tags.fresh(csr), Some(1));
    let root = CachedRoot::new();
    root.resume_parent(0x8000, 0x8004);
    assert!(!root.needs_flush(0x8000, 0x8004, unexpected_fetch));
    root.resume_parent(0x8000, 0x8004);
    root.changed();
    assert!(root.needs_flush(0x8000, 0x8004, unexpected_fetch));
}

#[test]
fn timer_can_resume_another_thread_only_on_the_same_unchanged_executable_root() {
    let cache = CachedRoot::new();
    let root = 0x8000;
    assert!(cache.needs_flush(root, 0x4000, || true));
    cache.timer();
    assert!(!cache.needs_flush(root, 0x7800, || true));
    cache.timer();
    assert!(cache.needs_flush(root, 0x7800, || false));
    cache.timer();
    cache.changed();
    assert!(cache.needs_flush(root, 0x7800, || true));
    cache.timer();
    assert!(cache.needs_flush(0x9000, 0x7800, || true));
    cache.trapped(3, 0, 0x7800);
    assert!(cache.needs_flush(0x9000, 0x7800, || true));
}
