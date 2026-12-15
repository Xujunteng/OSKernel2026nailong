//! Source: rCore-Tutorial-v3/ch5@a55bd5598a19cd5878af9bd8211540cff48dd4d1, GPL-3.0.
//! Imported/adapted 2026-11-17; modification details in THIRD_PARTY.md.
//! Implementation of [`FrameAllocator`] which
//! controls all the frames in the operating system.
use super::{PhysAddr, PhysPageNum};
use crate::config::PAGE_SIZE;
use crate::sync::UPSafeCell;
use alloc::vec::Vec;
use core::fmt::{self, Debug, Formatter};
use lazy_static::*;

/// manage a frame which has the same lifecycle as the tracker
pub struct FrameTracker {
    /// Physical page owned by this tracker.
    pub ppn: PhysPageNum,
    #[cfg(feature = "disk-suite")]
    shared_anon: bool,
}

/// Zero the full page in aligned groups without a call to the generic byte fill.
fn clear_frame(page: PhysPageNum) {
    const { assert!(PAGE_SIZE.is_multiple_of(64)) };
    for block in page.get_mut::<[[u64; 8]; PAGE_SIZE / 64]>() {
        for word in block {
            // SAFETY: this frame is exclusively owned and page-aligned. Volatile
            // stores keep the RV compiler from folding the loop back into memset.
            unsafe { core::ptr::write_volatile(word, 0) };
        }
    }
}

impl FrameTracker {
    ///Create an empty `FrameTracker`
    pub fn new(ppn: PhysPageNum) -> Self {
        clear_frame(ppn);
        Self {
            ppn,
            #[cfg(feature = "disk-suite")]
            shared_anon: false,
        }
    }
}

impl Debug for FrameTracker {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.write_fmt(format_args!("FrameTracker:PPN={:#x}", self.ppn.0))
    }
}

impl Drop for FrameTracker {
    fn drop(&mut self) {
        let mut allocator = FRAME_ALLOCATOR.exclusive_access();
        #[cfg(feature = "disk-suite")]
        if self.shared_anon {
            allocator.shared_anon -= 1;
        }
        allocator.dealloc(self.ppn);
    }
}

trait FrameAllocator {
    fn new() -> Self;
    fn alloc(&mut self) -> Option<PhysPageNum>;
    fn dealloc(&mut self, ppn: PhysPageNum);
}
/// an implementation for frame allocator
pub struct StackFrameAllocator {
    start: usize,
    #[cfg(feature = "disk-suite")]
    shared_anon: usize,
    current: usize,
    end: usize,
    recycled: Vec<usize>,
    // Only private anonymous PTEs use positive reference counts. The free
    // marker also keeps release of a large sparse mapping linear in its size.
    #[cfg(feature = "disk-suite")]
    private_refs: Vec<u32>,
}

impl StackFrameAllocator {
    pub fn init(&mut self, l: PhysPageNum, r: PhysPageNum) {
        self.start = l.0;
        self.current = l.0;
        self.end = r.0;
        #[cfg(feature = "disk-suite")]
        self.private_refs.resize(self.end - self.start, 0);
        println!("last {} Physical Frames.", self.end - self.current);
    }
}
impl FrameAllocator for StackFrameAllocator {
    fn new() -> Self {
        Self {
            start: 0,
            #[cfg(feature = "disk-suite")]
            shared_anon: 0,
            current: 0,
            end: 0,
            recycled: Vec::new(),
            #[cfg(feature = "disk-suite")]
            private_refs: Vec::new(),
        }
    }
    fn alloc(&mut self) -> Option<PhysPageNum> {
        if let Some(ppn) = self.recycled.pop() {
            #[cfg(feature = "disk-suite")]
            {
                let count = &mut self.private_refs[ppn - self.start];
                debug_assert_eq!(*count, u32::MAX);
                *count = 0;
            }
            Some(ppn.into())
        } else if self.current == self.end {
            None
        } else {
            self.current += 1;
            Some((self.current - 1).into())
        }
    }
    fn dealloc(&mut self, ppn: PhysPageNum) {
        let ppn = ppn.0;
        // validity check
        assert!(
            (self.start..self.current).contains(&ppn),
            "invalid frame {ppn:#x}"
        );
        #[cfg(feature = "disk-suite")]
        {
            let count = &mut self.private_refs[ppn - self.start];
            assert_eq!(*count, 0, "frame is shared or already free");
            *count = u32::MAX;
        }
        #[cfg(not(feature = "disk-suite"))]
        assert!(!self.recycled.contains(&ppn), "frame already free");
        // recycle
        self.recycled.push(ppn);
    }
}

type FrameAllocatorImpl = StackFrameAllocator;

lazy_static! {
    /// frame allocator instance through lazy_static!
    pub static ref FRAME_ALLOCATOR: UPSafeCell<FrameAllocatorImpl> =
        unsafe { UPSafeCell::new(FrameAllocatorImpl::new()) };
}
/// Initialize the physical page pool after the kernel image.
pub fn init_frame_allocator() {
    unsafe extern "C" {
        safe fn ekernel();
    }
    FRAME_ALLOCATOR.exclusive_access().init(
        PhysAddr::from(linker_symbol_addr!(ekernel)).ceil(),
        PhysAddr::from(crate::device_tree::memory_end()).floor(),
    );
}
/// allocate a frame
pub fn frame_alloc() -> Option<FrameTracker> {
    FRAME_ALLOCATOR
        .exclusive_access()
        .alloc()
        .map(FrameTracker::new)
}

#[cfg(feature = "disk-suite")]
pub(super) fn free_frames() -> usize {
    frame_memory().free
}

/// Copy a pinned page into a freshly allocated, disjoint frame. As in
/// clear_frame, avoid lowering aligned page operations to byte loops.
#[cfg(feature = "disk-suite")]
pub(super) fn copy_frame(dst: PhysPageNum, src: PhysPageNum) {
    const { assert!(PAGE_SIZE.is_multiple_of(64)) };
    assert_ne!(dst, src);
    let input = src.get_mut::<[[u64; 8]; PAGE_SIZE / 64]>();
    let output = dst.get_mut::<[[u64; 8]; PAGE_SIZE / 64]>();
    for (source, target) in input.iter().zip(output) {
        for (word, value) in target.iter_mut().zip(source) {
            // SAFETY: the destination frame is exclusive and page aligned.
            unsafe { core::ptr::write_volatile(word, *value) };
        }
    }
}

/// Resolve a write into private anonymous memory. Each resident leaf owns
/// one reference. A missing source denotes the permanent read-only zero page.
#[cfg(feature = "disk-suite")]
pub(super) fn make_private_writable(source: Option<PhysPageNum>) -> Option<PhysPageNum> {
    let mut allocator = FRAME_ALLOCATOR.exclusive_access();
    let start = allocator.start;
    if let Some(ppn) = source
        && allocator.private_refs[ppn.0 - start] == 1
    {
        return Some(ppn);
    }
    let fresh = allocator.alloc()?;
    allocator.private_refs[fresh.0 - start] = 1;
    if let Some(ppn) = source {
        let refs = &mut allocator.private_refs[ppn.0 - start];
        assert!((2..u32::MAX).contains(refs));
        copy_frame(fresh, ppn);
        *refs -= 1;
    } else {
        clear_frame(fresh);
    }
    Some(fresh)
}

#[cfg(feature = "disk-suite")]
pub(super) fn retain_private(ppn: PhysPageNum) {
    let mut allocator = FRAME_ALLOCATOR.exclusive_access();
    let index = ppn.0 - allocator.start;
    let refs = &mut allocator.private_refs[index];
    // Each independent address space can own at most one reference to this
    // frame per fork lineage; the suite's PID namespace is much smaller.
    assert!((1..u32::MAX - 1).contains(refs));
    *refs += 1;
}

#[cfg(feature = "disk-suite")]
pub(super) fn release_private(ppn: PhysPageNum) {
    let mut allocator = FRAME_ALLOCATOR.exclusive_access();
    let index = ppn.0 - allocator.start;
    let refs = &mut allocator.private_refs[index];
    assert!((1..u32::MAX).contains(refs));
    *refs -= 1;
    if *refs == 0 {
        allocator.dealloc(ppn);
    }
}

/// Count a MAP_SHARED anonymous page once for the full lifetime of its backing.
/// Fork shares the Arc containing this tracker. Only its final drop subtracts it.
#[cfg(feature = "disk-suite")]
pub(super) fn alloc_shared_anon() -> Option<FrameTracker> {
    let mut frame = frame_alloc()?;
    frame.shared_anon = true;
    FRAME_ALLOCATOR.exclusive_access().shared_anon += 1;
    Some(frame)
}

#[cfg(feature = "disk-suite")]
pub(crate) fn frame_memory() -> crate::disk::MemoryPages {
    let a = FRAME_ALLOCATOR.exclusive_access();
    crate::disk::MemoryPages {
        total: a.end - a.start,
        free: a.end - a.current + a.recycled.len(),
        shared: a.shared_anon,
        cached: a.shared_anon,
    }
}

#[allow(unused)]
/// a simple test for frame allocator
pub fn frame_allocator_test() {
    let mut v: Vec<FrameTracker> = Vec::new();
    for i in 0..5 {
        let frame = frame_alloc().unwrap();
        println!("{:?}", frame);
        v.push(frame);
    }
    v.clear();
    for i in 0..5 {
        let frame = frame_alloc().unwrap();
        println!("{:?}", frame);
        v.push(frame);
    }
    drop(v);
    println!("frame_allocator_test passed!");
}
