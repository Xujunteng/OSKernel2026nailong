// SPDX-License-Identifier: GPL-3.0-only
//! Physical backing for the disk suite's heap, anonymous VMAs and mapped files.
use super::linux_vm::{
    FileMapping, MAP_ANONYMOUS, MAP_FIXED, MAP_FIXED_NOREPLACE, MAP_SHARED, PAGE, VmLayout,
    populate_private, protect_range, sync_mapped_range,
};
use super::sysv_shm::{Attachment, SegmentPage};
use super::{FrameTracker, PTEFlags, PageTable, PhysPageNum, VirtAddr, frame_alloc};
use crate::disk::{FileIdentity, FilePage, MappedNode, read_mapped_ext4};
use crate::sync::UPSafeCell;
use alloc::boxed::Box;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::ops::Range;

const ENOMEM: isize = -12;
use super::SIGNAL_RETURN_ADDR;

pub(super) struct GuestVm {
    layout: VmLayout,
    stack: Range<usize>,
    pages: UserPages,
    // Each shmat counts once even when only part of its mapping survives munmap.
    attachments: Vec<Option<ShmMapping>>,
}

struct ShmMapping {
    address: usize,
    _handle: Attachment,
}

enum Backing {
    Anonymous(Arc<FrameTracker>),
    Sysv {
        page: SegmentPage,
        slot: usize,
        writable: bool,
    },
    File(FileSlot),
}

// Read-only private disk mappings share their deferred page descriptors
// across fork. Keep the array stable while any leaf can reference it and
// release an individual frame as soon as its last mapping disappears.
struct TextPage {
    page: MappedPage,
    users: core::sync::atomic::AtomicUsize,
}

enum FileSlot {
    Single(Box<[MappedPage; 1]>),
    // 一组连续的 RAM 文件页只共享分配，不跨进程共享可变描述符。
    // 每个下标只有一个拥有者，PTE 引用的元素在最后一个槽释放前不会移动。
    Batch(Arc<Vec<MappedPage>>, usize),
    Text(Arc<Vec<TextPage>>, usize),
}

impl core::ops::Deref for FileSlot {
    type Target = MappedPage;

    fn deref(&self) -> &MappedPage {
        match self {
            Self::Single(page) => &page[0],
            Self::Batch(pages, index) => &pages[*index],
            Self::Text(pages, index) => &pages[*index].page,
        }
    }
}

impl FileSlot {
    // 先为整组取得稳定存储。内存碎片或共享头分配失败均可回到单页路径。
    fn batch(source: &Arc<MappedNode>, offset: usize, n: usize) -> Option<Arc<Vec<MappedPage>>> {
        let mut pages = Vec::new();
        pages.try_reserve_exact(n).ok()?;
        for i in 0..n {
            pages.push(MappedPage::new(Arc::clone(source), offset + i * PAGE));
        }
        Arc::try_new(pages).ok()
    }

    fn inherit(&self, writable: bool) -> Result<Self, isize> {
        match self {
            Self::Text(pages, index) => {
                debug_assert!(!writable);
                pages[*index]
                    .users
                    .fetch_add(1, core::sync::atomic::Ordering::Relaxed);
                Ok(Self::Text(Arc::clone(pages), *index))
            }
            Self::Single(_) | Self::Batch(..) => Ok(Self::Single(self.fork(writable)?)),
        }
    }
}

// 批量分配只共享描述符存储。释放一个映射页时要立即放下这个索引持有的
// 驻留引用，不能等同批最后一个相邻页解除映射后再释放。
impl Drop for FileSlot {
    fn drop(&mut self) {
        if let Self::Batch(pages, index) = self {
            // 部分解除映射也必须立刻归还该页的缓存引用或私有帧。
            pages[*index].release_resident();
        } else if let Self::Text(pages, index) = self {
            let entry = &pages[*index];
            if entry
                .users
                .fetch_sub(1, core::sync::atomic::Ordering::Relaxed)
                == 1
            {
                entry.page.release_resident();
            }
        }
    }
}

enum FileResidence {
    Shared(FilePage),
    Private(Arc<FrameTracker>),
}

impl FileResidence {
    fn ppn(&self) -> PhysPageNum {
        match self {
            Self::Shared(page) => super::PhysAddr::from(page.address()).into(),
            Self::Private(frame) => frame.ppn,
        }
    }
}

pub(super) struct MappedPage {
    file: Arc<MappedNode>,
    offset: usize,
    resident: UPSafeCell<Option<FileResidence>>,
}

impl MappedPage {
    fn new(file: Arc<MappedNode>, offset: usize) -> Self {
        Self {
            file,
            offset,
            // SAFETY: page-in runs synchronously on the sole user hart.
            resident: unsafe { UPSafeCell::new(None) },
        }
    }

    fn reserve(file: Arc<MappedNode>, offset: usize) -> Result<Box<[Self; 1]>, isize> {
        // A deferred PTE holds this stable descriptor's address.
        let mut storage = Vec::new();
        storage.try_reserve_exact(1).map_err(|_| ENOMEM)?;
        storage.push(Self::new(file, offset));
        Ok(storage
            .into_boxed_slice()
            .try_into()
            .unwrap_or_else(|_| unreachable!()))
    }

    fn fork(&self, writable: bool) -> Result<Box<[Self; 1]>, isize> {
        let copy = Self::reserve(Arc::clone(&self.file), self.offset)?;
        let current = self.resident.exclusive_access();
        let backing = match current.as_ref() {
            Some(FileResidence::Shared(page)) => {
                self.file.0.retain_page(*page);
                Some(FileResidence::Shared(*page))
            }
            // Read-only file leaves can retain the exact resident snapshot.
            // mprotect reinstalls deferred PTEs on both sides before a write.
            Some(FileResidence::Private(parent)) if !writable => {
                Some(FileResidence::Private(Arc::clone(parent)))
            }
            Some(FileResidence::Private(parent)) => {
                let frame = super::frame_allocator::clone_frame(parent.ppn).ok_or(ENOMEM)?;
                Some(FileResidence::Private(Arc::new(frame)))
            }
            None => None,
        };
        *copy[0].resident.exclusive_access() = backing;
        Ok(copy)
    }

    fn ppn(&self) -> Option<PhysPageNum> {
        self.resident
            .exclusive_access()
            .as_ref()
            .map(FileResidence::ppn)
    }

    fn past_eof(&self) -> bool {
        self.offset as u64 >= self.file.0.size()
    }

    pub(super) fn pin_neighbor(&self, first: &Self, pages: usize) -> Option<PhysPageNum> {
        if !Arc::ptr_eq(&first.file, &self.file)
            || first.offset.checked_add(pages * PAGE) != Some(self.offset)
        {
            return None;
        }
        let mut resident = self.resident.exclusive_access();
        if resident.is_some() {
            return None;
        }
        let page = FileResidence::Shared(self.file.0.pin_cached_block(self.offset)?);
        let ppn = page.ppn();
        *resident = Some(page);
        Some(ppn)
    }

    /// The second result indicates a private RAM mapping still reading the
    /// cache page. Preserve that coherence until the first write.
    pub(super) fn load(&self, write: bool) -> Option<(PhysPageNum, bool)> {
        let mut slot = self.resident.exclusive_access();
        let file = &self.file.0;
        let private_ram = file.is_ram() && !file.shared;
        if let Some(FileResidence::Private(frame)) = slot.as_mut()
            && Arc::strong_count(frame) > 1
        {
            if !write {
                return Some((frame.ppn, true));
            }
            let new = super::frame_allocator::clone_frame(frame.ppn)?;
            *frame = Arc::new(new);
        }
        let copy = write && private_ram && matches!(slot.as_ref(), Some(FileResidence::Shared(_)));
        if !copy && let Some(resident) = slot.as_ref() {
            let clean = private_ram && matches!(resident, FileResidence::Shared(_));
            return Some((resident.ppn(), clean));
        }
        let resident = if file.shared || (private_ram && !write) {
            FileResidence::Shared(file.pin_page(self.offset, read_mapped_ext4).ok()?)
        } else {
            let frame = frame_alloc()?;
            let bytes = frame.ppn.get_bytes_array();
            if let Some(FileResidence::Shared(source)) = slot.as_ref() {
                bytes.copy_from_slice(FileResidence::Shared(*source).ppn().get_bytes_array());
                file.release_page(*source);
            } else {
                file.read_page(self.offset, bytes.try_into().ok()?, read_mapped_ext4)
                    .ok()?;
            }
            FileResidence::Private(Arc::new(frame))
        };
        let clean = private_ram && !write;
        let ppn = resident.ppn();
        *slot = Some(resident);
        Some((ppn, clean))
    }

    fn release_resident(&self) {
        if let Some(FileResidence::Shared(page)) = self.resident.exclusive_access().take() {
            self.file.0.release_page(page);
        }
    }
}

impl Drop for MappedPage {
    fn drop(&mut self) {
        self.release_resident();
    }
}

impl Backing {
    fn ppn(&self) -> Option<PhysPageNum> {
        match self {
            Self::Anonymous(frame) => Some(frame.ppn),
            Self::Sysv { page, .. } => Some(page.ppn),
            Self::File(page) => page.ppn(),
        }
    }

    fn retain_shared(&self) -> Self {
        match self {
            Self::Anonymous(frame) => Self::Anonymous(Arc::clone(frame)),
            Self::Sysv {
                page,
                slot,
                writable,
            } => Self::Sysv {
                page: page.clone(),
                slot: *slot,
                writable: *writable,
            },
            Self::File(_) => unreachable!("file futexes use the file and offset"),
        }
    }
}

impl PartialEq for Backing {
    fn eq(&self, other: &Self) -> bool {
        self.ppn() == other.ppn()
    }
}

#[derive(PartialEq)]
enum FutexMapping {
    AddressSpace { token: usize, private: bool },
    SharedPage(Backing),
    File(FileIdentity),
}

impl Clone for FutexMapping {
    fn clone(&self) -> Self {
        match self {
            Self::AddressSpace { token, private } => Self::AddressSpace {
                token: *token,
                private: *private,
            },
            Self::SharedPage(backing) => Self::SharedPage(backing.retain_shared()),
            Self::File(identity) => Self::File(*identity),
        }
    }
}

/// File waiters use stable inode identity and the byte offset in the file.
/// Anonymous waiters retain the physical page so it cannot be recycled.
#[derive(Clone, PartialEq)]
pub struct FutexKey {
    mapping: FutexMapping,
    position: usize,
}

impl FutexKey {
    pub(super) fn for_word(
        vm: Option<&GuestVm>,
        token: usize,
        address: usize,
        private: bool,
    ) -> Result<Self, isize> {
        if !private && let Some(vm) = vm.filter(|vm| vm.layout.page_shared(address)) {
            let offset = address % PAGE;
            let page = vm
                .pages
                .entries
                .iter()
                .find(|page| page.addr == address - offset)
                .ok_or(-14isize)?;
            if let Backing::File(file) = &page.backing {
                return Ok(Self {
                    mapping: FutexMapping::File(file.file.0.identity()),
                    position: file.offset + offset,
                });
            }
            return Ok(Self {
                mapping: FutexMapping::SharedPage(page.backing.retain_shared()),
                position: offset,
            });
        }
        Ok(Self {
            mapping: FutexMapping::AddressSpace { token, private },
            position: address,
        })
    }
}

struct UserPage {
    addr: usize,
    backing: Backing,
    prot: u8,
}

impl UserPage {
    // 保护位为零的映射仍保留软件记录，但不安装可访问的硬件叶项。
    // 以后恢复访问时，仍能从后备信息区分文件、共享页与私有内存。
    fn map(&self, table: &mut PageTable) {
        if self.prot == 0 {
            return;
        }
        let vpn = VirtAddr::from(self.addr).floor();
        let flags = leaf_flags(self.prot);
        if let Backing::File(page) = &self.backing {
            if matches!(page, FileSlot::Text(..))
                && let Some(ppn) = page.ppn()
            {
                table.map(vpn, ppn, flags);
            } else {
                table.defer_file(vpn, page, flags);
            }
        } else {
            table.map(vpn, self.backing.ppn().expect("anonymous backing"), flags);
        }
    }

    fn unmap(&self, table: &mut PageTable) {
        if self.prot != 0 {
            table.unmap(VirtAddr::from(self.addr).floor());
        }
    }
}

// PROT_NONE files retain their inode/page pin without installing a leaf.
#[derive(Default)]
struct UserPages {
    entries: Vec<UserPage>,
    // Sorted virtual page addresses. Locking a mapping does not lock its aliases.
    locked: Vec<usize>,
}

pub(super) fn leaf_flags(prot: u8) -> PTEFlags {
    let mut flags = PTEFlags::U;
    if prot & 3 != 0 {
        // Sv39 reserves W without R.
        flags |= PTEFlags::R;
    }
    if prot & 2 != 0 {
        flags |= PTEFlags::W;
    }
    if prot & 4 != 0 {
        flags |= PTEFlags::X;
    }
    flags
}

impl UserPages {
    // 两次查找都返回第一个不小于边界的位置。右侧使用半开区间，
    // 这样紧邻区间的第一页不会随本次解锁或解除映射一起移除。
    fn locked_indices(&self, range: &Range<usize>) -> Range<usize> {
        self.locked.partition_point(|addr| *addr < range.start)
            ..self.locked.partition_point(|addr| *addr < range.end)
    }

    fn remove(&mut self, table: &mut PageTable, range: Range<usize>) {
        table.release_private_range(
            VirtAddr::from(range.start).floor(),
            VirtAddr::from(range.end).floor(),
        );
        let locked = self.locked_indices(&range);
        self.locked.drain(locked);
        self.entries.retain(|page| {
            if range.contains(&page.addr) {
                page.unmap(table);
                false
            } else {
                true
            }
        });
    }

    fn protect(
        &mut self,
        table: &mut PageTable,
        range: Range<usize>,
        prot: u8,
    ) -> Result<(), isize> {
        if prot & 6 != 0
            && self
                .entries
                .iter()
                .filter(|page| range.contains(&page.addr))
                .any(|page| match &page.backing {
                    Backing::File(f) => {
                        let source = &f.file.0;
                        (prot & 2 != 0 && !source.may_write) || (prot & 4 != 0 && !source.may_exec)
                    }
                    Backing::Sysv { writable, .. } => prot & 2 != 0 && !writable,
                    _ => false,
                })
        {
            return Err(-13); // EACCES
        }

        // A writable mapping needs its own descriptor even if its first
        // write is deferred. Stage every split before touching any PTE.
        let mut splits = Vec::new();
        if prot & 2 != 0 {
            for page in self.entries.iter().filter(|p| range.contains(&p.addr)) {
                if let Backing::File(file @ FileSlot::Text(..)) = &page.backing {
                    splits.try_reserve(1).map_err(|_| ENOMEM)?;
                    splits.push(FileSlot::Single(file.fork(false)?));
                }
            }
        }
        let mut splits = splits.into_iter();
        if prot != 0 {
            table.prepare_user_range(&range).ok_or(ENOMEM)?;
        }
        for addr in range.clone().step_by(PAGE) {
            table.protect_private(VirtAddr::from(addr).floor(), prot);
        }
        for page in self
            .entries
            .iter_mut()
            .filter(|p| range.contains(&p.addr) && p.prot != prot)
        {
            page.unmap(table);
            if prot & 2 != 0 && matches!(&page.backing, Backing::File(FileSlot::Text(..))) {
                page.backing = Backing::File(splits.next().expect("preflighted file split"));
            }
            page.prot = prot;
            page.map(table);
        }
        Ok(())
    }

    fn replace(
        &mut self,
        table: &mut PageTable,
        range: Range<usize>,
        prot: u8,
        file: Option<FileMapping>,
        flags: usize,
    ) -> Result<(), isize> {
        let shared = flags & 3 == MAP_SHARED;
        let replacing = flags & MAP_FIXED != 0;
        // Private anonymous reservations initially map the immutable zero page.
        // Reserve page tables first so a failed MAP_FIXED retains the old data.
        if file.is_none() && !shared {
            table.prepare_user_range(&range).ok_or(ENOMEM)?;
            if replacing {
                self.remove(table, range.clone());
            }
            // Readable private mappings already have present zero leaves.
            // Eagerly break COW for writable pages until the first shortage.
            table.map_private_zeros(
                VirtAddr::from(range.start).floor(),
                VirtAddr::from(range.end).floor(),
                prot,
                prot & 2 != 0 && populate_private(flags, prot),
            );
            return Ok(());
        }

        // MAP_FIXED may replace populated pages. Obtain all frames and page
        // tables first so ENOMEM leaves the previous contents and rights intact.
        let count = range.len() / PAGE;
        let mut fresh = Vec::new();
        fresh.try_reserve_exact(count).map_err(|_| ENOMEM)?;
        self.entries.try_reserve(count).map_err(|_| ENOMEM)?;
        if let Some(file) = file {
            let source =
                Arc::try_new(MappedNode::open(file.fd, file.shared, prot)?).map_err(|_| ENOMEM)?;
            if prot == 5 && !file.shared && !source.0.is_ram() {
                let mut text = Vec::new();
                text.try_reserve_exact(count).map_err(|_| ENOMEM)?;
                for index in 0..count {
                    text.push(TextPage {
                        page: MappedPage::new(Arc::clone(&source), file.offset + index * PAGE),
                        users: core::sync::atomic::AtomicUsize::new(1),
                    });
                }
                let text = Arc::try_new(text).map_err(|_| ENOMEM)?;
                for index in 0..count {
                    fresh.push(Backing::File(FileSlot::Text(Arc::clone(&text), index)));
                }
            } else {
                // 零散解除映射最多保留组内的空描述符。只对 RAM 文件数据映射分批，
                // 不预读文件或预分配物理页，失败时仍由原路径逐页申请。
                const CHUNK: usize = 32;
                let mut grouped = matches!(prot, 1 | 3) && source.0.is_ram();
                let mut index = 0;
                while index < count {
                    let offset = file.offset + index * PAGE;
                    let n = (count - index).min(CHUNK);
                    if grouped
                        && n > 1
                        && let Some(batch) = FileSlot::batch(&source, offset, n)
                    {
                        for i in 0..n {
                            fresh.push(Backing::File(FileSlot::Batch(Arc::clone(&batch), i)));
                        }
                        index += n;
                    } else {
                        grouped = false;
                        fresh.push(Backing::File(FileSlot::Single(MappedPage::reserve(
                            Arc::clone(&source),
                            offset,
                        )?)));
                        index += 1;
                    }
                }
            }
        } else {
            for _ in 0..count {
                let frame = super::frame_allocator::alloc_shared_anon();
                fresh.push(Backing::Anonymous(Arc::new(frame.ok_or(ENOMEM)?)));
            }
        }
        if prot != 0 {
            table.prepare_user_range(&range).ok_or(ENOMEM)?;
        }
        if replacing {
            self.remove(table, range.clone());
        }
        for (addr, backing) in range.step_by(PAGE).zip(fresh) {
            let page = UserPage {
                addr,
                backing,
                prot,
            };
            // 只有刚构造的完整批次可在首槽一次安装；保护变更及重映射仍逐页处理。
            match &page.backing {
                Backing::File(FileSlot::Batch(pages, 0)) => {
                    table.defer_files(VirtAddr::from(addr).floor(), pages, leaf_flags(prot));
                }
                Backing::File(FileSlot::Batch(..)) => {}
                _ => page.map(table),
            }
            self.entries.push(page);
        }
        Ok(())
    }
}

impl GuestVm {
    pub(super) fn proc_maps(
        &self,
        table: &PageTable,
        rows: &mut crate::disk::ProcMaps,
    ) -> Result<(), isize> {
        use crate::disk::MapObject;
        for addr in self.stack.clone().step_by(PAGE) {
            let prot = super::memory_set::image_prot(table, addr);
            rows.push(addr, addr + PAGE, prot, false, 0, MapObject::Stack)?;
        }

        let mut backing = Vec::new();
        backing
            .try_reserve_exact(self.pages.entries.len())
            .map_err(|_| ENOMEM)?;
        backing.extend(self.pages.entries.iter());
        backing.sort_unstable_by_key(|page| page.addr);
        let mut backing = backing.into_iter().peekable();
        for (addr, prot, shared, heap) in self.layout.mapped_pages() {
            let (object, offset) = if backing.peek().is_some_and(|page| page.addr == addr) {
                match &backing.next().unwrap().backing {
                    Backing::File(page) => (rows.mapped_file(&page.file.0)?, page.offset),
                    Backing::Sysv { page, slot, .. } => {
                        let (id, key) = page.maps_identity();
                        let mapping = self.attachments[*slot].as_ref().expect("attached segment");
                        (MapObject::Sysv { id, key }, addr - mapping.address)
                    }
                    Backing::Anonymous(_) => (MapObject::Anonymous, 0),
                }
            } else {
                (
                    if heap {
                        MapObject::Heap
                    } else {
                        MapObject::Anonymous
                    },
                    0,
                )
            };
            rows.push(addr, addr + PAGE, prot, shared, offset, object)?;
        }
        for (range, prot) in self.layout.reserved_ranges() {
            if self.layout.page_shared(range.start) {
                // Adjacent reservations may refer to different inodes or offsets.
                while let Some(page) = backing.next_if(|page| page.addr < range.end) {
                    let Backing::File(file) = &page.backing else {
                        unreachable!()
                    };
                    let object = rows.mapped_file(&file.file.0)?;
                    rows.push(page.addr, page.addr + PAGE, prot, true, file.offset, object)?;
                }
            } else {
                rows.push(range.start, range.end, prot, false, 0, MapObject::Anonymous)?;
            }
        }
        Ok(())
    }

    /// Distinguish a protection violation from an access beyond a mapped file's EOF.
    pub(super) fn page_fault_signal(&self, addr: usize, access: u8) -> Option<(usize, i32)> {
        let prot = self.layout.page_prot(addr)?;
        let page = addr & !(PAGE - 1);
        if prot & access != 0
            && self.pages.entries.iter().any(|p| {
                p.addr == page
                    && match &p.backing {
                        Backing::File(page) => page.ppn().is_none(),
                        _ => false,
                    }
            })
        {
            Some((7, 2)) // SIGBUS, BUS_ADRERR
        } else {
            Some((11, 2)) // SIGSEGV, SEGV_ACCERR
        }
    }

    pub(super) fn with_stack(
        stack: Range<usize>,
        table: &mut PageTable,
    ) -> Result<Self, &'static str> {
        // All ELF segments lie below the already rounded stack top. Keep one
        // more guard page before starting the dynamic arena.
        let base = stack
            .end
            .checked_add(PAGE)
            .ok_or("Linux stack exceeds Sv39 user space")?
            .max(0x40_0000);
        let layout = VmLayout::new_rv(base, SIGNAL_RETURN_ADDR)
            .ok_or("Linux VM arena exceeds Sv39 user space")?;
        table
            .prepare_user_range(&stack)
            .ok_or("no page table for user stack")?;
        for address in stack.clone().step_by(PAGE) {
            table.map_private_zero(VirtAddr::from(address).floor(), 3);
        }
        Ok(Self {
            stack,
            layout,
            pages: UserPages::default(),
            attachments: Vec::new(),
        })
    }

    fn private_addresses(&self) -> impl Iterator<Item = usize> + '_ {
        self.stack
            .clone()
            .step_by(PAGE)
            .chain(self.layout.private_anon_addresses())
    }

    pub(super) fn resident_bytes(&self, table: &PageTable) -> (usize, usize) {
        let mut anon = self
            .private_addresses()
            .filter(|addr| table.private_resident(VirtAddr::from(*addr).floor()))
            .count();
        let file = 0;
        for entry in &self.pages.entries {
            match &entry.backing {
                Backing::File(page) => match page.resident.exclusive_access().as_ref() {
                    Some(FileResidence::Private(_)) => anon += 1,
                    // Shared RAM and disk cache pages are accounted once per
                    // physical slot in VFS ram::PagePool (Slot.memcg).
                    Some(FileResidence::Shared(_)) | None => {}
                },
                Backing::Anonymous(_) | Backing::Sysv { .. } => anon += 1,
            }
        }
        (anon * PAGE, file * PAGE)
    }

    pub(super) fn private_pages(&self) -> usize {
        self.pages.entries.iter().filter(|entry| {
            entry.prot & 2 != 0 && matches!(&entry.backing, Backing::File(page)
                if matches!(page.resident.exclusive_access().as_ref(), Some(FileResidence::Private(_))))
        }).count()
    }

    pub(super) fn fork(
        &self,
        parent_table: &PageTable,
        child: &mut PageTable,
        child_pid: usize,
    ) -> Result<Self, isize> {
        let layout = self.layout.try_fork()?;
        let mut attachments = Vec::new();
        attachments
            .try_reserve_exact(self.attachments.len())
            .map_err(|_| ENOMEM)?;
        let mut pages = Vec::new();
        pages
            .try_reserve_exact(self.pages.entries.len())
            .map_err(|_| ENOMEM)?;
        // Adjacent entries in the same Sv39 leaf table need only one
        // allocation check. Preserve preflight before changing parent PTEs.
        let mut previous = None;
        let present = self
            .pages
            .entries
            .iter()
            .filter(|p| p.prot != 0)
            .map(|p| p.addr);
        child.prepare_user_range(&self.stack).ok_or(ENOMEM)?;
        let private = layout.private_anon_addresses();
        for addr in private.chain(present) {
            let table = addr / (PAGE * (PAGE / size_of::<usize>()));
            if previous != Some(table) {
                child
                    .prepare_leaf(VirtAddr::from(addr).floor())
                    .ok_or(ENOMEM)?;
                previous = Some(table);
            }
        }
        // 子进程的区间表已经应用继承策略，先按它过滤父进程的驻留页。
        // 文件页还要继承映射引用，单独复制页表项无法维持文件页的生命周期。
        for parent in &self.pages.entries {
            let Some(prot) = layout.page_prot(parent.addr) else {
                continue; // MADV_DONTFORK
            };
            let backing = match &parent.backing {
                Backing::File(page) => Backing::File(page.inherit(parent.prot & 2 != 0)?),
                backing => backing.retain_shared(),
            };
            let page = UserPage {
                addr: parent.addr,
                backing,
                prot,
            };
            page.map(child);
            pages.push(page);
        }
        // The fixed stack lies below the layout's anonymous arena and
        // cannot carry arena-specific WIPEONFORK or DONTFORK policies.
        parent_table.fork_private_range(
            VirtAddr::from(self.stack.start).floor(),
            VirtAddr::from(self.stack.end).ceil(),
            child,
        );
        for addr in layout.private_anon_addresses() {
            let vpn = VirtAddr::from(addr).floor();
            if layout.wipe_on_fork(addr) {
                child.map_private_zero(
                    vpn,
                    layout.page_prot(addr).expect("inherited anonymous page"),
                );
            } else {
                parent_table.fork_private(vpn, child);
            }
        }
        attachments.extend(self.attachments.iter().enumerate().map(|(slot, mapping)| {
            mapping
                .as_ref()
                .filter(|_| {
                    pages.iter().any(
                        |p| matches!(p.backing, Backing::Sysv { slot: owner, .. } if owner == slot),
                    )
                })
                .map(|m| ShmMapping {
                    address: m.address,
                    _handle: m._handle.inherit(child_pid),
                })
        }));
        Ok(Self {
            stack: self.stack.clone(),
            layout,
            // fork creates a new address space without inheriting mlock state.
            pages: UserPages {
                entries: pages,
                locked: Vec::new(),
            },
            attachments,
        })
    }

    pub(super) fn invalidate_file(
        &self,
        table: &mut PageTable,
        change: crate::disk::FileInvalidation,
    ) {
        for entry in &self.pages.entries {
            if let Backing::File(file) = &entry.backing {
                let page = file;
                let pin = match page.resident.exclusive_access().as_ref() {
                    Some(FileResidence::Shared(pin)) => Some(*pin),
                    Some(FileResidence::Private(_)) => None,
                    None => continue,
                };
                if change.matches(&page.file.0, page.offset, pin) {
                    entry.unmap(table);
                    page.release_resident();
                    // Keep the mapping and its lock reservation. A future
                    // access observes the new EOF or page-ins after growth.
                    entry.map(table);
                }
            }
        }
    }

    pub(super) fn release(&self, table: &mut PageTable) {
        table.release_private_range(
            VirtAddr::from(self.stack.start).floor(),
            VirtAddr::from(self.stack.end).ceil(),
        );
        // Table walks skip unallocated directories and only release private
        // PTEs. File and shared ownership remains with the entries below.
        let ordinary = self.layout.base()..self.layout.arena_end();
        let high = self.layout.reserved_ranges().map(|(range, _)| range);
        for range in core::iter::once(ordinary).chain(high) {
            table.release_private_range(
                VirtAddr::from(range.start).floor(),
                VirtAddr::from(range.end).floor(),
            );
        }
        for page in &self.pages.entries {
            page.unmap(table);
        }
    }

    fn reap_unmapped_attachments(&mut self) {
        for (index, mapping) in self.attachments.iter_mut().enumerate() {
            if mapping.is_some()
                && !self
                    .pages
                    .entries
                    .iter()
                    .any(|page| matches!(page.backing, Backing::Sysv { slot, .. } if slot == index))
            {
                *mapping = None;
            }
        }
    }

    fn shmat(&mut self, table: &mut PageTable, args: [usize; 6]) -> Result<isize, isize> {
        const SHM_RDONLY: usize = 0o10000;
        const SHM_RND: usize = 0o20000;
        const SHM_REMAP: usize = 0o40000;
        const SHM_EXEC: usize = 0o100000;
        let [id, requested, flags, ..] = args;
        let mut addr = requested;
        if flags & SHM_RND != 0 {
            addr &= !(PAGE - 1);
        }
        if !addr.is_multiple_of(PAGE)
            || (flags & SHM_REMAP != 0 && addr == 0)
            || (requested != 0 && addr == 0)
        {
            return Err(-22);
        }
        let mut handle = super::sysv_shm::attachment(id as i32, flags)?;
        let prot = 1
            | if flags & SHM_RDONLY == 0 { 2 } else { 0 }
            | if flags & SHM_EXEC != 0 { 4 } else { 0 };
        let mmap_flags = MAP_SHARED
            | MAP_ANONYMOUS
            | if addr == 0 {
                0
            } else if flags & SHM_REMAP != 0 {
                MAP_FIXED
            } else {
                MAP_FIXED_NOREPLACE
            };
        let count = handle.pages().len();
        let slot = self
            .attachments
            .iter()
            .position(Option::is_none)
            .unwrap_or(self.attachments.len());
        if slot == self.attachments.len() {
            self.attachments.try_reserve(1).map_err(|_| ENOMEM)?;
        }
        self.pages.entries.try_reserve(count).map_err(|_| ENOMEM)?;
        let address = self.layout.mmap(
            [addr, count * PAGE, prot, mmap_flags, 0, 0],
            |range, _, _| {
                for va in range.clone().step_by(PAGE) {
                    table
                        .prepare_leaf(VirtAddr::from(va).floor())
                        .ok_or(ENOMEM)?;
                }
                self.pages.remove(table, range.clone());
                for (va, shared_page) in range.step_by(PAGE).zip(handle.pages()) {
                    let page = UserPage {
                        addr: va,
                        prot: prot as u8,
                        backing: Backing::Sysv {
                            page: shared_page,
                            slot,
                            writable: prot & 2 != 0,
                        },
                    };
                    page.map(table);
                    self.pages.entries.push(page);
                }
                Ok(())
            },
        );
        if address < 0 {
            // shmat reports EINVAL for an occupied explicit address.
            return Err(if address == -17 { -22 } else { address });
        }
        handle.activate();
        let mapping = Some(ShmMapping {
            address: address as usize,
            _handle: handle,
        });
        if slot == self.attachments.len() {
            self.attachments.push(mapping);
        } else {
            self.attachments[slot] = mapping;
        }
        self.reap_unmapped_attachments();
        Ok(address)
    }

    fn shmdt(&mut self, table: &mut PageTable, addr: usize) -> Result<(), isize> {
        // Find the first surviving part of an attachment with this original
        // base. MAP_FIXED may have replaced its first or some interior pages.
        let slot = self
            .pages
            .entries
            .iter()
            .filter_map(|page| match page.backing {
                Backing::Sysv { slot, .. } if self.attachments[slot].as_ref()?.address == addr => {
                    Some((page.addr, slot))
                }
                _ => None,
            })
            .min()
            .ok_or(-22isize)?
            .1;
        let locked = &mut self.pages.locked;
        self.pages.entries.retain(|page| {
            if matches!(page.backing, Backing::Sysv { slot: owner, .. } if owner == slot) {
                page.unmap(table);
                let result = self.layout.munmap(page.addr, PAGE, |_| {});
                debug_assert_eq!(result, 0);
                if let Ok(index) = locked.binary_search(&page.addr) {
                    locked.remove(index);
                }
                false
            } else {
                true
            }
        });
        self.attachments[slot] = None;
        Ok(())
    }

    /// This single-hart suite runs with root credentials and has no swap or
    /// eviction. Mappings own their frames until unmap/exec, so residency needs
    /// no extra reference that could outlive a mapping. Private writable pages
    /// still require a real prefault: a zero or shared COW leaf can allocate.
    fn lock_memory(
        &mut self,
        table: &PageTable,
        address: usize,
        len: usize,
        lock: bool,
    ) -> Result<(), isize> {
        let start = address & !(PAGE - 1);
        let end = address
            .checked_add(len)
            .and_then(|end| end.checked_next_multiple_of(PAGE))
            .ok_or(-22isize)?;
        if start == end {
            return Ok(());
        }
        if end > super::USER_END {
            return Err(ENOMEM);
        }
        let range = start..end;
        let addresses = range.clone().step_by(PAGE);
        // Verify the whole range first. munlock accepts a reserved VMA even
        // when PROT_NONE or a file's EOF leaves it without an accessible PTE.
        for addr in addresses.clone() {
            let vpn = VirtAddr::from(addr).floor();
            let flags = table
                .translate(vpn)
                .map_or(PTEFlags::empty(), |p| p.flags());
            let mapped = self.layout.page_prot(addr).is_some() || flags.contains(PTEFlags::U);
            // A deferred file leaf still carries its permitted access bits.
            // PROT_NONE reservations and wholly past-EOF pages cannot be populated.
            let populated_or_deferred = flags.contains(PTEFlags::U)
                && flags.intersects(PTEFlags::R | PTEFlags::W | PTEFlags::X);
            let past_eof = lock
                && self.pages.entries.iter().any(|entry| {
                    entry.addr == addr
                        && matches!(&entry.backing, Backing::File(file) if file.past_eof())
                });
            if !mapped || (lock && !populated_or_deferred) || past_eof {
                return Err(ENOMEM);
            }
        }
        let locked = self.pages.locked_indices(&range);
        if lock {
            self.pages
                .locked
                .try_reserve(addresses.len() - locked.len())
                .map_err(|_| ENOMEM)?;
            for addr in addresses.clone() {
                let vpn = VirtAddr::from(addr).floor();
                if !table.prefault_lock(vpn) {
                    // POSIX mlock reports EAGAIN if a valid mapping could not
                    // be populated. Already populated pages keep their data.
                    return Err(-11);
                }
            }
        }
        self.pages.locked.drain(locked);
        if lock {
            self.pages.locked.extend(addresses);
            self.pages.locked.sort_unstable();
        }
        Ok(())
    }

    fn advise(&mut self, table: &mut PageTable, args: [usize; 6]) -> Result<(), isize> {
        use super::linux_vm::madvise::Advice;
        let action = self.layout.madvise(
            args,
            super::USER_END,
            |range| !self.pages.locked_indices(range).is_empty(),
            |addr| {
                table
                    .translate(VirtAddr::from(addr).floor())
                    .is_some_and(|pte| pte.flags().contains(PTEFlags::U))
            },
        )?;
        match action {
            Advice::Done => {}
            Advice::Prefetch(range) => {
                // Anonymous reads already use present zero leaves. Avoid
                // writable prefaults here: they would break private COW.
                for page in &self.pages.entries {
                    if range.contains(&page.addr)
                        && page.prot & 1 != 0
                        && matches!(page.backing, Backing::File(_))
                    {
                        table.resolve_file(VirtAddr::from(page.addr).floor(), PTEFlags::R);
                    }
                }
            }
            Advice::Discard(range) => {
                if self.layout.page_prot(range.start).is_none()
                    && !(self.stack.contains(&range.start) && range.end <= self.stack.end)
                {
                    return Err(-22); // No reload source for the ELF image.
                }
                table.discard_private_range(
                    VirtAddr::from(range.start).floor(),
                    VirtAddr::from(range.end).floor(),
                );
                for entry in self
                    .pages
                    .entries
                    .iter()
                    .filter(|p| range.contains(&p.addr))
                {
                    // Shared anonymous and SysV frames are the backing store.
                    // File leaves can instead drop their cache pin or private
                    // snapshot and refault from the original inode and offset.
                    if let Backing::File(file) = &entry.backing {
                        entry.unmap(table);
                        if let FileSlot::Text(pages, index) = file
                            && pages[*index]
                                .users
                                .load(core::sync::atomic::Ordering::Relaxed)
                                > 1
                        {
                            // Other tasks can still have valid translations
                            // into this immutable descriptor's resident page.
                            if entry.prot != 0 {
                                table.defer_file(
                                    VirtAddr::from(entry.addr).floor(),
                                    file,
                                    leaf_flags(entry.prot),
                                );
                            }
                        } else {
                            file.release_resident();
                            entry.map(table);
                        }
                    }
                }
            }
            Advice::Remove(range) => {
                let page_count = range.len() / PAGE;
                let mut entries = Vec::new();
                entries.try_reserve_exact(page_count).map_err(|_| ENOMEM)?;
                for page in self
                    .pages
                    .entries
                    .iter()
                    .filter(|p| range.contains(&p.addr))
                {
                    let Backing::File(file) = &page.backing else {
                        return Err(-22);
                    };
                    entries.push((page.addr, file));
                }
                // Anonymous pages have no backing entry; MADV_REMOVE rejects them.
                if entries.len() != page_count {
                    return Err(-22);
                }
                entries.sort_unstable_by_key(|entry| entry.0);
                let mut i = 0;
                while i < entries.len() {
                    let file = entries[i].1;
                    let mut j = i + 1;
                    while j < entries.len()
                        && Arc::ptr_eq(&entries[j].1.file, &file.file)
                        && entries[j].1.offset == file.offset + (j - i) * PAGE
                    {
                        j += 1;
                    }
                    file.file.remove(file.offset, (j - i) * PAGE)?;
                    i = j;
                }
            }
        }
        Ok(())
    }

    pub(super) fn syscall(&mut self, table: &mut PageTable, id: usize, args: [usize; 6]) -> isize {
        if id == 233 {
            return self.advise(table, args).map_or_else(|e| e, |()| 0);
        }
        if id == 227 {
            return sync_mapped_range(
                args,
                |addr| {
                    addr < super::USER_END
                        && (self.layout.page_prot(addr).is_some()
                            || table
                                .translate(VirtAddr::from(addr).floor())
                                .is_some_and(|pte| pte.flags().contains(PTEFlags::U)))
                },
                |range| !self.pages.locked_indices(&range).is_empty(),
            );
        }
        if id == 228 || id == 229 {
            return self
                .lock_memory(table, args[0], args[1], id == 228)
                .map_or_else(|e| e, |()| 0);
        }
        if id == 196 {
            return self.shmat(table, args).unwrap_or_else(|e| e);
        }
        if id == 197 {
            return self.shmdt(table, args[0]).map_or_else(|e| e, |()| 0);
        }
        let arena_end = self.layout.arena_end();
        let pages = &mut self.pages;
        let result = match id {
            214 => self.layout.brk(args[0], |range, prot| match prot {
                Some(prot) => pages.replace(table, range, prot, None, 0),
                None => {
                    pages.remove(table, range);
                    Ok(())
                }
            }) as isize,
            215 => self
                .layout
                .munmap(args[0], args[1], |range| pages.remove(table, range)),
            222 => self.layout.mmap(args, |range, prot, file| {
                if range.start >= arena_end && prot == 0 && file.is_none() {
                    // Replacing a previously activated reservation discards
                    // its private leaves, including any COW references.
                    pages.remove(table, range);
                    return Ok(());
                }
                pages.replace(table, range, prot, file, args[3])
            }),
            226 if args[0] < self.layout.base() => {
                protect_range(args[0], args[1], args[2])
                    .and_then(|range| {
                        // The ELF and initial stack are separated from the arena
                        // by an unmapped page. Reject ranges crossing that hole.
                        if range.end > self.layout.base() {
                            return Err(ENOMEM);
                        }
                        table.protect_image(range, args[2] as u8)
                    })
                    .map_or_else(|e| e, |()| 0)
            }
            226 => self
                .layout
                .mprotect(args[0], args[1], args[2], |range, prot| {
                    // Validate the whole range before changing mixed file
                    // and anonymous reservations. Any deferred file PTE is
                    // now installed; only untouched anonymous holes remain.
                    pages.protect(table, range.clone(), prot)?;
                    if range.start >= arena_end && prot != 0 {
                        for addr in range.step_by(PAGE) {
                            let vpn = VirtAddr::from(addr).floor();
                            if table.translate(vpn).is_some_and(|pte| pte.bits == 0) {
                                table.map_private_zero(vpn, prot);
                            }
                        }
                    }
                    Ok(())
                }),
            _ => -38,
        };
        if result >= 0 && matches!(id, 215 | 222) {
            self.reap_unmapped_attachments();
        }
        result
    }
}
