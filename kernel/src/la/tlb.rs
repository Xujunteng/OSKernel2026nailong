// SPDX-License-Identifier: GPL-3.0-only
//! Single-hart translation lifetime. Zero cannot be a user page-table root.
use core::sync::atomic::{AtomicUsize, Ordering::Relaxed};

#[cfg(not(test))]
pub(super) static USER_TLB: CachedRoot = CachedRoot::new();

pub(crate) struct CachedRoot {
    root: AtomicUsize,
    syscall_pc: AtomicUsize,
}

impl CachedRoot {
    pub(crate) const fn new() -> Self {
        Self {
            root: AtomicUsize::new(0),
            syscall_pc: AtomicUsize::new(0),
        }
    }

    pub(crate) fn changed(&self) {
        self.root.store(0, Relaxed);
    }

    // Limit reuse to writes, timer reads and timed waits. Never
    // preserve a temporary invalid NX refill across a fault or a signal.
    pub(crate) fn trapped(&self, code: usize, id: usize, pc: usize) {
        if code == 11 && matches!(id, 22 | 64 | 72 | 73 | 101 | 113 | 115 | 169 | 441) {
            self.syscall_pc.store(pc, Relaxed);
        } else {
            self.changed();
        }
    }

    pub(crate) fn needs_flush(&self, root: usize, pc: usize) -> bool {
        debug_assert_ne!(root, 0);
        // Only the boot hart accesses this state with interrupts masked.
        // The caller fences page-table writes before hardware can use them.
        let call = self.syscall_pc.swap(0, Relaxed);
        self.root.swap(root, Relaxed) != root
            || call == 0
            || (pc != call && pc != call.wrapping_add(4))
            || (pc >> 12 != call >> 12)
    }
}

#[test]
fn reuse_requires_an_unchanged_root() {
    let cache = CachedRoot::new();
    assert!(cache.needs_flush(0x200000, 0x1000));
    cache.trapped(11, 115, 0x1000);
    assert!(!cache.needs_flush(0x200000, 0x1004));
    cache.trapped(11, 115, 0x1000);
    assert!(cache.needs_flush(0x400000, 0x1004));
    cache.trapped(11, 115, 0x1000);
    cache.changed();
    cache.changed();
    assert!(cache.needs_flush(0x400000, 0x1004));
}

#[test]
fn only_return_to_a_supported_syscall_continuation() {
    let cache = CachedRoot::new();
    assert!(cache.needs_flush(4096, 0x1000));
    cache.trapped(11, 113, 0x1000);
    assert!(!cache.needs_flush(4096, 0x1004));
    cache.trapped(11, 22, 0x1004);
    assert!(!cache.needs_flush(4096, 0x1004));
    for (code, id, pc, next) in [
        (11, 113, 0x1004, 0x1100), // signal handler
        (0, 113, 0x1004, 0x1004),  // timer IRQ
        (3, 115, 0x1004, 0x1004),  // page fault
        (11, 221, 0x1004, 0x1008), // exec
        (11, 113, 0x1ffc, 0x2000), // new fetch page
    ] {
        cache.trapped(code, id, pc);
        assert!(cache.needs_flush(4096, next));
    }
}

#[test]
fn write_return_requires_unchanged_translation_and_continuation() {
    let cache = CachedRoot::new();
    assert!(cache.needs_flush(4096, 0x1000));
    cache.trapped(11, 64, 0x1000);
    assert!(!cache.needs_flush(4096, 0x1004));
    cache.trapped(11, 64, 0x1000);
    cache.changed();
    assert!(cache.needs_flush(4096, 0x1004));
    cache.trapped(11, 64, 0x1000);
    assert!(cache.needs_flush(8192, 0x1004));
    cache.trapped(11, 64, 0x1000);
    assert!(cache.needs_flush(8192, 0x1100));
    cache.trapped(11, 64, 0x1ffc);
    assert!(cache.needs_flush(8192, 0x2000));
    cache.trapped(3, 64, 0x1000);
    assert!(cache.needs_flush(8192, 0x1004));
}
