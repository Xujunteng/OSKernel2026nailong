// SPDX-License-Identifier: GPL-3.0-only
//! Bounded kernel allocations for smoltcp sockets, packet buffers and iovecs.
use buddy_system_allocator::LockedHeap;
use core::ptr::addr_of_mut;

#[global_allocator]
static HEAP: LockedHeap = LockedHeap::empty();
// A populated file mapping tracks VFS page indices, pins and per-VM
// owners. Allow for vector growth while moving these metadata arrays.
// File contents themselves are borrowed on demand from the image pool.
// RAM inodes are allocated in 64-entry chunks. Move 24 MiB from the
// fixed VFS page reserve into the heap without growing that combined budget.
const BYTES: usize = 32 << 20;
static mut STORAGE: [u8; BYTES] = [0; BYTES];

pub(super) fn init() {
    // SAFETY: the boot hart initializes the dedicated BSS interval once,
    // before any allocator client starts.
    unsafe { HEAP.lock().init(addr_of_mut!(STORAGE) as usize, BYTES) };
}
