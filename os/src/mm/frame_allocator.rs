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
    #[cfg(feature = "disk-suite")]
    {
        // SAFETY: 分配器刚取得此完整普通页，尚未发布给任何持有者。
        if unsafe { super::block_zero::try_pages::<PAGE_SIZE>(page.get_bytes_array().as_mut_ptr()) }
        {
            return;
        }
    }
    const { assert!(PAGE_SIZE.is_multiple_of(256)) };
    for block in page.get_mut::<[[u64; 32]; PAGE_SIZE / 256]>() {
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
    // Only private anonymous and ELF PTEs use positive reference counts.
    // The free marker keeps release of sparse mappings linear in their size.
    #[cfg(feature = "disk-suite")]
    private_refs: Vec<u32>,
    // Active image first, then most recently used. A shell helper, its
    // interpreter and the next executable can alternate without thrashing.
    #[cfg(feature = "disk-suite")]
    text: [TextImage; 3],
}

#[cfg(feature = "disk-suite")]
#[derive(Default)]
struct TextImage {
    key: Option<(u32, usize)>,
    pages: Vec<PhysPageNum>,
}

impl StackFrameAllocator {
    #[cfg(feature = "disk-suite")]
    fn alloc_private(&mut self) -> Option<PhysPageNum> {
        let ppn = self.alloc()?;
        self.private_refs[ppn.0 - self.start] = 1;
        Some(ppn)
    }

    #[cfg(feature = "disk-suite")]
    fn release_private(&mut self, ppn: PhysPageNum) {
        let refs = &mut self.private_refs[ppn.0 - self.start];
        assert!((1..u32::MAX).contains(refs));
        *refs -= 1;
        if *refs == 0 {
            self.dealloc(ppn);
        }
    }

    #[cfg(feature = "disk-suite")]
    fn clear_image(&mut self, index: usize) {
        self.text[index].key = None;
        while let Some(ppn) = self.text[index].pages.pop() {
            self.release_private(ppn);
        }
    }
    #[cfg(feature = "disk-suite")]
    fn clear_text(&mut self) {
        for i in 0..self.text.len() {
            self.clear_image(i);
        }
    }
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
            #[cfg(feature = "disk-suite")]
            text: Default::default(),
        }
    }
    fn alloc(&mut self) -> Option<PhysPageNum> {
        #[cfg(feature = "disk-suite")]
        if self.current == self.end && self.recycled.is_empty() {
            self.clear_text();
        }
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
pub(super) fn have_frames(needed: usize) -> bool {
    let mut a = FRAME_ALLOCATOR.exclusive_access();
    if a.end - a.current + a.recycled.len() < needed {
        a.clear_text();
    }
    a.end - a.current + a.recycled.len() >= needed
}

/// Both executable and PT_INTERP loaders resolve permissions on every exec.
/// Only immutable EXT4 data has a key. None also invalidates at group
/// boundaries and on drop_caches. Live PTEs keep their own references.
#[cfg(feature = "disk-suite")]
pub(crate) fn select_exec_text(key: Option<(u32, usize)>) {
    let mut a = FRAME_ALLOCATOR.exclusive_access();
    if key.is_none() {
        a.clear_text();
        return;
    }
    let index = a
        .text
        .iter()
        .position(|image| image.key == key)
        .unwrap_or_else(|| {
            let last = a.text.len() - 1;
            a.clear_image(last);
            a.text[last].key = key;
            last
        });
    a.text[..=index].rotate_right(1);
}

/// Copy a complete, aligned page into a fresh frame. Like clear_frame,
/// keep the RV compiler from lowering the loop to byte operations.
#[cfg(feature = "disk-suite")]
fn copy_words(dst: PhysPageNum, input: &[[u64; 8]; PAGE_SIZE / 64]) {
    const { assert!(PAGE_SIZE.is_multiple_of(64)) };
    let output = dst.get_mut::<[[u64; 8]; PAGE_SIZE / 64]>();
    for (source, target) in input.iter().zip(output) {
        for (word, value) in target.iter_mut().zip(source) {
            // SAFETY: the destination frame is exclusive and page aligned.
            unsafe { core::ptr::write_volatile(word, *value) };
        }
    }
}

/// Allocate a file snapshot without clearing a frame we overwrite in full.
#[cfg(feature = "disk-suite")]
pub(super) fn clone_frame(src: PhysPageNum) -> Option<FrameTracker> {
    let ppn = FRAME_ALLOCATOR.exclusive_access().alloc()?;
    assert_ne!(ppn, src);
    copy_words(ppn, src.get_mut());
    Some(FrameTracker {
        ppn,
        shared_anon: false,
    })
}

/// Initialize the whole PT_LOAD page before publishing it. Only complete
/// file pages may bypass clearing. Interpreter scratch can be unaligned.
#[cfg(feature = "disk-suite")]
pub(super) fn image_frame(
    offset: usize,
    bytes: &[u8],
    text_index: Option<usize>,
) -> Option<PhysPageNum> {
    let mut a = FRAME_ALLOCATOR.exclusive_access();
    let index = text_index
        .filter(|&i| i < 512 && offset == 0 && bytes.len() == PAGE_SIZE && a.text[0].key.is_some());
    if let Some(i) = index
        && let Some(&ppn) = a.text[0].pages.get(i)
    {
        drop(a);
        retain_private(ppn);
        return Some(ppn);
    }
    let ppn = a.alloc_private()?;
    if offset == 0 && bytes.len() == PAGE_SIZE {
        // SAFETY: the input is one initialized page. Every bit pattern is
        // valid for u64, and the cast is used only for aligned staging data.
        if bytes.as_ptr().cast::<u64>().is_aligned() {
            let words = unsafe { &*bytes.as_ptr().cast::<[[u64; 8]; PAGE_SIZE / 64]>() };
            copy_words(ppn, words);
        } else {
            ppn.get_bytes_array().copy_from_slice(bytes);
        }
    } else {
        clear_frame(ppn);
        ppn.get_bytes_array()[offset..offset + bytes.len()].copy_from_slice(bytes);
    }
    // Keep at most 2 MiB per image of contiguous, complete, immutable file pages.
    // No copy or user mapping is published until initialization finishes.
    if index == Some(a.text[0].pages.len())
        && a.text[0].key.is_some()
        && a.text[0].pages.try_reserve(1).is_ok()
    {
        let start = a.start;
        a.private_refs[ppn.0 - start] += 1;
        a.text[0].pages.push(ppn);
    }
    Some(ppn)
}

/// Resolve a write into private anonymous memory. Each resident leaf owns
/// one reference. A missing source denotes the permanent read-only zero page.
#[cfg(feature = "disk-suite")]
pub(super) fn make_private_writable(
    source: Option<PhysPageNum>,
    reclaim: bool,
) -> Option<PhysPageNum> {
    let mut allocator = FRAME_ALLOCATOR.exclusive_access();
    // Evict before checking exclusivity. The cache might hold the only
    // other reference to a page made writable by mprotect.
    if allocator.current == allocator.end && allocator.recycled.is_empty() {
        // The resident path cannot reclaim cached text. Check the free
        // list under the same borrow as alloc_private, before alloc can
        // evict any page. On a miss the original store takes a full trap.
        if !reclaim {
            return None;
        }
        allocator.clear_text();
    }
    let start = allocator.start;
    if let Some(ppn) = source
        && allocator.private_refs[ppn.0 - start] == 1
    {
        return Some(ppn);
    }
    let fresh = allocator.alloc_private()?;
    if let Some(ppn) = source {
        let refs = &mut allocator.private_refs[ppn.0 - start];
        assert!((2..u32::MAX).contains(refs));
        assert_ne!(fresh, ppn);
        copy_words(fresh, ppn.get_mut());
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
    FRAME_ALLOCATOR.exclusive_access().release_private(ppn);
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
        cached: a.shared_anon + a.text.iter().map(|image| image.pages.len()).sum::<usize>(),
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
