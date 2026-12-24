// SPDX-License-Identifier: GPL-3.0-only
//! Anonymous and file-backed pages for the single-hart LoongArch disk suite.
//! 各任务保留自己的软件页记录。当前任务使用活动根表，满足 can_park 的根表
//! 还可由调度器暂存。文件截断等操作需同步撤销失效的备用根表，
//! 避免切换回来时重新使用过期叶项。私有页在需要分离时经写故障处理。
use super::SuiteFiles;
use super::suite_process::LIMIT;
use crate::la::mm::{AddressSpace, PAGE_SIZE};
use crate::la_user_elf::{VM_BASE as BASE, VM_BYTES};
use crate::linux_vm::{
    ARENA_PAGES, MAP_SHARED, PAGE, VmLayout, populate_private, sync_mapped_range,
};
use crate::vfs::{FileIdentity, FilePage, FileState, MappingSource};
use alloc::vec::Vec;
use core::ops::Range;
use core::ptr::{NonNull, addr_of_mut};

#[path = "la_suite_shm.rs"]
pub(super) mod shm;

// The shared pool can back one complete VM arena. An isolated process may
// populate an admitted private range even when a libc buffer is growing and
// its previous allocation is still live. Untouched pages remain lazy.
const FRAMES: usize = ARENA_PAGES;
// Only sparse private writes can borrow high RAM. Bound the ID space and
// metadata independently of the virtual window and the fixed low-RAM pool.
const MAX_LOANS: usize = (128 << 20) / PAGE;
const _: () = assert!(FRAMES + MAX_LOANS <= u16::MAX as usize);
const ENOMEM: isize = -12;
const _: () = assert!(PAGE == PAGE_SIZE && FRAMES < u16::MAX as usize && LIMIT < 32768);
// Fixed-address images may shorten this per-process brk/mmap interval.
const _: () = assert!(BASE.is_multiple_of(2 << 20) && ARENA_PAGES * PAGE == VM_BYTES);

#[repr(C, align(4096))]
struct Page([u8; PAGE]);
static ZERO: Page = Page([0; PAGE]);
static mut DATA: [Page; FRAMES] = [const { Page([0; PAGE]) }; FRAMES];

#[derive(Clone, Copy)]
enum Backing {
    Empty,
    // A private anonymous page whose first hardware access was a read.
    Zero,
    Shm(u16, u8),
    // Nonzero frame ID in the private arena.
    Anon(u16),
    Shared(u16),
    PendingFile(u16),
    ResidentFile(u16),
}

// Keep the per-page representation compact for all 416 process slots.
const _: () = assert!(core::mem::size_of::<Backing>() == 4);

impl Backing {
    fn address(self, refs: &FramePool) -> Option<NonNull<u8>> {
        match self {
            Self::Empty | Self::PendingFile(_) => None,
            Self::Zero => NonNull::new(ZERO.0.as_ptr().cast_mut()),
            Self::Anon(id) => NonNull::new(refs.anon_data(id)),
            Self::Shared(id) | Self::Shm(id, _) => NonNull::new(data(id)),
            Self::ResidentFile(slot) => NonNull::new(refs.resident(slot).page.address()),
        }
    }

    fn release(&mut self, refs: &mut FramePool, files: &mut FileState) {
        let mapping = match core::mem::replace(self, Self::Empty) {
            Self::Empty | Self::Zero | Self::Shm(_, _) => return,
            Self::Anon(id) | Self::Shared(id) => {
                refs.release(id);
                return;
            }
            Self::PendingFile(mapping) => mapping,
            Self::ResidentFile(slot) => refs.release_resident(slot),
        };
        refs.release_mapping(mapping, files);
    }
}

#[derive(Clone, Copy)]
struct PageBits {
    words: [u64; ARENA_PAGES.div_ceil(64)],
    // Words past this cursor are known empty, even after slot reuse.
    end: usize,
}

impl PageBits {
    const EMPTY: Self = Self {
        words: [0; ARENA_PAGES.div_ceil(64)],
        end: 0,
    };
    fn clear(&mut self) {
        self.words[..self.end].fill(0);
        self.end = 0;
    }

    fn indices(&self) -> impl Iterator<Item = usize> + '_ {
        self.words[..self.end]
            .iter()
            .enumerate()
            .flat_map(|(word, &bits)| {
                let mut bits = bits;
                core::iter::from_fn(move || {
                    if bits == 0 {
                        return None;
                    }
                    let bit = bits.trailing_zeros() as usize;
                    bits &= bits - 1;
                    Some(word * 64 + bit)
                })
            })
    }

    fn insert(&mut self, i: usize) {
        self.end = self.end.max(i / 64 + 1);
        self.words[i / 64] |= 1 << (i % 64);
    }

    // 仅更新半开区间覆盖的位。末尾不足一字时保留两侧邻页的原值。
    fn set_range(&mut self, range: Range<usize>, present: bool) {
        if range.is_empty() {
            return;
        }
        let first = range.start / 64;
        let last = (range.end - 1) / 64;
        if present {
            self.end = self.end.max(last + 1);
        }
        for i in first..=last {
            let lower = if i == first { range.start % 64 } else { 0 };
            let upper = if i == last {
                63 - (range.end - 1) % 64
            } else {
                0
            };
            let mask = (u64::MAX << lower) & (u64::MAX >> upper);
            if present {
                self.words[i] |= mask;
            } else {
                self.words[i] &= !mask;
            }
        }
    }

    fn remove(&mut self, i: usize) {
        self.words[i / 64] &= !(1 << (i % 64));
    }
}

// High anonymous pages are implicit until touched. Shared files also
// store deferred mapping IDs here, ordered by virtual page index.
struct SparsePage {
    index: usize,
    backing: Backing,
    refresh: bool,
}

struct Pages {
    slots: [Backing; ARENA_PAGES],
    resident: PageBits,
    // Only backed leaves need PTEs on a context switch. The occupancy
    // bitmap also includes deferred file mappings for fork and unmap.
    mapped: PageBits,
    sparse: Vec<SparsePage>,
}

struct Frames<'a> {
    task: usize,
    refs: &'a mut FramePool,
    shm: &'a mut shm::Namespace,
}

// VMAs own their frames until unmap: there is no swap. Keep only the locked
// virtual page addresses, since locking one alias must not lock the others.
struct MemoryLocks(Vec<usize>);

impl MemoryLocks {
    const EMPTY: Self = Self(Vec::new());

    fn indices(&self, range: &Range<usize>) -> Range<usize> {
        self.0.partition_point(|&addr| addr < range.start)
            ..self.0.partition_point(|&addr| addr < range.end)
    }

    fn remove(&mut self, range: Range<usize>) {
        let indices = self.indices(&range);
        self.0.drain(indices);
    }
}

struct Manager {
    active: usize,
    // A slot hint only. Mapping identity and page offset must still match.
    fork_source: [Option<usize>; LIMIT],
    shm: shm::Namespace,
    // Kernel copy-out cannot borrow the active AddressSpace. Publish any new
    // or separated frames just before PLV3 resumes, unless switch remaps them.
    refresh: PageBits,
    needs_refresh: bool,
    layouts: [VmLayout; LIMIT],
    pages: [Pages; LIMIT],
    locks: [MemoryLocks; LIMIT],
    refs: FramePool,
}

static mut VM: Manager = Manager {
    active: 0,
    fork_source: [None; LIMIT],
    shm: shm::Namespace::EMPTY,
    refresh: PageBits::EMPTY,
    needs_refresh: false,
    layouts: [VmLayout::new(BASE); LIMIT],
    pages: [const {
        Pages {
            slots: [Backing::Empty; ARENA_PAGES],
            resident: PageBits::EMPTY,
            mapped: PageBits::EMPTY,
            sparse: Vec::new(),
        }
    }; LIMIT],
    locks: [const { MemoryLocks::EMPTY }; LIMIT],
    refs: FramePool::EMPTY,
};

fn with_vm<R>(f: impl FnOnce(&mut Manager) -> R) -> R {
    // SAFETY: all callers run on the only hart with PLV3 stopped. No closure
    // calls another VM entry point or retains a reference into the manager.
    unsafe { f(&mut *addr_of_mut!(VM)) }
}

pub(super) fn proc_maps(task: usize, rows: &mut crate::vfs::ProcMaps) -> Result<(), isize> {
    use crate::vfs::MapObject;
    with_vm(|vm| {
        for (addr, prot, shared, heap) in vm.layouts[task].mapped_pages() {
            let index = (addr - BASE) / PAGE;
            let backing = vm.pages[task].slots[index];
            let (object, offset) = if let Some(slot) = vm.refs.mapping_slot(backing) {
                let file = vm.refs.mapping(slot);
                (rows.mapped_file(&file.source)?, file.offset_at(index))
            } else if let Backing::Shm(_, slot) = backing {
                let (id, key, offset) = vm.shm.maps_identity(task, slot, addr);
                (MapObject::Sysv { id, key }, offset)
            } else if heap {
                (MapObject::Heap, 0)
            } else {
                (MapObject::Anonymous, 0)
            };
            rows.push(addr, addr + PAGE, prot, shared, offset, object)?;
        }
        for (range, prot) in vm.layouts[task].reserved_ranges() {
            if vm.layouts[task].page_shared(range.start) {
                for va in range.step_by(PAGE) {
                    let index = (va - BASE) / PAGE;
                    let slot = vm
                        .refs
                        .mapping_slot(vm.pages[task].get(index))
                        .expect("file VMA");
                    let file = vm.refs.mapping(slot);
                    let object = rows.mapped_file(&file.source)?;
                    rows.push(va, va + PAGE, prot, true, file.offset_at(index), object)?;
                }
            } else {
                rows.push(range.start, range.end, prot, false, 0, MapObject::Anonymous)?;
            }
        }
        Ok(())
    })
}

/// Use the saved page owners, not transient translations of the active VM.
pub(super) fn resident_bytes(task: usize) -> (usize, usize) {
    with_vm(|vm| {
        let pages = &vm.pages[task];
        let mut anon = 0;
        let file = 0;
        for slot in pages
            .resident
            .indices()
            .map(|i| pages.slots[i])
            .chain(pages.sparse.iter().map(|s| s.backing))
        {
            match slot {
                Backing::Anon(_) | Backing::Shared(_) | Backing::Shm(..) => anon += PAGE,
                Backing::ResidentFile(slot) => {
                    if matches!(vm.refs.resident(slot).page, FileResidence::Private(_)) {
                        anon += PAGE;
                    }
                    // Shared RAM and disk cache pages are accounted once per
                    // physical slot in VFS ram::PagePool (Slot.memcg).
                }
                Backing::Empty | Backing::Zero | Backing::PendingFile(_) => {}
            }
        }
        (anon, file)
    })
}

fn data(id: u16) -> *mut u8 {
    debug_assert!((1..=FRAMES).contains(&usize::from(id)));
    // SAFETY: each nonzero frame ID comes from allocate and remains reserved
    // until the last reference is dropped. Raw pointers never cross a user run.
    unsafe { addr_of_mut!(DATA[usize::from(id) - 1].0).cast() }
}

/// # Safety
/// The caller must own a full, aligned frame with no live readers.
unsafe fn clear_frame(dst: *mut u8) {
    const { assert!(PAGE.is_multiple_of(256)) };
    let words = dst.cast::<u64>();
    debug_assert!(words.is_aligned());
    for base in (0..PAGE / 8).step_by(32) {
        for i in base..base + 32 {
            // SAFETY: the caller pins this page for the entire clear.
            // Keep aligned stores rather than lowering to byte memset.
            unsafe { words.add(i).write_volatile(0) };
        }
    }
}

struct Loan {
    address: usize,
    users: u16,
    next: Option<u16>,
}

// IDs are one-based. Unissued IDs form the initial free range; recycled IDs
// form a singly linked list, so first-write faults never scan occupied frames.
struct FramePool {
    mappings: Vec<Option<MappedFile>>,
    resident_files: Vec<Option<ResidentFile>>,
    // Avoid searching a potentially large populated prefix on every fault.
    first_vacant: usize,
    // IDs above FRAMES index this table. A loan survives until the last
    // private COW alias disappears, even if its original process exits.
    loans: Vec<Loan>,
    free_loan: Option<u16>,
    users: [u16; FRAMES],
    recycled: [u16; FRAMES],
    head: u16,
    issued: u16,
    free: usize,
    shared: usize,
}

struct MappedFile {
    source: MappingSource,
    start: usize,
    offset: usize,
    pages: usize,
}

impl MappedFile {
    fn offset_at(&self, index: usize) -> usize {
        self.offset + (index - self.start) * PAGE
    }
}

#[derive(Clone, Copy)]
enum FileResidence {
    Shared(FilePage),
    Private(u16),
}

impl FileResidence {
    fn address(self) -> *mut u8 {
        match self {
            Self::Shared(page) => page.address() as *mut u8,
            Self::Private(frame) => data(frame),
        }
    }
}

#[derive(Clone, Copy)]
struct ResidentFile {
    mapping: u16,
    page: FileResidence,
    users: usize,
}

fn vacant_slot<T>(slots: &mut Vec<Option<T>>) -> Result<u16, isize> {
    vacant_from(slots, 0)
}

fn vacant_from<T>(slots: &mut Vec<Option<T>>, first: usize) -> Result<u16, isize> {
    if let Some(slot) = slots[first..]
        .iter()
        .position(Option::is_none)
        .map(|n| first + n)
    {
        return Ok(slot as u16);
    }
    let slot = u16::try_from(slots.len()).map_err(|_| ENOMEM)?;
    slots.try_reserve(1).map_err(|_| ENOMEM)?;
    slots.push(None);
    Ok(slot)
}

impl FramePool {
    // Only private and MAP_SHARED anonymous frames retain one reference per
    // process (bounded by LIMIT). A SysV segment holds its frames once.
    const SHARED: u16 = 0x8000;
    const EMPTY: Self = Self {
        mappings: Vec::new(),
        resident_files: Vec::new(),
        first_vacant: 0,
        loans: Vec::new(),
        free_loan: None,
        users: [0; FRAMES],
        recycled: [0; FRAMES],
        head: 0,
        issued: 0,
        free: FRAMES,
        shared: 0,
    };

    fn mapping(&self, slot: u16) -> &MappedFile {
        self.mappings[usize::from(slot)]
            .as_ref()
            .expect("live file mapping")
    }

    fn mapping_slot(&self, backing: Backing) -> Option<u16> {
        match backing {
            Backing::PendingFile(slot) => Some(slot),
            Backing::ResidentFile(slot) => Some(self.resident(slot).mapping),
            _ => None,
        }
    }

    fn retain_mapping(&mut self, slot: u16) {
        self.mappings[usize::from(slot)]
            .as_mut()
            .expect("live file mapping")
            .pages += 1;
    }

    fn release_mapping(&mut self, slot: u16, files: &mut FileState) {
        let entry = &mut self.mappings[usize::from(slot)];
        let mapping = entry.as_mut().expect("live file mapping");
        mapping.pages -= 1;
        if mapping.pages == 0 {
            let mapping = entry.take().expect("last file mapping reference");
            files.release_mapping(&mapping.source);
        }
    }

    fn resident(&self, slot: u16) -> ResidentFile {
        self.resident_files[usize::from(slot)].expect("resident file page")
    }

    fn retain_resident(&mut self, slot: u16) {
        self.resident_files[usize::from(slot)]
            .as_mut()
            .expect("resident file page")
            .users += 1;
    }

    // 释放驻留引用后仍返回映射槽。丢弃一页内容可以让它回到按需装入状态，
    // 下次缺页仍要靠原映射确定文件身份与偏移。
    fn release_resident(&mut self, slot: u16) -> u16 {
        let entry = &mut self.resident_files[usize::from(slot)];
        let page = entry.as_mut().expect("resident file page");
        let mapping = page.mapping;
        page.users -= 1;
        if page.users == 0 {
            self.first_vacant = self.first_vacant.min(usize::from(slot));
            let page = entry.take().expect("last resident reference");
            match page.page {
                FileResidence::Shared(page) => self.mapping(mapping).source.release_page(page),
                FileResidence::Private(frame) => self.release(frame),
            }
        }
        mapping
    }

    fn fault_file(
        &mut self,
        mapping: u16,
        index: usize,
        write: bool,
        cached_only: bool,
    ) -> Option<Backing> {
        let slot = vacant_from(&mut self.resident_files, self.first_vacant).ok()?;
        let position = self.mapping(mapping).offset_at(index);
        let file = &self.mapping(mapping).source;
        let page = if cached_only {
            FileResidence::Shared(file.pin_cached_block(position)?)
        } else if file.shared || (file.is_ram() && !write) {
            FileResidence::Shared(
                self.mapping(mapping)
                    .source
                    .pin_page(position, crate::la_disk::Disk::read_mapped)
                    .ok()?,
            )
        } else {
            let frame = self.allocate()?;
            // SAFETY: the fresh frame has no PTE or alias until page-in succeeds.
            let dst = unsafe { &mut *data(frame).cast::<[u8; PAGE]>() };
            if self
                .mapping(mapping)
                .source
                .read_page(position, dst, crate::la_disk::Disk::read_mapped)
                .is_err()
            {
                self.release(frame);
                return None;
            }
            FileResidence::Private(frame)
        };
        self.first_vacant = usize::from(slot) + 1;
        self.resident_files[usize::from(slot)] = Some(ResidentFile {
            mapping,
            page,
            users: 1,
        });
        Some(Backing::ResidentFile(slot))
    }

    fn copy_resident(&mut self, source: ResidentFile) -> Option<Backing> {
        let slot = vacant_from(&mut self.resident_files, self.first_vacant).ok()?;
        let frame = self.allocate()?;
        // SAFETY: source remains pinned and the newly allocated frame is private.
        unsafe {
            match source.page {
                FileResidence::Private(id) => super::copy_private_page(data(id), data(frame)),
                FileResidence::Shared(_) => source
                    .page
                    .address()
                    .copy_to_nonoverlapping(data(frame), PAGE),
            }
        };
        self.first_vacant = usize::from(slot) + 1;
        self.resident_files[usize::from(slot)] = Some(ResidentFile {
            page: FileResidence::Private(frame),
            users: 1,
            ..source
        });
        Some(Backing::ResidentFile(slot))
    }

    fn allocate(&mut self) -> Option<u16> {
        if self.free == 0 {
            return None;
        }
        let id = if self.head != 0 {
            let id = self.head;
            self.head = self.recycled[usize::from(id) - 1];
            id
        } else {
            self.issued += 1;
            self.issued
        };
        self.free -= 1;
        self.users[usize::from(id) - 1] = 1;
        Some(id)
    }

    fn borrow_anon(&mut self) -> Option<u16> {
        if self.free_loan.is_none() {
            if self.loans.len() == MAX_LOANS {
                return None;
            }
            self.loans.try_reserve(1).ok()?;
        }
        let address = super::image_pool::borrow_file_page()?;
        let loan = Loan {
            address,
            users: 1,
            next: None,
        };
        let slot = if let Some(slot) = self.free_loan {
            let old = core::mem::replace(&mut self.loans[usize::from(slot)], loan);
            self.free_loan = old.next;
            usize::from(slot)
        } else {
            self.loans.push(loan);
            self.loans.len() - 1
        };
        Some((FRAMES + slot + 1) as u16)
    }

    fn anon_data(&self, id: u16) -> *mut u8 {
        let i = usize::from(id) - 1;
        if i < FRAMES {
            return data(id);
        }
        let loan = &self.loans[i - FRAMES];
        debug_assert_ne!(loan.users, 0);
        core::ptr::with_exposed_provenance_mut(loan.address)
    }

    fn allocate_shared(&mut self) -> Option<u16> {
        let id = self.allocate()?;
        self.users[usize::from(id) - 1] |= Self::SHARED;
        self.shared += 1;
        Some(id)
    }

    fn users(&self, id: u16) -> u16 {
        let i = usize::from(id) - 1;
        if i < FRAMES {
            self.users[i] & !Self::SHARED
        } else {
            self.loans[i - FRAMES].users
        }
    }

    fn retain(&mut self, id: u16) {
        debug_assert!(self.users(id) > 0 && self.users(id) < LIMIT as u16);
        let i = usize::from(id) - 1;
        if i < FRAMES {
            self.users[i] += 1;
        } else {
            self.loans[i - FRAMES].users += 1;
        }
    }

    fn release(&mut self, id: u16) {
        let i = usize::from(id) - 1;
        debug_assert_ne!(self.users(id), 0);
        if i >= FRAMES {
            let slot = i - FRAMES;
            let loan = &mut self.loans[slot];
            loan.users -= 1;
            if loan.users == 0 {
                // SAFETY: PLV3 is stopped and the final mapping is retiring.
                unsafe { super::image_pool::return_file_page(loan.address) };
                loan.next = self.free_loan.replace(slot as u16);
            }
            return;
        }
        self.users[i] -= 1;
        if self.users(id) == 0 {
            if self.users[i] & Self::SHARED != 0 {
                self.shared -= 1;
            }
            self.users[i] = 0;
            self.recycled[i] = self.head;
            self.head = id;
            self.free += 1;
        }
    }
}

/// Only dedicated low frames. High loans are charged once by the image pool.
pub(crate) fn memory() -> crate::vfs::memory::MemoryPages {
    with_vm(|vm| crate::vfs::memory::MemoryPages {
        total: FRAMES,
        free: vm.refs.free,
        shared: vm.refs.shared,
        cached: vm.refs.shared,
    })
}

fn install(space: &mut AddressSpace<'_>, va: usize, backing: Backing, prot: u8, refs: &FramePool) {
    let prot = physical_prot(backing, prot, refs);
    if let Some(address) = backing.address(refs).filter(|_| prot != 0) {
        // SAFETY: all pools hand out aligned low or validated high RAM pages.
        // PLV3 is stopped, and TLB entries are invalidated before resuming it.
        unsafe { space.map_user_access(va, address, prot & 1 != 0, prot & 2 != 0, prot & 4 != 0) }
            .expect("bounded LA suite page tables");
    }
}

impl Pages {
    fn sparse_index(&self, index: usize) -> Result<usize, usize> {
        self.sparse.binary_search_by_key(&index, |page| page.index)
    }

    fn get(&self, index: usize) -> Backing {
        if index < ARENA_PAGES {
            return self.slots[index];
        }
        self.sparse_index(index)
            .map_or(Backing::Empty, |i| self.sparse[i].backing)
    }

    fn mapped_indices(&self) -> impl Iterator<Item = usize> + '_ {
        self.mapped
            .indices()
            .chain(self.sparse.iter().map(|page| page.index))
    }

    fn set(&mut self, index: usize, backing: Backing) {
        if index >= ARENA_PAGES {
            // materialize and fork preflight capacity before acquiring frames.
            match self.sparse_index(index) {
                Ok(i) => self.sparse[i].backing = backing,
                Err(i) => self.sparse.insert(
                    i,
                    SparsePage {
                        index,
                        backing,
                        refresh: false,
                    },
                ),
            }
            return;
        }
        self.slots[index] = backing;
        if matches!(backing, Backing::Empty | Backing::PendingFile(_)) {
            self.mapped.remove(index);
        } else {
            self.mapped.insert(index);
        }
        if matches!(backing, Backing::Empty) {
            self.resident.remove(index);
        } else {
            self.resident.insert(index);
        }
    }

    // 虚拟区间按页连续并不意味着每页都分配过后备存储。清理硬件叶项时
    // 可以合并相邻范围，软件侧仍要按各页原来的后备类型归还引用。
    fn reset_range(
        &mut self,
        range: Range<usize>,
        frames: &mut Frames<'_>,
        space: &mut AddressSpace<'_>,
        files: &mut FileState,
    ) {
        if range.start >= BASE + VM_BYTES {
            // Also remove transient zero-page translations with no owner.
            space.unmap_user_range(range.clone());
            let first = self
                .sparse
                .partition_point(|p| BASE + p.index * PAGE < range.start);
            let end = self
                .sparse
                .partition_point(|p| BASE + p.index * PAGE < range.end);
            for mut page in self.sparse.drain(first..end) {
                page.backing.release(frames.refs, files);
            }
            return;
        }
        let mut index = (range.start - BASE) / PAGE;
        let end = (range.end - BASE) / PAGE;
        while index < end {
            if matches!(self.slots[index], Backing::Empty) {
                index += 1;
                continue;
            }
            // 只撤销连续、由当前映射实际拥有的槽。空洞上的其他映射必须保留。
            let first = index;
            index += 1;
            while index < end && !matches!(self.slots[index], Backing::Empty) {
                index += 1;
            }
            space.unmap_user_range(BASE + first * PAGE..BASE + index * PAGE);
            for slot in &mut self.slots[first..index] {
                if let Backing::Shm(_, attach) = *slot {
                    frames.shm.unmap_page(frames.task, attach, frames.refs);
                }
                slot.release(frames.refs, files);
            }
            self.resident.set_range(first..index, false);
            self.mapped.set_range(first..index, false);
        }
    }

    fn replace(
        &mut self,
        range: Range<usize>,
        prot: Option<u8>,
        shared: bool,
        frames: &mut Frames<'_>,
        space: &mut AddressSpace<'_>,
        files: &mut FileState,
    ) -> Result<(), isize> {
        // Shared anonymous pages need an identity that survives fork even
        // before access. Empty private pages are implicit in the VM layout.
        let first = (range.start - BASE) / PAGE;
        let last = (range.end - BASE) / PAGE;
        let backed = prot.filter(|_| shared);
        if backed.is_some() {
            let reclaimed = self.slots[first..last]
                .iter()
                .filter(|&&slot| match slot {
                    Backing::Anon(id) | Backing::Shared(id) => frames.refs.users(id) == 1,
                    Backing::ResidentFile(slot) => {
                        let file = frames.refs.resident(slot);
                        file.users == 1 && matches!(file.page, FileResidence::Private(_))
                    }
                    _ => false,
                })
                .count();
            if frames.refs.free + reclaimed < last - first {
                return Err(ENOMEM);
            }
        }
        self.reset_range(range.clone(), frames, space, files);
        if let Some(prot) = backed {
            for (index, va) in (first..last).zip(range.step_by(PAGE)) {
                let id = frames
                    .refs
                    .allocate_shared()
                    .expect("shared range preflight");
                // SAFETY: this freshly allocated page is exclusive and not yet mapped.
                unsafe { clear_frame(data(id)) };
                self.set(index, Backing::Shared(id));
                install(space, va, self.slots[index], prot, frames.refs);
            }
        }
        Ok(())
    }

    fn protect(
        &self,
        range: Range<usize>,
        prot: u8,
        frames: &Frames<'_>,
        space: &mut AddressSpace<'_>,
    ) -> Result<(), isize> {
        let denied = |backing| {
            frames.refs.mapping_slot(backing).is_some_and(|mapping| {
                let source = &frames.refs.mapping(mapping).source;
                (prot & 2 != 0 && !source.may_write) || (prot & 4 != 0 && !source.may_exec)
            })
        };
        if range.start >= BASE + VM_BYTES {
            if self
                .sparse
                .iter()
                .any(|p| range.contains(&(BASE + p.index * PAGE)) && denied(p.backing))
            {
                return Err(-13);
            }
            space.unmap_user_range(range.clone());
            for page in &self.sparse {
                let va = BASE + page.index * PAGE;
                if range.contains(&va) {
                    install(space, va, page.backing, prot, frames.refs);
                }
            }
            return Ok(());
        }
        let slots = &self.slots[(range.start - BASE) / PAGE..(range.end - BASE) / PAGE];
        if slots.iter().any(|slot| match slot {
            Backing::Shm(_, attach) => !frames.shm.allows(frames.task, *attach, prot),
            _ => denied(*slot),
        }) {
            return Err(-13); // EACCES, without changing any page.
        }
        for (va, &slot) in range.step_by(PAGE).zip(slots) {
            if !matches!(slot, Backing::Empty) {
                let _ = space.unmap_user(va);
                install(space, va, slot, prot, frames.refs);
            }
        }
        Ok(())
    }
}

// 映射允许写入不等于硬件叶项立即可写。零页和多方持有的私有页先撤销
// 写位，首次写入经缺页路径取得独立后备，才能保留其他进程看到的字节。
fn physical_prot(slot: Backing, prot: u8, refs: &FramePool) -> u8 {
    match slot {
        Backing::Zero => prot & !2,
        Backing::Anon(id) if refs.users(id) > 1 => prot & !2,
        Backing::ResidentFile(slot) => {
            let file = refs.resident(slot);
            let shared = refs.mapping(file.mapping).source.shared;
            if !shared && (file.users > 1 || matches!(file.page, FileResidence::Shared(_))) {
                prot & !2
            } else {
                prot
            }
        }
        _ => prot,
    }
}

impl Manager {
    fn discard(&mut self, task: usize, files: &mut FileState) {
        self.shm.discard(task, &mut self.refs);
        let pages = &mut self.pages[task];
        for i in pages.resident.indices() {
            pages.slots[i].release(&mut self.refs, files);
        }
        pages.resident.clear();
        pages.mapped.clear();
        for mut page in core::mem::take(&mut pages.sparse) {
            page.backing.release(&mut self.refs, files);
        }
        self.fork_source[task] = None;
        self.layouts[task].clear_slot();
        self.locks[task] = MemoryLocks::EMPTY;
    }

    fn advise(
        &mut self,
        args: [usize; 6],
        space: &mut AddressSpace<'_>,
        files: &mut FileState,
    ) -> Result<(), isize> {
        use crate::linux_vm::madvise::Advice;
        let task = self.active;
        let action = self.layouts[task].madvise(
            args,
            crate::la::mm::USER_END,
            |range| !self.locks[task].indices(range).is_empty(),
            |addr| super::stack_contains(addr) || space.contains_user_page(addr),
        )?;
        match action {
            Advice::Done => {}
            Advice::Prefetch(range) => {
                // Only a deferred file has data to fetch. Never write-prefault
                // a COW page, or expose a leaf on a PROT_NONE reservation.
                if self.layouts[task].page_prot(range.start).is_some() {
                    let mut prefetch = |vm: &mut Self, i: usize| {
                        let va = BASE + i * PAGE;
                        if matches!(vm.pages[task].get(i), Backing::PendingFile(_))
                            && vm.layouts[task].page_prot(va).is_some_and(|p| p & 1 != 0)
                            && vm.materialize(i, false, false).is_some()
                        {
                            vm.install_page(i, space);
                        }
                    };
                    // Walk only the shared-file spans in the sparse window.
                    // A private anonymous reservation may span many GiB.
                    if range.start < BASE + VM_BYTES {
                        for va in range.step_by(PAGE) {
                            prefetch(self, (va - BASE) / PAGE);
                        }
                    } else {
                        let from = (range.start - BASE) / PAGE;
                        let to = (range.end - BASE) / PAGE;
                        // materialize changes an existing file slot in place.
                        let mut pos = self.pages[task].sparse.partition_point(|p| p.index < from);
                        while let Some(page) = self.pages[task].sparse.get(pos) {
                            let i = page.index;
                            if i >= to {
                                break;
                            }
                            prefetch(self, i);
                            pos += 1;
                        }
                    }
                }
            }
            Advice::Discard(range) => {
                if self.layouts[task].page_prot(range.start).is_none() {
                    return super::discard_stack(range, space);
                }
                let pages = &mut self.pages[task];
                if range.start >= BASE + VM_BYTES {
                    // Revoke transient zero leaves too. Preserve the file
                    // descriptor and offset for faults after MADV_DONTNEED.
                    space.unmap_user_range(range.clone());
                    pages.sparse.retain_mut(|p| {
                        if !range.contains(&(BASE + p.index * PAGE)) {
                            return true;
                        }
                        p.refresh = false;
                        match p.backing {
                            Backing::ResidentFile(slot) => {
                                p.backing = Backing::PendingFile(self.refs.release_resident(slot));
                                true
                            }
                            Backing::PendingFile(_) => true,
                            _ => {
                                p.backing.release(&mut self.refs, files);
                                false
                            }
                        }
                    });
                    return Ok(());
                }
                for va in range.step_by(PAGE) {
                    let index = (va - BASE) / PAGE;
                    let next = match pages.slots[index] {
                        Backing::ResidentFile(slot) => {
                            let _ = space.unmap_user(va);
                            Backing::PendingFile(self.refs.release_resident(slot))
                        }
                        Backing::Anon(id) => {
                            let _ = space.unmap_user(va);
                            self.refs.release(id);
                            Backing::Empty
                        }
                        // The shared anonymous / SysV frame is itself the
                        // backing store. Keep all its data and aliases.
                        Backing::Shared(_)
                        | Backing::Shm(..)
                        | Backing::Empty
                        | Backing::Zero
                        | Backing::PendingFile(_) => continue,
                    };
                    self.refresh.remove(index);
                    pages.set(index, next);
                }
            }
            Advice::Remove(range) => {
                let mut i = (range.start - BASE) / PAGE;
                let end = (range.end - BASE) / PAGE;
                let slots = &self.pages[task];
                while i < end {
                    let slot = self.refs.mapping_slot(slots.get(i)).ok_or(-22isize)?;
                    let file = self.refs.mapping(slot);
                    let mut j = i + 1;
                    while j < end && self.refs.mapping_slot(slots.get(j)) == Some(slot) {
                        j += 1;
                    }
                    files.remove_mapped::<super::UserMemory>(
                        &file.source,
                        file.offset_at(i),
                        (j - i) * PAGE,
                    )?;
                    i = j;
                }
            }
        }
        Ok(())
    }

    fn lock_memory(
        &mut self,
        space: &mut AddressSpace<'_>,
        address: usize,
        length: usize,
        lock: bool,
    ) -> Result<(), isize> {
        use crate::la::mm::USER_END;

        let start = address & !(PAGE - 1);
        let end = address
            .checked_add(length)
            .and_then(|end| end.checked_next_multiple_of(PAGE))
            .ok_or(-22isize)?;
        if start == end {
            return Ok(());
        }
        if end > USER_END {
            return Err(ENOMEM);
        }
        let range = start..end;
        let task = self.active;
        for va in range.clone().step_by(PAGE) {
            if let Some(prot) = self.layouts[task].page_prot(va) {
                if lock && (prot == 0 || self.past_eof((va - BASE) / PAGE)) {
                    return Err(ENOMEM);
                }
            } else if let Some(access) = super::stack_access(va) {
                if lock && access == 0 {
                    return Err(ENOMEM);
                }
            } else if !space.contains_user_page(va) {
                return Err(ENOMEM);
            }
        }
        let indices = self.locks[task].indices(&range);
        if lock {
            self.locks[task]
                .0
                .try_reserve(range.len() / PAGE - indices.len())
                .map_err(|_| ENOMEM)?;
            for va in range.clone().step_by(PAGE) {
                if let Some(prot) = self.layouts[task].page_prot(va) {
                    let index = (va - BASE) / PAGE;
                    if self.materialize(index, prot & 2 != 0, false).is_none() {
                        return Err(-11); // The valid range could not be populated.
                    }
                    let _ = space.unmap_user(va);
                    self.install_page(index, space);
                } else {
                    // The image owns stack frames separately from this VM arena.
                    super::install_stack_leaf(va, 7, space);
                }
            }
        }
        let locks = &mut self.locks[task].0;
        locks.drain(indices);
        if lock {
            locks.extend(range.step_by(PAGE));
            locks.sort_unstable();
        }
        Ok(())
    }

    fn mark_refresh(&mut self, index: usize) {
        if index < ARENA_PAGES {
            self.refresh.insert(index);
        } else {
            let pages = &mut self.pages[self.active];
            let i = pages.sparse_index(index).expect("resident private page");
            pages.sparse[i].refresh = true;
        }
        self.needs_refresh = true;
    }

    fn install_page(&self, index: usize, space: &mut AddressSpace<'_>) {
        let va = BASE + index * PAGE;
        let slot = self.pages[self.active].get(index);
        // Pending files have no frame. A later fault installs the leaf
        // with its current permissions after materializing the page.
        if matches!(slot, Backing::PendingFile(_) | Backing::Empty) {
            return;
        }
        if let Some(prot) = self.layouts[self.active].page_prot(va) {
            install(space, va, slot, prot, &self.refs);
        }
    }

    fn past_eof(&self, index: usize) -> bool {
        let backing = self.pages[self.active].get(index);
        self.refs.mapping_slot(backing).is_some_and(|slot| {
            let file = self.refs.mapping(slot);
            file.offset_at(index) as u64 >= file.source.size()
        })
    }

    /// Resolve permitted access to an already reserved page. Unwritten
    /// private pages read as zero. Only a writer allocates a private frame.
    /// Only kernel copies without an AddressSpace defer leaf installation.
    /// Hardware faults, mlock and prefaulting install it before returning.
    fn materialize(&mut self, index: usize, write: bool, defer_leaf: bool) -> Option<Backing> {
        let pages = &mut self.pages[self.active];
        let backing = pages.get(index);
        if index >= ARENA_PAGES && matches!(backing, Backing::Empty) {
            pages.sparse.try_reserve(1).ok()?;
        }
        let source = match backing {
            Backing::PendingFile(mapping) => {
                let result = self.refs.fault_file(mapping, index, write, false)?;
                // A child may be the first to execute an inherited library
                // page. Populate the same pending, read-only disk page in
                // the inactive parent too. Both slots already own mapping
                // references. A later write uses normal resident-file COW.
                if !write
                    && let Some(parent) = self.fork_source[self.active]
                    && parent != self.active
                    && matches!(self.pages[parent].get(index), Backing::PendingFile(m) if m == mapping)
                    && !self.refs.mapping(mapping).source.is_ram()
                    && !self.refs.mapping(mapping).source.shared
                    && self.layouts[parent].page_prot(BASE + index * PAGE) == Some(5)
                    && self.layouts[self.active].page_prot(BASE + index * PAGE) == Some(5)
                    && let Backing::ResidentFile(slot) = result
                {
                    self.refs.retain_resident(slot);
                    self.pages[parent].set(index, result);
                }
                self.pages[self.active].set(index, result);
                if defer_leaf {
                    self.mark_refresh(index);
                }
                return Some(result);
            }
            Backing::ResidentFile(slot) if write => {
                let resident = self.refs.resident(slot);
                if self.refs.mapping(resident.mapping).source.shared
                    || (resident.users == 1 && matches!(resident.page, FileResidence::Private(_)))
                {
                    return Some(backing);
                }
                let result = self.refs.copy_resident(resident)?;
                self.refs.release_resident(slot);
                self.pages[self.active].set(index, result);
                if defer_leaf {
                    self.mark_refresh(index);
                }
                return Some(result);
            }
            Backing::Empty if !write => {
                self.pages[self.active].set(index, Backing::Zero);
                return Some(Backing::Zero);
            }
            Backing::Empty | Backing::Zero if write => None,
            Backing::Anon(id) if write && self.refs.users(id) > 1 => Some(id),
            other => return Some(other),
        };
        // Leave the fixed pool available for dense/shared mappings and
        // preflighted fork TID writes. Small guests may have only low RAM.
        let id = if index >= ARENA_PAGES {
            self.refs.borrow_anon().or_else(|| self.refs.allocate())?
        } else {
            self.refs.allocate()?
        };
        let dst = self.refs.anon_data(id);
        // SAFETY: the new frame is exclusive; any source remains pinned by
        // another private mapping for the whole copy.
        unsafe {
            if let Some(source) = source {
                super::copy_private_page(self.refs.anon_data(source), dst);
                self.refs.release(source);
            } else {
                clear_frame(dst);
            }
        }
        self.pages[self.active].set(index, Backing::Anon(id));
        if defer_leaf {
            self.mark_refresh(index);
        }
        Some(Backing::Anon(id))
    }
}

/// Fixed ELF segments above the historical VM window retain their addresses.
pub(super) fn start_image(mapping: &crate::la_user_elf::ImageMapping) {
    let end = mapping
        .segments()
        .iter()
        .map(|s| s.start)
        .filter(|va| (BASE..BASE + VM_BYTES).contains(va))
        .min()
        .unwrap_or(BASE + VM_BYTES);
    with_vm(|vm| vm.layouts[vm.active].set_page_limit((end - BASE) / PAGE));
}

pub(super) fn refresh(space: &mut AddressSpace<'_>) {
    with_vm(|vm| {
        if vm.needs_refresh {
            for i in vm.refresh.indices() {
                let _ = space.unmap_user(BASE + i * PAGE);
                vm.install_page(i, space);
            }
            for page in &mut vm.pages[vm.active].sparse {
                if core::mem::take(&mut page.refresh) {
                    let va = BASE + page.index * PAGE;
                    let _ = space.unmap_user(va);
                    if let Some(prot) = vm.layouts[vm.active].page_prot(va) {
                        install(space, va, page.backing, prot, &vm.refs);
                    }
                }
            }
            vm.refresh.clear();
            vm.needs_refresh = false;
        }
    });
}

// 这里的 false 只表示驻留窗口无法就地处理。保留故障指令和故障地址，
// 由完整缺页入口区分延迟装入、写时复制与真正的权限错误。
/// Try one private first access with the active user root still installed.
/// Do not enter file or COW code, allocate sparse directories (which may
/// evict other translations), or change executable mappings. A miss leaves
/// the fault for the normal signal / VM path. The caller invalidates the
/// affected pair before re-entry, keeping the full flush on the next switch.
pub(super) fn first_access(space: &mut AddressSpace<'_>, address: usize, write: bool) -> bool {
    if !(BASE..BASE + VM_BYTES).contains(&address) || address >= crate::linux_vm::RESERVATION_START
    {
        return false;
    }
    with_vm(|vm| {
        let layout = &vm.layouts[vm.active];
        let index = (address - BASE) / PAGE;
        let Some(prot @ (1 | 3)) = layout.page_prot(address) else {
            return false;
        };
        if (write && prot & 2 == 0) || layout.page_shared(address) {
            return false;
        }
        match vm.pages[vm.active].get(index) {
            Backing::Empty => {}
            Backing::Zero if write => {}
            _ => return false,
        }
        let Some(backing) = vm.materialize(index, write, false) else {
            return false;
        };
        let va = BASE + index * PAGE;
        let _ = space.unmap_user(va);
        install(space, va, backing, prot, &vm.refs);
        true
    })
}

// 先把异常代码转换成读、写或执行请求。只有相应访问已经可以重试时
// 才报告成功，由外层恢复同一条指令，不执行系统调用的 PC 推进步骤。
/// Retry a permitted missing-page or write-protection fault. Illegal reads,
/// writes and instruction fetches continue to the existing signal path.
pub(super) fn resolve_fault(address: usize, ecode: usize, space: &mut AddressSpace<'_>) -> bool {
    let access = match ecode {
        1 => 1,
        2 | 4 => 2,
        3 => 4,
        _ => return false,
    };
    with_vm(|vm| {
        let Some(prot) = vm.layouts[vm.active].page_prot(address) else {
            return false;
        };
        // 先按异常类型检查读、写或执行权限，再考虑补页。高地址匿名区即使能读零页，
        // 也不能借这条路径绕过禁止执行的映射属性。
        if prot & access == 0 {
            return false;
        }
        let i = (address - BASE) / PAGE;
        if i >= ARENA_PAGES && access != 2 && matches!(vm.pages[vm.active].get(i), Backing::Empty) {
            // High files have explicit pending or resident owners. An
            // untouched anonymous reservation can use a clean zero leaf that
            // has no frame to retain across fork or address-space switches.
            let _ = space.unmap_user(BASE + i * PAGE);
            install(space, BASE + i * PAGE, Backing::Zero, prot, &vm.refs);
            return true;
        }
        let Some(backing) = vm.materialize(i, access == 2, false) else {
            return false;
        };
        let _ = space.unmap_user(BASE + i * PAGE);
        vm.install_page(i, space);
        // Keep speculative reads within one read-only, contiguous RAM
        // mapping. Each pin uses normal fork, invalidation and COW rules.
        if access == 1
            && prot == 1
            && i < ARENA_PAGES
            && let Backing::ResidentFile(slot) = backing
        {
            let mapping = vm.refs.resident(slot).mapping;
            for index in i + 1..(i + 32).min(ARENA_PAGES) {
                let va = BASE + index * PAGE;
                if !matches!(vm.pages[vm.active].get(index), Backing::PendingFile(m) if m == mapping)
                    || vm.layouts[vm.active].page_prot(va) != Some(1)
                {
                    break;
                }
                let Some(page) = vm.refs.fault_file(mapping, index, false, true) else {
                    break;
                };
                vm.pages[vm.active].set(index, page);
                install(space, va, page, 1, &vm.refs);
            }
        }
        true
    })
}

pub(super) fn finish(space: &mut AddressSpace<'_>, files: &mut FileState) {
    with_vm(|vm| {
        // Drop every pin before the runner resets this case's VFS workspace.
        space.clear();
        for task in 0..LIMIT {
            vm.discard(task, files);
        }
        vm.active = 0;
        vm.refresh.clear();
        vm.needs_refresh = false;
        vm.shm.finish(&mut vm.refs);
        debug_assert!(vm.refs.loans.iter().all(|loan| loan.users == 0));
        vm.refs.loans = Vec::new();
        vm.refs.free_loan = None;
        debug_assert!(vm.refs.mappings.iter().all(Option::is_none));
        debug_assert!(vm.refs.resident_files.iter().all(Option::is_none));
    });
}

pub(super) fn syscall(
    id: usize,
    args: [usize; 6],
    space: &mut AddressSpace<'_>,
    files: &mut SuiteFiles<'_, '_>,
) -> isize {
    if id == 226
        && let Some(result) = super::mprotect_image(args[0], args[1], args[2], space)
    {
        return result;
    }
    with_vm(|vm| {
        if id == 233 {
            return vm
                .advise(args, space, files.descriptors)
                .map_or_else(|e| e, |()| 0);
        }
        if matches!(id, 228 | 229) {
            return vm
                .lock_memory(space, args[0], args[1], id == 228)
                .map_or_else(|e| e, |()| 0);
        }
        let task = vm.active;
        let pages = &mut vm.pages[task];
        let layout = &mut vm.layouts[task];
        let locks = &mut vm.locks[task];
        let mut frames = Frames {
            task,
            refs: &mut vm.refs,
            shm: &mut vm.shm,
        };
        let result = match id {
            214 => layout.brk(args[0], |r, p| {
                pages.replace(r.clone(), p, false, &mut frames, space, files.descriptors)?;
                locks.remove(r);
                Ok(())
            }) as isize,
            215 => layout.munmap(args[0], args[1], |r| {
                locks.remove(r.clone());
                pages.reset_range(r, &mut frames, space, files.descriptors);
                if pages.sparse.is_empty() {
                    pages.sparse = Vec::new();
                }
            }),
            222 => layout.mmap(args, |r, prot, file| {
                let Some(file) = file else {
                    pages.replace(
                        r.clone(),
                        Some(prot),
                        args[3] & 3 == MAP_SHARED,
                        &mut frames,
                        space,
                        files.descriptors,
                    )?;
                    locks.remove(r);
                    return Ok(());
                };
                let slot = vacant_slot(&mut frames.refs.mappings)?;
                let start = (r.start - BASE) / PAGE;
                let count = r.len() / PAGE;
                if start >= ARENA_PAGES {
                    // Preflight metadata before acquiring the inode or replacing
                    // any leaf. No file page is pinned until a permitted fault.
                    pages.sparse.try_reserve(count).map_err(|_| ENOMEM)?;
                }
                let source =
                    files
                        .descriptors
                        .map_source_prot(files.disk, file.fd, file.shared, prot)?;
                locks.remove(r.clone());
                pages.reset_range(r, &mut frames, space, files.descriptors);
                frames.refs.mappings[usize::from(slot)] = Some(MappedFile {
                    source,
                    start,
                    offset: file.offset,
                    pages: count,
                });
                if start >= ARENA_PAGES {
                    let at = pages.sparse.partition_point(|page| page.index < start);
                    pages.sparse.splice(
                        at..at,
                        (start..start + count).map(|index| SparsePage {
                            index,
                            backing: Backing::PendingFile(slot),
                            refresh: false,
                        }),
                    );
                } else {
                    // reset_range 已清空旧的物理映射。文件槽只登记所有权，
                    // 访问权限与实际页引用仍在首次缺页时逐页检查。
                    pages.slots[start..start + count].fill(Backing::PendingFile(slot));
                    pages.resident.set_range(start..start + count, true);
                }
                Ok(())
            }),
            227 => sync_mapped_range(
                args,
                |addr| {
                    layout.page_prot(addr).is_some()
                        || super::stack_contains(addr)
                        || space.contains_user_page(addr)
                },
                |range| !locks.indices(&range).is_empty(),
            ),
            226 => layout.mprotect(args[0], args[1], args[2], |range, prot| {
                pages.protect(range, prot, &frames, space)
            }),
            _ => unreachable!(),
        };
        if id == 222 && result >= 0 && populate_private(args[3], args[2] as u8) {
            // Commit the layout before prefaulting. A resource shortage
            // leaves the remaining pages available for ordinary demand faults.
            let first = (result as usize - BASE) / PAGE;
            let write = args[2] & 2 != 0;
            for index in first..first + args[1].div_ceil(PAGE) {
                if index >= ARENA_PAGES && !write {
                    install(
                        space,
                        BASE + index * PAGE,
                        Backing::Zero,
                        args[2] as u8,
                        &vm.refs,
                    );
                    continue;
                }
                if vm.materialize(index, write, false).is_none() {
                    break;
                }
                vm.install_page(index, space);
            }
        }
        result
    })
}

/// The two optional TID writes can each straddle a page boundary.
pub(super) struct ForkTidPages {
    private: [usize; 4],
    // Allocate these slots while the fork can still fail without side effects.
    sparse: Vec<SparsePage>,
}

pub(super) fn fork_tid_pages(
    parent_tid: Option<usize>,
    child_tid: Option<usize>,
) -> Result<ForkTidPages, isize> {
    with_vm(|vm| {
        let mut pages = [ARENA_PAGES; 4];
        let mut count = 0;
        for address in [parent_tid, child_tid].into_iter().flatten() {
            let first = address / PAGE;
            let last = (address + core::mem::size_of::<i32>() - 1) / PAGE;
            for i in (first..=last).filter_map(|p| p.checked_sub(BASE / PAGE)) {
                let private = match vm.pages[vm.active].get(i) {
                    Backing::Anon(_) => true,
                    Backing::ResidentFile(slot) => {
                        matches!(vm.refs.resident(slot).page, FileResidence::Private(_))
                    }
                    _ => false,
                };
                if private && !pages[..count].contains(&i) {
                    pages[count] = i;
                    count += 1;
                }
            }
        }
        if count > vm.refs.free {
            Err(ENOMEM)
        } else {
            let slots = &mut vm.refs.resident_files;
            let needed = pages[..count]
                .iter()
                .filter(|&&index| {
                    matches!(vm.pages[vm.active].get(index), Backing::ResidentFile(_))
                })
                .count();
            let unused = if needed == 0 {
                0
            } else {
                slots
                    .iter()
                    .filter(|entry| entry.is_none())
                    .take(needed)
                    .count()
            };
            let additional = needed - unused;
            if slots.len() + additional > usize::from(u16::MAX) + 1 {
                return Err(ENOMEM);
            }
            slots.try_reserve(additional).map_err(|_| ENOMEM)?;
            let mut sparse = Vec::new();
            sparse
                .try_reserve_exact(vm.pages[vm.active].sparse.len())
                .map_err(|_| ENOMEM)?;
            Ok(ForkTidPages {
                private: pages,
                sparse,
            })
        }
    })
}

// 子进程需要独立的映射元数据。即使暂时共享物理页，后续解除映射或
// 修改保护位也只应影响发起操作的那一方。父侧旧写权限同样需要重新核对。
pub(super) fn fork(child: usize, pid: usize, tids: ForkTidPages) {
    with_vm(|vm| {
        let parent = vm.active;
        vm.fork_source[child] = Some(parent);
        let [src, dst] = vm
            .layouts
            .get_disjoint_mut([parent, child])
            .expect("fork requires distinct VM slots");
        let inherit_files = src.can_inherit_dense_files();
        src.fork_into(dst);
        vm.pages[child].sparse = tids.sparse;
        vm.shm.fork(parent, child, pid as u32);
        let copy_page = |vm: &mut Manager, index: usize| {
            let slot = vm.pages[parent].get(index);
            let addr = BASE + index * PAGE;
            let omitted = vm.layouts[child].page_prot(addr).is_none();
            if omitted || vm.layouts[child].wipe_on_fork(addr) {
                if let Backing::Shm(_, attach) = slot {
                    vm.shm.unmap_page(child, attach, &mut vm.refs);
                }
                // Dense occupancy words were copied from the parent. An
                // omitted slot is a hole, a wiped slot faults in as zero.
                if index < ARENA_PAGES {
                    vm.pages[child].set(index, Backing::Empty);
                }
                if !omitted && tids.private.contains(&index) {
                    let frame = vm.refs.allocate().expect("fork TID pages preflight");
                    // SAFETY: freshly allocated exclusively for the child.
                    unsafe { clear_frame(data(frame)) };
                    vm.pages[child].set(index, Backing::Anon(frame));
                }
                return;
            }
            match slot {
                Backing::Shared(id) => vm.refs.retain(id),
                Backing::Anon(id) if tids.private.contains(&index) => {
                    // Split both sides before publishing the child. Its first
                    // dispatch can then deliver CHILD_SETTID even if another
                    // process has consumed every remaining frame in the meantime.
                    let frame = vm.refs.allocate().expect("fork TID pages preflight");
                    // SAFETY: the new frame is exclusive and id remains pinned by the parent.
                    unsafe { super::copy_private_page(vm.refs.anon_data(id), data(frame)) };
                    vm.pages[child].set(index, Backing::Anon(frame));
                    return;
                }
                Backing::Anon(id) => {
                    vm.refs.retain(id);
                    if vm.refs.users(id) == 2 {
                        // Revoke the parent's writable leaf before it can run.
                        vm.mark_refresh(index);
                    }
                }
                Backing::PendingFile(slot) => vm.refs.retain_mapping(slot),
                Backing::ResidentFile(slot) => {
                    let file = vm.refs.resident(slot);
                    vm.refs.retain_mapping(file.mapping);
                    if matches!(file.page, FileResidence::Private(_)) {
                        if tids.private.contains(&index) {
                            let backing = vm
                                .refs
                                .copy_resident(file)
                                .expect("fork TID pages preflight");
                            vm.pages[child].set(index, backing);
                            return;
                        }
                        // An already read-only leaf needs no permission revocation.
                        // A later mprotect recomputes the COW restriction.
                        if file.users == 1
                            && vm.layouts[parent]
                                .page_prot(BASE + index * PAGE)
                                .is_some_and(|p| p & 2 != 0)
                        {
                            vm.mark_refresh(index);
                        }
                    }
                    vm.refs.retain_resident(slot);
                }
                _ => {}
            }
            // Dense pages retain the same occupancy even where COW
            // replaces a frame. Sparse pages still need their own insertion.
            if index < ARENA_PAGES {
                vm.pages[child].slots[index] = slot;
            } else {
                vm.pages[child].set(index, slot);
            }
        };
        // Dense COW slots reuse the parent's occupancy. Publish each live
        // word before copying its slots, including the private TID pages.
        let end = vm.pages[parent].resident.end;
        vm.pages[child].resident.end = end;
        let mapped = vm.pages[parent].mapped.end;
        vm.pages[child].mapped.end = mapped;
        for word in 0..mapped {
            vm.pages[child].mapped.words[word] = vm.pages[parent].mapped.words[word];
        }
        for word in 0..end {
            let mut bits = vm.pages[parent].resident.words[word];
            vm.pages[child].resident.words[word] = bits;
            while bits != 0 {
                let index = word * 64 + bits.trailing_zeros() as usize;
                bits &= bits - 1;
                if inherit_files && let Backing::PendingFile(slot) = vm.pages[parent].slots[index] {
                    vm.refs.retain_mapping(slot);
                    vm.pages[child].slots[index] = Backing::PendingFile(slot);
                    continue;
                }
                copy_page(vm, index);
            }
        }
        for n in 0..vm.pages[parent].sparse.len() {
            copy_page(vm, vm.pages[parent].sparse[n].index);
        }
    });
}

/// Roll back a fork that failed before its first dispatch. The child has no
/// active page table, so only its backing references need to be discarded.
pub(super) fn discard_fork(child: usize, files: &mut FileState) {
    with_vm(|vm| vm.discard(child, files));
}

// 备用根表只能保存与软件映射一致的当前视图。有待处理的刷新时若直接
// 停放根表，恢复后可能绕开刚设置的写时复制限制。
/// Saving stale translations would bypass a delayed fork write protect.
pub(super) fn can_park(active: usize) -> bool {
    with_vm(|vm| vm.active == active && !vm.needs_refresh)
}

pub(super) fn restore(task: usize) {
    with_vm(|vm| {
        vm.active = task;
        vm.refresh.clear();
        vm.needs_refresh = false;
    });
}

pub(super) fn select(task: usize, space: &mut AddressSpace<'_>) {
    // The process switch has just cleared and rebuilt the image page tables.
    with_vm(|vm| {
        vm.active = task;
        vm.refresh.clear();
        vm.needs_refresh = false;
        for i in vm.pages[task].mapped_indices() {
            vm.install_page(i, space);
        }
    });
}

// 按文件身份和文件内偏移匹配，不能只看触发截断的进程虚拟地址。
// 命中后把驻留页退回待装入状态，保留映射描述供下次缺页重新检查文件长度。
pub(super) fn invalidate_file(change: crate::vfs::FileInvalidation, space: &mut AddressSpace<'_>) {
    with_vm(|vm| {
        for (task, pages) in vm.pages.iter_mut().enumerate() {
            let mut invalidate = |index: usize, backing: &mut Backing| {
                let Backing::ResidentFile(slot) = *backing else {
                    return;
                };
                let resident = vm.refs.resident(slot);
                let file = vm.refs.mapping(resident.mapping);
                let pin = match resident.page {
                    FileResidence::Shared(page) => Some(page),
                    FileResidence::Private(_) => None,
                };
                if change.matches(&file.source, file.offset_at(index), pin) {
                    if task == vm.active {
                        let _ = space.unmap_user(BASE + index * PAGE);
                    }
                    // 非活动空间在这里更新软件记录。调用方丢弃受影响的备用根表，
                    // 再次选中该空间时根据新记录安装叶项。
                    vm.refs.release_resident(slot);
                    *backing = Backing::PendingFile(resident.mapping);
                }
            };
            for index in pages.resident.indices() {
                invalidate(index, &mut pages.slots[index]);
                if matches!(pages.slots[index], Backing::PendingFile(_)) {
                    pages.mapped.remove(index);
                }
            }
            for page in &mut pages.sparse {
                invalidate(page.index, &mut page.backing);
            }
        }
    });
}

pub(super) fn exit(space: &mut AddressSpace<'_>, files: &mut FileState) {
    with_vm(|vm| {
        // No surviving task shares this address space. Retire the root
        // once instead of walking every file reservation (including those
        // without a leaf). Exec and switch rebuild the next image before
        // PLV3 entry. Discard still drops every frame and file reference.
        space.clear();
        vm.discard(vm.active, files);
    });
}

/// An otherwise permitted access to a file page wholly beyond EOF raises SIGBUS.
pub(super) fn past_eof_fault(address: usize, ecode: usize) -> bool {
    let access = match ecode {
        1 => 1, // invalid page on load
        2 => 2, // invalid page on store
        3 => 4, // invalid page on fetch
        _ => return false,
    };
    with_vm(|vm| {
        let task = vm.active;
        vm.layouts[task]
            .page_prot(address)
            .is_some_and(|prot| prot & access != 0)
            && matches!(
                vm.pages[task].get((address - BASE) / PAGE),
                Backing::PendingFile(_)
            )
    })
}

/// Report a logical mapping even when its leaf is deferred or inaccessible.
pub(super) fn contains_mapping(address: usize) -> bool {
    with_vm(|vm| vm.layouts[vm.active].page_prot(address).is_some())
}

pub(super) fn shared_page(address: usize) -> bool {
    with_vm(|vm| vm.layouts[vm.active].page_shared(address))
}

// 两个进程可将同一文件区间映射到不同的虚拟地址。跨进程等待要落在
// 相同的文件身份和字节偏移上，不能把本进程的虚拟页号当成共享键。
pub(super) fn file_futex_identity(address: usize) -> Option<(FileIdentity, usize)> {
    with_vm(|vm| {
        let index = (address.checked_sub(BASE)?) / PAGE;
        let backing = vm.pages[vm.active].get(index);
        let slot = vm.refs.mapping_slot(backing)?;
        let mapping = vm.refs.mapping(slot);
        Some((
            mapping.source.identity(),
            mapping.offset_at(index) + address % PAGE,
        ))
    })
}

/// Inspect backing tags only. Sparse addresses and file pages, including
/// private mappings that may still need COW, take the staged path.
pub(super) fn independent_ram_buffer(ptr: usize, len: usize) -> bool {
    let Some(end) = ptr.checked_add(len) else {
        return false;
    };
    let res_start = crate::linux_vm::RESERVATION_START;
    let res_end = res_start + crate::linux_vm::RESERVATION_BYTES;
    // ELF image and stack regions never hold file-backed RAM pages.
    if end <= BASE || (ptr >= BASE + VM_BYTES && (end <= res_start || ptr >= res_end)) {
        return true;
    }
    if ptr < BASE || end > BASE + VM_BYTES {
        return false;
    }
    let first = (ptr - BASE) / PAGE;
    let limit = (end - BASE).div_ceil(PAGE);
    with_vm(|vm| {
        vm.pages[vm.active]
            .slots
            .get(first..limit)
            .is_some_and(|pages| {
                pages
                    .iter()
                    .all(|p| !matches!(p, Backing::PendingFile(_) | Backing::ResidentFile(_)))
            })
    })
}

// The short PLV3 return path may copy anonymous pages that won't require
// allocation, COW, a file lookup or a TLB update in chunk(). Never fault here.
pub(super) fn resident_anon(va: usize, write: bool) -> Option<*mut u8> {
    with_vm(|vm| {
        let task = vm.active;
        let required = if write { 2 } else { 1 };
        if vm.layouts[task].page_prot(va)? & required == 0 {
            return None;
        }
        let backing = vm.pages[task].get((va - BASE) / PAGE);
        match backing {
            Backing::Anon(id) if !write || vm.refs.users(id) == 1 => {}
            Backing::Zero if !write => {}
            _ => return None,
        }
        let address = backing.address(&vm.refs)?;
        // SAFETY: the frame remains owned by this VM throughout the copy.
        Some(unsafe { address.as_ptr().add(va % PAGE) })
    })
}

/// Translate a single-page user buffer that is already resident and requires no
/// COW split, lazy allocation, or VFS file page-in. Returns `None` if the page
/// needs materialization or `AddressSpace` refresh, leaving state untouched.
pub(super) fn resident_slice(va: usize, len: usize, write: bool) -> Option<*mut u8> {
    let offset = va % PAGE;
    if len == 0 || len > PAGE - offset {
        return None;
    }
    let end = va.checked_add(len)?;
    if va < BASE || end > BASE + VM_BYTES {
        return None;
    }
    with_vm(|vm| {
        let task = vm.active;
        let prot = vm.layouts[task].page_prot(va)?;
        let required = if write { 2 } else { 1 };
        if prot & required == 0 {
            return None;
        }
        let index = (va - BASE) / PAGE;
        let base = match vm.pages[task].slots[index] {
            Backing::Anon(id) if !write || vm.refs.users(id) == 1 => vm.refs.anon_data(id),
            Backing::Shared(id) | Backing::Shm(id, _) => data(id),
            Backing::Zero | Backing::Empty if !write => ZERO.0.as_ptr().cast_mut(),
            _ => return None,
        };
        // SAFETY: `offset + len <= PAGE`, and `base` points to a pinned live frame.
        Some(unsafe { base.add(offset) })
    })
}

/// Translate the current process's user pointer for a synchronous kernel copy.
/// Adjacent VAs may refer to noncontiguous frames after fork or partial unmap.
pub(super) fn chunk(va: usize, write: bool) -> Option<(*mut u8, usize)> {
    with_vm(|vm| {
        let task = vm.active;
        let prot = vm.layouts[task].page_prot(va)?;
        let required = if write { 2 } else { 1 };
        if prot & required == 0 {
            return None;
        }
        let offset = va % PAGE;
        let index = (va - BASE) / PAGE;
        // Reading an untouched reservation needs neither a frame nor a leaf.
        let backing = if !write && matches!(vm.pages[task].get(index), Backing::Empty) {
            Backing::Zero
        } else {
            vm.materialize(index, write, true)?
        }
        .address(&vm.refs)?;
        // SAFETY: page_prot succeeded and the offset is strictly within this page.
        Some((unsafe { backing.as_ptr().add(offset) }, PAGE - offset))
    })
}
