//! Source: rCore-Tutorial-v3/ch5@a55bd5598a19cd5878af9bd8211540cff48dd4d1, GPL-3.0.
//! Imported/adapted 2026-11-17; modification details in THIRD_PARTY.md.
//! Implementation of [`PageTableEntry`] and [`PageTable`].

use super::user_buffer::{READ, USER, UserAccess, UserStringError, VALID, WRITE, user_buffer_end};
use super::{FrameTracker, PhysAddr, PhysPageNum, VirtAddr, VirtPageNum, frame_alloc};
use crate::config::PAGE_SIZE;
use alloc::vec;
use alloc::vec::Vec;
use bitflags::*;

#[cfg(feature = "disk-suite")]
mod private;

// RSW bit 9 by itself marks a file leaf reserved by the VM. Anonymous
// COW uses bit 8 to distinguish its independent use of bit 9.
#[cfg(feature = "disk-suite")]
const DEFERRED_FILE: usize = 1 << 9;

// The same bit on a valid file leaf denotes a logically writable private
// RAM mapping currently backed by the file cache.
#[cfg(feature = "disk-suite")]
struct FileCow {
    leaf: usize,
    page: usize,
}

#[cfg(feature = "disk-suite")]
// SAFETY: disk-suite traps, kernel copies and address-space changes run on one hart.
static FILE_COW: crate::sync::UPSafeCell<Vec<FileCow>> =
    unsafe { crate::sync::UPSafeCell::new(Vec::new()) };

bitflags! {
    pub struct PTEFlags: u8 {
        const V = VALID;
        const R = READ;
        const W = WRITE;
        const X = 1 << 3;
        const U = USER;
        const G = 1 << 5;
        const A = 1 << 6;
        const D = 1 << 7;
    }
}

#[derive(Copy, Clone)]
#[repr(C)]
/// page table entry structure
pub struct PageTableEntry {
    ///PTE
    pub bits: usize,
}

impl PageTableEntry {
    ///Create a PTE from ppn
    pub fn new(ppn: PhysPageNum, flags: PTEFlags) -> Self {
        #[cfg(feature = "disk-suite")]
        crate::trap::translations_changed();
        PageTableEntry {
            bits: ppn.0 << 10 | flags.bits as usize,
        }
    }
    ///Return an empty PTE
    pub fn empty() -> Self {
        #[cfg(feature = "disk-suite")]
        crate::trap::translations_changed();
        PageTableEntry { bits: 0 }
    }
    #[cfg(feature = "disk-suite")]
    fn deferred_file(&self) -> bool {
        !self.is_valid() && self.bits & (3 << 8) == DEFERRED_FILE
    }

    #[cfg(feature = "disk-suite")]
    fn pending(&self) -> &super::linux_vm_pages::MappedPage {
        debug_assert!(self.deferred_file());
        // SAFETY: the owning UserPage survives publication and remains live
        // for the duration of this non-scheduling, single-hart operation.
        unsafe { &*core::ptr::with_exposed_provenance(self.ppn().0) }
    }

    #[cfg(feature = "disk-suite")]
    fn publish_file(&mut self, write: bool) -> bool {
        let address = self.ppn().0;
        let Some((ppn, clean)) = self.pending().load(write) else {
            return false;
        };
        let mut flags = self.flags() | PTEFlags::V;
        let cow = clean && self.writable();
        if cow {
            let mut pages = FILE_COW.exclusive_access();
            if pages.try_reserve(1).is_err() {
                return false;
            }
            pages.push(FileCow {
                leaf: core::ptr::from_mut(self).expose_provenance(),
                page: address,
            });
            flags.remove(PTEFlags::W);
        }
        *self = Self::new(ppn, flags);
        if cow {
            self.bits |= DEFERRED_FILE;
        }
        true
    }

    #[cfg(feature = "disk-suite")]
    fn is_file_cow(&self) -> bool {
        self.is_valid() && self.bits & (3 << 8) == DEFERRED_FILE
    }

    #[cfg(feature = "disk-suite")]
    fn file_cow_index(&mut self, pages: &[FileCow]) -> usize {
        let leaf = core::ptr::from_mut(self).expose_provenance();
        pages
            .iter()
            .position(|entry| entry.leaf == leaf)
            .expect("private file COW leaf")
    }

    #[cfg(feature = "disk-suite")]
    fn resolve_file_store(&mut self) -> bool {
        if !self.is_file_cow() {
            return false;
        }
        let mut pages = FILE_COW.exclusive_access();
        let index = self.file_cow_index(&pages);
        // SAFETY: this entry is registered only while this leaf and its
        // UserPage are live. Unmap unregisters before releasing the page.
        let page = unsafe {
            &*core::ptr::with_exposed_provenance::<super::linux_vm_pages::MappedPage>(
                pages[index].page,
            )
        };
        let Some((ppn, _)) = page.load(true) else {
            return false;
        };
        pages.swap_remove(index);
        *self = Self::new(ppn, self.flags() | PTEFlags::W);
        true
    }

    ///Return 44bit ppn
    pub fn ppn(&self) -> PhysPageNum {
        (self.bits >> 10 & ((1usize << 44) - 1)).into()
    }
    ///Return 10bit flag
    pub fn flags(&self) -> PTEFlags {
        PTEFlags::from_bits(self.bits as u8).unwrap()
    }
    ///Check PTE valid
    pub fn is_valid(&self) -> bool {
        (self.flags() & PTEFlags::V) != PTEFlags::empty()
    }
    ///Check PTE readable
    pub fn readable(&self) -> bool {
        (self.flags() & PTEFlags::R) != PTEFlags::empty()
    }
    ///Check PTE writable
    pub fn writable(&self) -> bool {
        (self.flags() & PTEFlags::W) != PTEFlags::empty()
    }
    ///Check PTE executable
    pub fn executable(&self) -> bool {
        (self.flags() & PTEFlags::X) != PTEFlags::empty()
    }
}

pub struct PageTable {
    root_ppn: PhysPageNum,
    frames: Vec<FrameTracker>,
}

/// Assume that it won't oom when creating/mapping.
impl PageTable {
    #[cfg(feature = "disk-suite")]
    pub(super) fn table_frames(&self) -> usize {
        self.frames.len()
    }

    /// Allocate intermediate tables before replacing any existing user mappings.
    #[cfg(feature = "disk-suite")]
    pub(super) fn prepare_leaf(&mut self, vpn: VirtPageNum) -> Option<()> {
        self.find_pte_create(vpn).map(|_| ())
    }

    /// Reserve the intermediate tables of a nonempty, page-aligned user range.
    /// A single Sv39 level-0 table covers 512 consecutive leaf entries.
    #[cfg(feature = "disk-suite")]
    pub(super) fn prepare_user_range(&mut self, range: &core::ops::Range<usize>) -> Option<()> {
        const LEAF_SPAN: usize = PAGE_SIZE * (PAGE_SIZE / size_of::<PageTableEntry>());
        for index in range.start / LEAF_SPAN..range.end.div_ceil(LEAF_SPAN) {
            self.prepare_leaf(VirtAddr::from(index * LEAF_SPAN).floor())?;
        }
        Some(())
    }

    /// Change permissions of already populated user image or main-stack pages.
    /// A non-valid U-only entry retains its frame while PROT_NONE is in force.
    /// Unmapped guard pages have no such entry and cannot gain permissions here.
    #[cfg(feature = "disk-suite")]
    pub(super) fn protect_image(
        &mut self,
        range: core::ops::Range<usize>,
        prot: u8,
    ) -> Result<(), isize> {
        let vpns = range
            .step_by(PAGE_SIZE)
            .map(|addr| VirtAddr::from(addr).floor());
        for vpn in vpns.clone() {
            if !self
                .translate(vpn)
                .is_some_and(|pte| pte.flags().contains(PTEFlags::U))
            {
                return Err(-12);
            }
        }
        let flags = if prot == 0 {
            PTEFlags::U
        } else {
            super::linux_vm_pages::leaf_flags(prot) | PTEFlags::V
        };
        for vpn in vpns {
            // Preserve the zero/COW ownership and logical rights on stack pages.
            if self.protect_private(vpn, prot) {
                continue;
            }
            let pte = self.find_pte(vpn).expect("validated user image page");
            *pte = PageTableEntry::new(pte.ppn(), flags);
        }
        Ok(())
    }

    /// Copy a framed parent page into a newly allocated child frame. A single
    /// area may contain pages whose permissions were changed after ELF loading.
    pub(super) fn copy_framed_page(&mut self, parent: &Self, vpn: VirtPageNum) {
        let src = parent.translate(vpn).expect("parent area lost its frame");
        let dst = self.find_pte(vpn).expect("child area lost its frame");
        let ppn = dst.ppn();
        ppn.get_bytes_array()
            .copy_from_slice(src.ppn().get_bytes_array());
        *dst = PageTableEntry::new(ppn, src.flags());
    }

    pub fn new() -> Self {
        let frame = frame_alloc().unwrap();
        PageTable {
            root_ppn: frame.ppn,
            frames: vec![frame],
        }
    }
    /// Temporarily used to get arguments from user space.
    pub fn from_token(satp: usize) -> Self {
        Self {
            root_ppn: PhysPageNum::from(satp & ((1usize << 44) - 1)),
            frames: Vec::new(),
        }
    }
    fn find_pte_create(&mut self, vpn: VirtPageNum) -> Option<&mut PageTableEntry> {
        let idxs = vpn.indexes();
        let mut ppn = self.root_ppn;
        let mut result: Option<&mut PageTableEntry> = None;
        for (i, idx) in idxs.iter().enumerate() {
            let pte = &mut ppn.get_pte_array()[*idx];
            if i == 2 {
                result = Some(pte);
                break;
            }
            if !pte.is_valid() {
                // Reserve tracking space before publishing the intermediate
                // PTE, so callers can return ENOMEM without an unowned frame.
                self.frames.try_reserve(1).ok()?;
                let frame = frame_alloc()?;
                *pte = PageTableEntry::new(frame.ppn, PTEFlags::V);
                self.frames.push(frame);
            }
            ppn = pte.ppn();
        }
        result
    }
    fn find_pte(&self, vpn: VirtPageNum) -> Option<&mut PageTableEntry> {
        let idxs = vpn.indexes();
        let mut ppn = self.root_ppn;
        let mut result: Option<&mut PageTableEntry> = None;
        for (i, idx) in idxs.iter().enumerate() {
            let pte = &mut ppn.get_pte_array()[*idx];
            if i == 2 {
                result = Some(pte);
                break;
            }
            if !pte.is_valid()
                || pte
                    .flags()
                    .intersects(PTEFlags::R | PTEFlags::W | PTEFlags::X)
            {
                return None;
            }
            ppn = pte.ppn();
        }
        result
    }
    /// 共享地址空间内的线程陷入页只供内核使用，不能暴露用户位或执行位。
    #[cfg(feature = "disk-suite")]
    pub(super) fn map_thread_trap(&mut self, vpn: VirtPageNum, ppn: PhysPageNum) -> Option<()> {
        let pte = self.find_pte_create(vpn)?;
        if pte.bits != 0 {
            return None;
        }
        *pte = PageTableEntry::new(ppn, PTEFlags::V | PTEFlags::R | PTEFlags::W);
        Some(())
    }

    #[allow(unused)]
    pub fn map(&mut self, vpn: VirtPageNum, ppn: PhysPageNum, flags: PTEFlags) {
        let pte = self.find_pte_create(vpn).unwrap();
        assert_eq!(pte.bits, 0, "vpn {vpn:?} is mapped before mapping");
        *pte = PageTableEntry::new(ppn, flags | PTEFlags::V);
    }
    /// Record a pinned file frame in an invalid Sv39 leaf. The first allowed
    /// access publishes this entry; its owner retains the pin until unmap.
    #[cfg(feature = "disk-suite")]
    pub(super) fn defer_file(
        &mut self,
        vpn: VirtPageNum,
        page: &super::linux_vm_pages::MappedPage,
        flags: PTEFlags,
    ) {
        self.defer_files(vpn, core::slice::from_ref(page), flags);
    }

    // 所有中间表已预留。每次只借用同一张末级页表内的槽，
    // 跨 2 MiB 边界时重新查表，仍为每页记录独立的稳定描述符。
    #[cfg(feature = "disk-suite")]
    pub(super) fn defer_files(
        &mut self,
        mut vpn: VirtPageNum,
        mut pages: &[super::linux_vm_pages::MappedPage],
        flags: PTEFlags,
    ) {
        while !pages.is_empty() {
            let table = self.find_l0_table(vpn).expect("prepared file leaf");
            let tail = &mut table[vpn.indexes()[2]..];
            let n = tail.len().min(pages.len());
            for (pte, page) in tail.iter_mut().zip(&pages[..n]) {
                let address = core::ptr::from_ref(page).expose_provenance();
                assert_eq!(address >> 44, 0);
                assert_eq!(pte.bits, 0, "deferred file replaces a live PTE");
                *pte = PageTableEntry::new(PhysPageNum::from(address), flags);
                pte.bits |= DEFERRED_FILE;
            }
            vpn.0 += n;
            pages = &pages[n..];
        }
    }

    #[cfg(feature = "disk-suite")]
    pub(super) fn read_fault(&self, vpn: VirtPageNum) -> bool {
        let Some(table) = self.find_l0_table(vpn) else {
            return false;
        };
        let (leaf, tail) = table[vpn.indexes()[2]..]
            .split_first_mut()
            .expect("leaf index");
        let first = *leaf;
        if !first.deferred_file()
            || !first.flags().contains(PTEFlags::U | PTEFlags::R)
            || !leaf.publish_file(false)
        {
            return false;
        }
        // Fault around the requested page only on a hardware read. Stop
        // before a permission, mapping, cache or page-table boundary.
        let ro = PTEFlags::U | PTEFlags::R;
        if first.flags() == ro {
            for (index, next) in tail.iter_mut().take(31).enumerate() {
                let distance = index + 1;
                if !next.deferred_file() || next.flags() != ro {
                    break;
                }
                let Some(ppn) = next.pending().pin_neighbor(first.pending(), distance) else {
                    break;
                };
                *next = PageTableEntry::new(ppn, ro | PTEFlags::V);
            }
        }
        true
    }

    #[cfg(feature = "disk-suite")]
    pub(super) fn resolve_file(&self, vpn: VirtPageNum, access: PTEFlags) -> bool {
        let Some(pte) = self.find_pte(vpn) else {
            return false;
        };
        if pte.deferred_file() && pte.flags().contains(PTEFlags::U | access) {
            return pte.publish_file(access == PTEFlags::W);
        }
        access == PTEFlags::W && pte.resolve_file_store()
    }

    #[cfg(feature = "disk-suite")]
    pub(super) fn prefault_lock(&self, vpn: VirtPageNum) -> bool {
        if let Some(pte) = self.find_pte(vpn) {
            if pte.deferred_file() {
                return pte.publish_file(pte.writable());
            }
            if pte.is_file_cow() {
                return pte.resolve_file_store();
            }
        }
        self.prefault_private_write(vpn)
    }

    #[allow(unused)]
    pub fn unmap(&mut self, vpn: VirtPageNum) {
        let pte = self.find_pte(vpn).unwrap();
        let mapped = pte.is_valid() || pte.flags() == PTEFlags::U;
        #[cfg(feature = "disk-suite")]
        let mapped = mapped || pte.deferred_file();
        assert!(mapped, "vpn {vpn:?} is unmapped before unmapping");
        #[cfg(feature = "disk-suite")]
        if pte.is_file_cow() {
            let mut pages = FILE_COW.exclusive_access();
            let index = pte.file_cow_index(&pages);
            pages.swap_remove(index);
        }
        *pte = PageTableEntry::empty();
    }
    pub fn translate(&self, vpn: VirtPageNum) -> Option<PageTableEntry> {
        self.find_pte(vpn).map(|pte| *pte)
    }
    fn find_l0_table(&self, vpn: VirtPageNum) -> Option<&mut [PageTableEntry]> {
        let idxs = vpn.indexes();
        let mut ppn = self.root_ppn;
        for &idx in &idxs[..2] {
            let pte = &ppn.get_pte_array()[idx];
            if !pte.is_valid()
                || pte
                    .flags()
                    .intersects(PTEFlags::R | PTEFlags::W | PTEFlags::X)
            {
                return None;
            }
            ppn = pte.ppn();
        }
        Some(ppn.get_pte_array())
    }
    fn resolve_leaf_pte(
        pte: &mut PageTableEntry,
        offset: usize,
        access: UserAccess,
    ) -> Option<*mut u8> {
        #[cfg(feature = "disk-suite")]
        {
            if pte.deferred_file()
                && access.allows((pte.flags() | PTEFlags::V).bits())
                && !pte.publish_file(matches!(access, UserAccess::Write))
            {
                return None;
            }
            if matches!(access, UserAccess::Write) && !pte.writable() && !pte.resolve_file_store() {
                pte.resolve_private_store();
            }
        }
        if !access.allows(pte.flags().bits()) {
            return None;
        }
        let page: PhysAddr = pte.ppn().into();
        Some((usize::from(page) + offset) as *mut u8)
    }
    fn user_byte_address(&self, va: VirtAddr, access: UserAccess) -> Option<*mut u8> {
        let pte = self.find_pte(va.floor())?;
        Self::resolve_leaf_pte(pte, va.page_offset(), access)
    }
    pub fn token(&self) -> usize {
        8usize << 60 | self.root_ppn.0
    }
}
/// Preflight a vector without building a list of physical addresses. The
/// caller copies separately, and must never rely on a saved translation.
/// Use the same leaf resolution as the copy, including deferred and COW pages.
#[cfg(feature = "disk-suite")]
pub(crate) fn check_user_range(
    token: usize,
    mut start: usize,
    len: usize,
    access: UserAccess,
) -> bool {
    // 先检查整个区间是否越界，再按实际读写方向逐页检查。首尾页即使都可访问，
    // 中间仍可能有缺页或只读页。检查结果只适用于当前映射。
    let Some(end) = user_buffer_end(start, len) else {
        return false;
    };
    let table = PageTable::from_token(token);
    while start < end {
        let va = VirtAddr::from(start);
        if table.user_byte_address(va, access).is_none() {
            return false;
        }
        start += (end - start).min(PAGE_SIZE - va.page_offset());
    }
    true
}

/// Resolve the complete user buffer before the caller accesses any of its bytes.
/// Returned raw pointers are usable only while the same process mapping is live.
pub(crate) fn translated_byte_buffer(
    token: usize,
    ptr: *const u8,
    len: usize,
    access: UserAccess,
) -> Option<impl Iterator<Item = (*mut u8, usize)>> {
    let page_table = PageTable::from_token(token);
    let mut start = ptr as usize;
    let end = user_buffer_end(start, len)?;
    // Scalar syscall arguments usually fit in a single page.
    let mut first = None;
    let mut rest = Vec::new();
    while start < end {
        let va = VirtAddr::from(start);
        let address = page_table.user_byte_address(va, access)?;
        let length = (end - start).min(PAGE_SIZE - va.page_offset());
        if first.is_none() {
            first = Some((address, length));
        } else {
            rest.try_reserve(1).ok()?;
            rest.push((address, length));
        }
        start += length;
    }
    Some(first.into_iter().chain(rest))
}

/// Resolve one writable user byte without allocating a buffer list.
pub(crate) fn writable_user_byte(token: usize, ptr: *const u8) -> Option<*mut u8> {
    user_buffer_end(ptr as usize, 1)?;
    PageTable::from_token(token).user_byte_address(VirtAddr::from(ptr as usize), UserAccess::Write)
}
/// Copy a bounded C string using the active task's readable user mappings.
pub(crate) fn read_user_c_string(
    token: usize,
    ptr: *const u8,
    destination: &mut [u8],
) -> Result<&[u8], UserStringError> {
    let page_table = PageTable::from_token(token);
    let start = ptr as usize;
    let mut written = 0;
    while written < destination.len() {
        let address = start.checked_add(written).ok_or(UserStringError::Fault)?;
        user_buffer_end(address, 1).ok_or(UserStringError::Fault)?;
        let va = VirtAddr::from(address);
        let source = page_table
            .user_byte_address(va, UserAccess::Read)
            .ok_or(UserStringError::Fault)?;
        let page_avail = PAGE_SIZE - va.page_offset();
        let step = page_avail.min(destination.len() - written);
        // SAFETY: the validated single-page mapping is live for this non-scheduling copy.
        let slice = unsafe { core::slice::from_raw_parts(source, step) };
        if let Some(nul) = slice.iter().position(|&b| b == 0) {
            destination[written..written + nul].copy_from_slice(&slice[..nul]);
            return Ok(&destination[..written + nul]);
        }
        destination[written..written + step].copy_from_slice(slice);
        written += step;
    }
    Err(UserStringError::TooLong)
}

/// Validate and translate a single-page resident user buffer in one Sv39 walk
/// without mutating PTEs. Returns `(phys_ptr, is_executable)`.
#[cfg(feature = "disk-suite")]
#[inline]
pub(crate) fn resident_user_slice(
    token: usize,
    start: usize,
    len: usize,
    access: UserAccess,
) -> Option<(*mut u8, bool)> {
    let offset = start & (PAGE_SIZE - 1);
    if len == 0 || len > PAGE_SIZE - offset {
        return None;
    }
    user_buffer_end(start, len)?;
    let pte = PageTable::from_token(token).translate(VirtAddr::from(start).floor())?;
    let flags = pte.flags();
    if !access.allows(flags.bits()) {
        return None;
    }
    let page: PhysAddr = pte.ppn().into();
    Some((
        (usize::from(page) + offset) as *mut u8,
        flags.contains(PTEFlags::X),
    ))
}

/// Read from a live user mapping. Exit handlers may be visiting another TID.
#[cfg(feature = "disk-suite")]
pub(crate) fn copy_from_user(token: usize, ptr: *const u8, mut output: &mut [u8]) -> Option<()> {
    let len = output.len();
    if len == 0 {
        return Some(());
    }
    let start = ptr as usize;
    let end = user_buffer_end(start, len)?;
    let page_table = PageTable::from_token(token);
    let va = VirtAddr::from(start);
    let first_len = (end - start).min(PAGE_SIZE - va.page_offset());
    let first_src = page_table.user_byte_address(va, UserAccess::Read)?;
    if first_len == len {
        // SAFETY: single validated readable user page on this non-scheduling hart.
        unsafe { crate::disk::fast_copy_bytes(first_src, output.as_mut_ptr(), len) };
        return Some(());
    }
    const STACK_CHUNKS: usize = 32;
    let mut chunks = [(core::ptr::null_mut::<u8>(), 0usize); STACK_CHUNKS];
    chunks[0] = (first_src, first_len);
    let mut count = 1;
    let mut cur = start + first_len;
    while cur < end && count < STACK_CHUNKS {
        let vpn = VirtAddr::from(cur).floor();
        let l0 = page_table.find_l0_table(vpn)?;
        let mut idx = vpn.indexes()[2];
        while cur < end && idx < 512 && count < STACK_CHUNKS {
            let offset = cur & (PAGE_SIZE - 1);
            let src = PageTable::resolve_leaf_pte(&mut l0[idx], offset, UserAccess::Read)?;
            let step = (end - cur).min(PAGE_SIZE - offset);
            chunks[count] = (src, step);
            count += 1;
            cur += step;
            idx += 1;
        }
    }
    if cur < end {
        let tail = translated_byte_buffer(token, cur as *const u8, end - cur, UserAccess::Read)?;
        for &(source, step) in &chunks[..count] {
            let (part, rest) = output.split_at_mut(step);
            // SAFETY: every page in the full range was validated for read access.
            unsafe { crate::disk::fast_copy_bytes(source, part.as_mut_ptr(), step) };
            output = rest;
        }
        for (source, step) in tail {
            let (part, rest) = output.split_at_mut(step);
            // SAFETY: every page in the full range was validated for read access.
            unsafe { crate::disk::fast_copy_bytes(source, part.as_mut_ptr(), step) };
            output = rest;
        }
        return Some(());
    }
    for &(source, step) in &chunks[..count] {
        let (part, rest) = output.split_at_mut(step);
        // SAFETY: every page in the full range was validated for read access.
        unsafe { crate::disk::fast_copy_bytes(source, part.as_mut_ptr(), step) };
        output = rest;
    }
    Some(())
}

/// Write kernel bytes into the active task after checking every destination page.
pub(crate) fn copy_to_user(token: usize, ptr: *mut u8, mut bytes: &[u8]) -> Option<()> {
    let len = bytes.len();
    if len == 0 {
        return Some(());
    }
    let start = ptr as usize;
    let end = user_buffer_end(start, len)?;
    let page_table = PageTable::from_token(token);
    let va = VirtAddr::from(start);
    let first_len = (end - start).min(PAGE_SIZE - va.page_offset());
    let first_dst = page_table.user_byte_address(va, UserAccess::Write)?;
    if first_len == len {
        // SAFETY: single validated writable user page on this non-scheduling hart.
        #[cfg(feature = "disk-suite")]
        unsafe {
            crate::disk::fast_copy_bytes(bytes.as_ptr(), first_dst, len);
        }
        #[cfg(not(feature = "disk-suite"))]
        unsafe {
            core::ptr::copy_nonoverlapping(bytes.as_ptr(), first_dst, len);
        }
        return Some(());
    }
    const STACK_CHUNKS: usize = 32;
    let mut chunks = [(core::ptr::null_mut::<u8>(), 0usize); STACK_CHUNKS];
    chunks[0] = (first_dst, first_len);
    let mut count = 1;
    let mut cur = start + first_len;
    while cur < end && count < STACK_CHUNKS {
        let vpn = VirtAddr::from(cur).floor();
        let l0 = page_table.find_l0_table(vpn)?;
        let mut idx = vpn.indexes()[2];
        while cur < end && idx < 512 && count < STACK_CHUNKS {
            let offset = cur & (PAGE_SIZE - 1);
            let dst = PageTable::resolve_leaf_pte(&mut l0[idx], offset, UserAccess::Write)?;
            let step = (end - cur).min(PAGE_SIZE - offset);
            chunks[count] = (dst, step);
            count += 1;
            cur += step;
            idx += 1;
        }
    }
    if cur < end {
        let tail = translated_byte_buffer(token, cur as *const u8, end - cur, UserAccess::Write)?;
        for &(address, length) in &chunks[..count] {
            let (part, remaining) = bytes.split_at(length);
            // SAFETY: every page in the full range was validated writable before the first store.
            #[cfg(feature = "disk-suite")]
            unsafe {
                crate::disk::fast_copy_bytes(part.as_ptr(), address, length);
            }
            #[cfg(not(feature = "disk-suite"))]
            unsafe {
                core::ptr::copy_nonoverlapping(part.as_ptr(), address, length);
            }
            bytes = remaining;
        }
        for (address, length) in tail {
            let (part, remaining) = bytes.split_at(length);
            // SAFETY: every page in the full range was validated writable before the first store.
            #[cfg(feature = "disk-suite")]
            unsafe {
                crate::disk::fast_copy_bytes(part.as_ptr(), address, length);
            }
            #[cfg(not(feature = "disk-suite"))]
            unsafe {
                core::ptr::copy_nonoverlapping(part.as_ptr(), address, length);
            }
            bytes = remaining;
        }
        return Some(());
    }
    for &(address, length) in &chunks[..count] {
        let (part, remaining) = bytes.split_at(length);
        // SAFETY: every page in the full range was validated writable before the first store.
        #[cfg(feature = "disk-suite")]
        unsafe {
            crate::disk::fast_copy_bytes(part.as_ptr(), address, length);
        }
        #[cfg(not(feature = "disk-suite"))]
        unsafe {
            core::ptr::copy_nonoverlapping(part.as_ptr(), address, length);
        }
        bytes = remaining;
    }
    Some(())
}

/// Zero `len` writable user bytes after validating every destination page.
#[cfg(feature = "disk-suite")]
pub(crate) fn zero_user(token: usize, ptr: *mut u8, len: usize) -> Option<()> {
    if len == 0 {
        return Some(());
    }
    let start = ptr as usize;
    let end = user_buffer_end(start, len)?;
    let page_table = PageTable::from_token(token);
    let va = VirtAddr::from(start);
    let first_len = (end - start).min(PAGE_SIZE - va.page_offset());
    let first_dst = page_table.user_byte_address(va, UserAccess::Write)?;
    if first_len == len {
        // SAFETY: single validated writable user page on this non-scheduling hart.
        unsafe { crate::disk::fast_zero_bytes(first_dst, len) };
        return Some(());
    }
    const STACK_CHUNKS: usize = 32;
    let mut chunks = [(core::ptr::null_mut::<u8>(), 0usize); STACK_CHUNKS];
    chunks[0] = (first_dst, first_len);
    let mut count = 1;
    let mut cur = start + first_len;
    while cur < end && count < STACK_CHUNKS {
        let vpn = VirtAddr::from(cur).floor();
        let l0 = page_table.find_l0_table(vpn)?;
        let mut idx = vpn.indexes()[2];
        while cur < end && idx < 512 && count < STACK_CHUNKS {
            let offset = cur & (PAGE_SIZE - 1);
            let dst = PageTable::resolve_leaf_pte(&mut l0[idx], offset, UserAccess::Write)?;
            let step = (end - cur).min(PAGE_SIZE - offset);
            chunks[count] = (dst, step);
            count += 1;
            cur += step;
            idx += 1;
        }
    }
    if cur < end {
        let tail = translated_byte_buffer(token, cur as *const u8, end - cur, UserAccess::Write)?;
        for &(address, length) in &chunks[..count] {
            // SAFETY: every page in the full range was validated writable before the first store.
            unsafe { crate::disk::fast_zero_bytes(address, length) };
        }
        for (address, length) in tail {
            // SAFETY: every page in the full range was validated writable before the first store.
            unsafe { crate::disk::fast_zero_bytes(address, length) };
        }
        return Some(());
    }
    for &(address, length) in &chunks[..count] {
        // SAFETY: every page in the full range was validated writable before the first store.
        unsafe { crate::disk::fast_zero_bytes(address, length) };
    }
    Some(())
}
