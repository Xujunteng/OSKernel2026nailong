// SPDX-License-Identifier: GPL-3.0-only
//! Bounded, volatile workspace for newly created files and directories.
//!
//! 读写要区分三个编号。文件偏移决定逻辑页号，`Node.pages` 中的下标定位
//! 稀疏索引项，`PageEntry.slot` 才能索引页池。空洞不占用数据槽。
//! 目录项、映射和页固定分别计数。排查删除后的可见性可从 `detach_inner`
//! 追到 `release_mapping`，排查物理页复用则从 `pin` 与 `retire` 入手。
use super::Metadata;
use super::{EINVAL, ENOENT, Result};
use alloc::vec::Vec;
use core::cell::{Ref, RefCell, RefMut, UnsafeCell};
use core::ops::Range;

#[path = "ram/loop_cache.rs"]
mod loop_cache;
pub(super) use loop_cache::LoopCache;
use loop_cache::LoopPages;

pub(super) const BLOCK: usize = 4096;
pub(super) const F_SEAL_SEAL: u32 = 0x0001;
pub(super) const F_SEAL_SHRINK: u32 = 0x0002;
pub(super) const F_SEAL_GROW: u32 = 0x0004;
pub(super) const F_SEAL_WRITE: u32 = 0x0008;
pub(super) const F_SEAL_FUTURE_WRITE: u32 = 0x0010;
pub(super) const F_SEAL_EXEC: u32 = 0x0020;
pub(super) const F_SEAL_ALL: u32 =
    F_SEAL_SEAL | F_SEAL_SHRINK | F_SEAL_GROW | F_SEAL_WRITE | F_SEAL_FUTURE_WRITE | F_SEAL_EXEC;
pub(super) const FS_COMPR_FL: u32 = 0x0000_0004;
pub(super) const FS_SYNC_FL: u32 = 0x0000_0008;
pub(super) const FS_IMMUTABLE_FL: u32 = 0x0000_0010;
pub(super) const FS_APPEND_FL: u32 = 0x0000_0020;
pub(super) const FS_NODUMP_FL: u32 = 0x0000_0040;
pub(super) const FS_NOATIME_FL: u32 = 0x0000_0080;
pub(super) const FS_DIRSYNC_FL: u32 = 0x0001_0000;
pub(super) const FS_SUPPORTED_FL: u32 = FS_COMPR_FL
    | FS_SYNC_FL
    | FS_IMMUTABLE_FL
    | FS_APPEND_FL
    | FS_NODUMP_FL
    | FS_NOATIME_FL
    | FS_DIRSYNC_FL;
pub(super) const STATX_ATTR_SUPPORTED: u64 =
    (FS_COMPR_FL | FS_IMMUTABLE_FL | FS_APPEND_FL | FS_NODUMP_FL) as u64;
const EPERM: isize = -1;
const EBUSY: isize = -16;
const EOPNOTSUPP: isize = -95;

#[derive(Clone, Copy)]
pub(super) enum FallocateMode {
    Allocate { keep_size: bool },
    PunchHole,
    ZeroRange { keep_size: bool },
    CollapseRange,
    InsertRange,
}
// Bound resident data and pinned disk pages independently of logical file size.
const BASE_PAGES: usize = (40 << 20) / BLOCK;
// File data is lent on demand. The limit also bounds slot metadata; both
// backends reserve physical memory for VM allocations before lending pages.
const PAGE_COUNT: usize = if cfg!(any(target_arch = "riscv64", target_arch = "loongarch64")) {
    (640 << 20) / BLOCK
} else {
    BASE_PAGES
};
// A full writable filesystem must not starve the kernel's IPC paths.
// Keep one default pipe's worth of kernel storage shared by all queues,
// outside file capacity, mmap pins, memcg file charges and resize limits.
const PIPE_RESERVE: usize = u16::BITS as usize;
const _: () = assert!(PAGE_COUNT + PIPE_RESERVE <= u32::MAX as usize);
const MAX_FILE_SIZE: usize = i64::MAX as usize;
// Capacity is a namespace limit, not a count of preallocated file pages.
pub(super) const SLOTS: usize = 1 << 18;
pub(super) const FIRST_INODE: u32 = u32::MAX - SLOTS as u32 + 1;
const MAX_MOUNT_LIMITS: usize = 8;
const ENOSPC: isize = -28;
const EFBIG: isize = -27;

// On LA trade 24 MiB of low fixed file data for the kernel heap:
// node chunks grow on demand and file data can use the high RAM bank.
const RESERVED_PAGES: usize = if cfg!(target_arch = "riscv64") {
    (8 << 20) / BLOCK
} else if cfg!(target_arch = "loongarch64") {
    (16 << 20) / BLOCK
} else {
    BASE_PAGES
};

#[repr(C, align(4096))]
struct Block(UnsafeCell<[u8; BLOCK]>);

pub(crate) struct FilePages {
    reserved: [Block; RESERVED_PAGES],
    pipe_reserve: [Block; PIPE_RESERVE],
    #[cfg(target_arch = "riscv64")]
    extra: [Option<crate::mm::FrameTracker>; PAGE_COUNT - RESERVED_PAGES],
    #[cfg(target_arch = "loongarch64")]
    extra: [usize; PAGE_COUNT - RESERVED_PAGES],
}

impl FilePages {
    pub(crate) const fn new() -> Self {
        Self {
            reserved: [const { Block(UnsafeCell::new([0; BLOCK])) }; RESERVED_PAGES],
            pipe_reserve: [const { Block(UnsafeCell::new([0; BLOCK])) }; PIPE_RESERVE],
            #[cfg(target_arch = "riscv64")]
            extra: [const { None }; PAGE_COUNT - RESERVED_PAGES],
            #[cfg(target_arch = "loongarch64")]
            extra: [0; PAGE_COUNT - RESERVED_PAGES],
        }
    }

    fn available_extra() -> usize {
        #[cfg(target_arch = "riscv64")]
        {
            // Preserve space for VM faults, page tables and fork while RAM
            // files are live. These frames stay in the allocator.
            const VM_RESERVE: usize = (32 << 20) / BLOCK;
            crate::mm::frame_memory().free.saturating_sub(VM_RESERVE)
        }
        #[cfg(target_arch = "loongarch64")]
        {
            crate::la_user_cpu::image_pool::available_file_pages()
        }
        #[cfg(not(any(target_arch = "loongarch64", target_arch = "riscv64")))]
        0
    }

    fn allocate(&mut self, slot: usize, clear: bool) -> Result<()> {
        #[cfg(target_arch = "riscv64")]
        if slot >= RESERVED_PAGES {
            if FilePages::available_extra() == 0 {
                return Err(ENOSPC);
            }
            self.extra[slot - RESERVED_PAGES] = Some(crate::mm::frame_alloc().ok_or(ENOSPC)?);
            return Ok(());
        }
        #[cfg(target_arch = "loongarch64")]
        if slot >= RESERVED_PAGES {
            let address = crate::la_user_cpu::image_pool::borrow_file_page().ok_or(ENOSPC)?;
            self.extra[slot - RESERVED_PAGES] = address;
        }
        if clear {
            self.edit(slot, |bytes| {
                // SAFETY: `bytes` is a 4096-byte aligned exclusive page buffer.
                unsafe { fast_zero_bytes(bytes.as_mut_ptr(), BLOCK) };
            });
        }
        Ok(())
    }

    fn release(&mut self, _slot: usize) {
        #[cfg(target_arch = "riscv64")]
        if _slot >= RESERVED_PAGES {
            drop(self.extra[_slot - RESERVED_PAGES].take());
        }
        #[cfg(target_arch = "loongarch64")]
        if _slot >= RESERVED_PAGES {
            let address = core::mem::take(&mut self.extra[_slot - RESERVED_PAGES]);
            // SAFETY: a slot is freed only after retiring its final mapping pin.
            unsafe { crate::la_user_cpu::image_pool::return_file_page(address) };
        }
    }

    #[inline]
    fn pointer(&self, slot: usize) -> *mut [u8; BLOCK] {
        #[cfg(target_arch = "riscv64")]
        if slot >= RESERVED_PAGES {
            let frame = self.extra[slot - RESERVED_PAGES]
                .as_ref()
                .expect("live file frame");
            let address = crate::mm::PhysAddr::from(frame.ppn).0;
            return core::ptr::with_exposed_provenance_mut(address);
        }
        #[cfg(target_arch = "loongarch64")]
        if slot >= RESERVED_PAGES {
            let address = self.extra[slot - RESERVED_PAGES];
            debug_assert_ne!(address, 0);
            return core::ptr::with_exposed_provenance_mut(address);
        }
        self.reserved[slot].0.get()
    }

    #[inline]
    fn edit<T>(&self, slot: usize, f: impl FnOnce(&mut [u8; BLOCK]) -> T) -> T {
        // SAFETY: the workspace serializes transfers and stops the guest while
        // bytes are borrowed. No reference to the bytes escapes the closure.
        unsafe { f(&mut *self.pointer(slot)) }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Owner {
    Free,
    File,
    Retired,
    Disk,
    Pipe,
}

#[derive(Clone, Copy)]
struct Slot {
    owner: Owner,
    pins: u32,
    memcg: u32,
}

impl Slot {
    const FREE: Self = Self {
        owner: Owner::Free,
        pins: 0,
        memcg: 0,
    };
}

struct DiskPage {
    inode: u32,
    offset: u64,
    slot: u32,
}

struct PagePool {
    backing: &'static mut FilePages,
    slots: [Slot; PAGE_COUNT],
    first_free: usize,
    used: usize,
    disk: Vec<DiskPage>,
    clean: [LoopPages; super::loopdev::COUNT],
    pub(super) clean_active: bool,
    cache_enabled: bool,
    pipe_used: u16,
    current_memcg: u32,
    memcg_pages: Vec<(u32, usize)>,
}

impl PagePool {
    const fn new(backing: &'static mut FilePages) -> Self {
        Self {
            backing,
            slots: [Slot::FREE; PAGE_COUNT],
            first_free: 0,
            used: 0,
            disk: Vec::new(),
            clean: [const { LoopPages::EMPTY }; super::loopdev::COUNT],
            clean_active: false,
            cache_enabled: false,
            pipe_used: 0,
            current_memcg: 0,
            memcg_pages: Vec::new(),
        }
    }

    fn charge_memcg(&mut self, dir: u32) -> u32 {
        if dir == 0 {
            return 0;
        }
        if let Some((_, count)) = self.memcg_pages.iter_mut().find(|(d, _)| *d == dir) {
            *count += 1;
            return dir;
        }
        if self.memcg_pages.try_reserve(1).is_err() {
            return 0;
        }
        self.memcg_pages.push((dir, 1));
        dir
    }

    fn uncharge_memcg(&mut self, dir: u32) {
        if dir == 0 {
            return;
        }
        if let Some(pos) = self.memcg_pages.iter().position(|(d, _)| *d == dir) {
            if self.memcg_pages[pos].1 <= 1 {
                self.memcg_pages.swap_remove(pos);
            } else {
                self.memcg_pages[pos].1 -= 1;
            }
        }
    }

    fn reserved_free(&self) -> usize {
        if RESERVED_PAGES == PAGE_COUNT {
            return PAGE_COUNT - self.used;
        }
        self.slots[..RESERVED_PAGES]
            .iter()
            .filter(|slot| slot.owner == Owner::Free)
            .count()
    }

    fn available(&self) -> usize {
        let reserved = self.reserved_free();
        reserved
            + (PAGE_COUNT - self.used - reserved).min(FilePages::available_extra())
            + self.clean_count()
    }

    fn allocate_kind(&mut self, clear: bool, owner: Owner) -> Result<u32> {
        loop {
            match self.try_allocate(clear, owner) {
                Err(ENOSPC) if self.reclaim_one() => continue,
                result => return result,
            }
        }
    }

    fn try_allocate(&mut self, clear: bool, owner: Owner) -> Result<u32> {
        let relative = self.slots[self.first_free..]
            .iter()
            .position(|slot| slot.owner == Owner::Free)
            .ok_or(ENOSPC)?;
        let index = self.first_free + relative;
        self.backing.allocate(index, clear)?;
        self.first_free = index + 1;
        self.used += 1;
        let memcg = if matches!(owner, Owner::File | Owner::Disk) {
            self.charge_memcg(self.current_memcg)
        } else {
            0
        };
        self.slots[index].owner = owner;
        self.slots[index].memcg = memcg;
        Ok(index as u32)
    }

    #[inline]
    fn slot_prezeroed(slot: u32) -> bool {
        cfg!(target_arch = "riscv64") && slot as usize >= RESERVED_PAGES
    }

    fn allocate(&mut self, clear: bool) -> Result<u32> {
        self.allocate_kind(clear, Owner::File)
    }

    fn free(&mut self, slot: u32) {
        let index = slot as usize;
        let memcg = self.slots[index].memcg;
        self.uncharge_memcg(memcg);
        self.slots[index] = Slot::FREE;
        self.first_free = self.first_free.min(index);
        self.used -= 1;
        self.backing.release(index);
    }

    // 文件已经放弃这个槽，映射却可能仍指向原物理页。先将有引用的页标为
    // Retired，等最后一个 pin 释放后才能把同一地址分配给别的文件。
    fn retire(&mut self, slot: u32) {
        let owner = &mut self.slots[slot as usize];
        if owner.pins == 0 {
            self.free(slot);
        } else {
            owner.owner = Owner::Retired;
        }
    }

    fn reset(&mut self) {
        for (index, slot) in self.slots.iter_mut().enumerate() {
            if slot.owner != Owner::Free {
                self.backing.release(index);
                *slot = Slot::FREE;
            }
        }
        self.first_free = 0;
        self.used = 0;
        self.disk.clear();
        self.clean = [const { LoopPages::EMPTY }; super::loopdev::COUNT];
        self.clean_active = false;
        self.cache_enabled = false;
        self.pipe_used = 0;
        self.current_memcg = 0;
        self.memcg_pages.clear();
    }

    #[inline]
    fn edit<T>(&self, slot: u32, f: impl FnOnce(&mut [u8; BLOCK]) -> T) -> T {
        self.backing.edit(slot as usize, f)
    }
}

/// One reference to a file's physical page. The VM either retains a second
/// reference on fork or shares ownership of this one until the final unmap.
#[derive(Clone, Copy, Debug)]
pub(crate) struct FilePage {
    // A shared mapping keeps the access mode of its original open description
    // even after close, dup, or fork. The disk cache is always read-only.
    #[cfg(test)]
    pub(crate) may_write: bool,
    inode: u32,
    slot: u32,
    generation: u64,
    address: usize,
}

impl FilePage {
    pub(crate) fn address(self) -> usize {
        self.address
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Entry(usize);

impl Entry {
    pub(super) fn is_alias(self) -> bool {
        self.0 >= SLOTS
    }

    pub(super) fn node(inode: u32) -> Self {
        debug_assert!(inode >= FIRST_INODE);
        Self((inode - FIRST_INODE) as usize)
    }
}

// Keep short names in the inode. Long components retain the full NAME_MAX
// range, but pay their storage cost only when present.
const INLINE: usize = 23;
enum Name {
    Short(u8, [u8; INLINE]),
    Long(Vec<u8>),
}

struct Dentry {
    linked: bool,
    parent: u32,
    name: Name,
}

impl Dentry {
    const EMPTY: Self = Self {
        linked: false,
        parent: 0,
        name: Name::Short(0, [0; INLINE]),
    };

    fn new(parent: u32, name: &[u8]) -> Result<Self> {
        let len = u8::try_from(name.len()).map_err(|_| EINVAL)?;
        let name = if name.len() <= INLINE {
            let mut bytes = [0; INLINE];
            bytes[..name.len()].copy_from_slice(name);
            Name::Short(len, bytes)
        } else {
            let mut bytes = Vec::new();
            bytes.try_reserve_exact(name.len()).map_err(|_| ENOSPC)?;
            bytes.extend_from_slice(name);
            Name::Long(bytes)
        };
        Ok(Self {
            linked: true,
            parent,
            name,
        })
    }

    fn name(&self) -> &[u8] {
        match &self.name {
            Name::Short(n, bytes) => &bytes[..usize::from(*n)],
            Name::Long(bytes) => bytes,
        }
    }
}

struct Alias {
    inode: u32,
    location: Dentry,
}

// 一个逻辑块可以已有存储但尚未初始化。检查已分配空间时要计入它，
// 向用户返回内容时却不能把未初始化的旧字节当成文件数据。
struct PageEntry {
    logical: usize,
    slot: u32,
    initialized: bool,
}

struct XattrEntry {
    name: Vec<u8>,
    value: Vec<u8>,
}

const HASH_BUCKETS: usize = SLOTS / 2;
const NO_NODE: u32 = u32::MAX;

fn dentry_bucket(parent: u32, name: &[u8]) -> usize {
    let mut hash = 0x811c_9dc5u32 ^ parent;
    for &byte in name {
        hash ^= u32::from(byte);
        hash = hash.wrapping_mul(0x0100_0193);
    }
    (hash as usize) & (HASH_BUCKETS - 1)
}

/// Hash the component once for lookup and insertion. The key only borrows
/// the syscall's pathname. It never refers into the mutable inode table.
#[derive(Clone, Copy)]
pub(super) struct ChildName<'a> {
    parent: u32,
    name: &'a [u8],
    bucket: usize,
}

impl<'a> ChildName<'a> {
    pub(super) fn new(parent: u32, name: &'a [u8]) -> Self {
        Self {
            parent,
            name,
            bucket: dentry_bucket(parent, name),
        }
    }
}

/// A transient cursor, not an identity. Open files and /proc retain Entry
/// only. Never carry this across a namespace change or a scheduling point.
pub(super) struct Found {
    pub(super) entry: Entry,
    bucket: usize,
    previous: u32,
}

struct Node {
    #[cfg(any(test, feature = "ltp-job-groups"))]
    scratch_origin: Option<(u32, u32)>,
    live: bool,
    linkable: bool,
    is_memfd: bool,
    generation: u32,
    seals: u32,
    fs_flags: u32,
    mount: u32,
    location: Dentry,
    mode: u16,
    links: u16,
    // Aliases share inodes, so SLOTS only bounds subdirectories. Each
    // of at most SLOTS nodes has at most u16::MAX names.
    live_children: u64,
    linked_subdirs: u32,
    hash_next: u32,
    uid: u32,
    gid: u32,
    rdev: u32,
    size: usize,
    logical_reserved_pages: usize,
    mapping_id: u64,
    mappings: usize,
    writable_mappings: usize,
    times: [(i64, u32); 3],
    // Sorted by logical page. A hole takes no space even near the offset limit.
    pages: Vec<PageEntry>,
    xattrs: Vec<XattrEntry>,
}

#[cfg(test)]
#[test]
fn hard_links_do_not_make_a_large_parent_appear_empty() {
    let mut dir = Node::EMPTY;
    dir.adjust_counts(65_533, 0);
    for _ in 0..3 {
        dir.adjust_counts(1, 0);
    }
    assert_eq!(dir.live_children, 65_536);
    dir.adjust_counts(-3, 0);
    assert_eq!(dir.live_children, 65_533);
}

impl Node {
    fn adjust_counts(&mut self, entries: i32, subdirs: i32) {
        self.live_children = self.live_children.wrapping_add_signed(i64::from(entries));
        self.linked_subdirs = self.linked_subdirs.wrapping_add_signed(subdirs);
    }

    const EMPTY: Self = Self {
        #[cfg(any(test, feature = "ltp-job-groups"))]
        scratch_origin: None,
        live: false,
        linkable: false,
        is_memfd: false,
        generation: 0,
        seals: 0,
        fs_flags: 0,
        mount: 0,
        location: Dentry::EMPTY,
        mode: 0,
        links: 0,
        live_children: 0,
        linked_subdirs: 0,
        hash_next: NO_NODE,
        uid: 0,
        gid: 0,
        rdev: 0,
        size: 0,
        logical_reserved_pages: 0,
        mapping_id: 0,
        mappings: 0,
        writable_mappings: 0,
        times: [(0, 0); 3],
        pages: Vec::new(),
        xattrs: Vec::new(),
    };

    #[cold]
    #[inline(never)]
    fn page_index_slow(&self, logical: usize) -> core::result::Result<usize, usize> {
        if self.pages.last().is_none_or(|page| page.logical < logical) {
            return Err(self.pages.len());
        }
        self.pages
            .binary_search_by_key(&logical, |page| page.logical)
    }

    #[inline]
    fn page_index(&self, logical: usize) -> core::result::Result<usize, usize> {
        if self
            .pages
            .get(logical)
            .is_some_and(|page| page.logical == logical)
        {
            return Ok(logical);
        }
        self.page_index_slow(logical)
    }

    #[inline]
    fn page_index_hint(&self, logical: usize, hint: usize) -> core::result::Result<usize, usize> {
        if let Some(page) = self.pages.get(hint) {
            if page.logical == logical {
                return Ok(hint);
            }
            if page.logical > logical && (hint == 0 || self.pages[hint - 1].logical < logical) {
                return Err(hint);
            }
        } else if hint == self.pages.len() && self.pages.last().is_none_or(|p| p.logical < logical)
        {
            // Sequential growth, including the first page. A hole before a
            // higher logical page still needs the normal sparse lookup.
            return Err(hint);
        }
        self.page_index(logical)
    }

    #[inline]
    fn page(&self, logical: usize) -> Option<u32> {
        self.page_index(logical)
            .ok()
            .map(|index| self.pages[index].slot)
    }

    // 顺序扫描时，命中就把提示移向下一项。读到空洞时保留插入点，
    // 因为下一逻辑页的首个候选恰好仍是这一项，跳过它会漏读已有数据。
    fn page_with_hint(&self, logical: usize, hint: &mut usize) -> Option<u32> {
        match self.page_index_hint(logical, *hint) {
            Ok(index) => {
                *hint = index + 1;
                Some(self.pages[index].slot)
            }
            Err(index) => {
                *hint = index;
                None
            }
        }
    }

    // 先给稀疏索引预留容量，再取物理页。调换顺序就需要在扩容失败时
    // 额外归还刚取得的页槽并撤销相应的内存计费。
    fn ensure_page(&mut self, pool: &mut PagePool, logical: usize, clear: bool) -> Result<usize> {
        match self.page_index(logical) {
            Ok(index) => Ok(index),
            Err(index) => {
                self.pages.try_reserve(1).map_err(|_| ENOSPC)?;
                let slot = pool.allocate(clear)?;
                self.pages.insert(
                    index,
                    PageEntry {
                        logical,
                        slot,
                        initialized: false,
                    },
                );
                Ok(index)
            }
        }
    }

    // Writes through a mapping can touch the padding after EOF. Zero the part
    // of that padding about to become visible before publishing the new size.
    // 扩展文件可能让旧 EOF 到新写入起点之间的内容首次可见。整页空洞
    // 可以在读取时合成零，但旧尾页中未被本次写入覆盖的部分必须单独处理。
    fn zero_growth_gap(&self, pool: &PagePool, end: usize) {
        let within = self.size % BLOCK;
        if within == 0 || end <= self.size {
            return;
        }
        if let Some(slot) = self.page(self.size / BLOCK) {
            let count = (end - self.size).min(BLOCK - within);
            pool.edit(slot, |data| data[within..within + count].fill(0));
        }
    }

    fn reserve_pages(&mut self, pool: &mut PagePool, pages: Range<usize>) -> Result<()> {
        if pages.len() == 1 {
            return self.ensure_page(pool, pages.start, true).map(|_| ());
        }
        let first = self
            .pages
            .partition_point(|page| page.logical < pages.start);
        let end = self.pages.partition_point(|page| page.logical < pages.end);
        let missing = pages.len() - (end - first);
        if missing == 0 {
            return Ok(());
        }
        if missing > pool.available() {
            return Err(ENOSPC);
        }
        self.pages.try_reserve(missing).map_err(|_| ENOSPC)?;

        // Keep the existing records intact until the whole reservation succeeds.
        let old_len = self.pages.len();
        let mut existing = first;
        for logical in pages {
            if existing < end && self.pages[existing].logical == logical {
                existing += 1;
                continue;
            }
            match pool.allocate(true) {
                Ok(slot) => self.pages.push(PageEntry {
                    logical,
                    slot,
                    initialized: false,
                }),
                Err(error) => {
                    for page in self.pages.drain(old_len..) {
                        pool.free(page.slot);
                    }
                    return Err(error);
                }
            }
        }
        if first != old_len {
            self.pages.sort_unstable_by_key(|page| page.logical);
        }
        Ok(())
    }
}

/// The VM may fault while a syscall is using the descriptor table. Keep the
/// workspace borrow separate and take it only for individual filesystem operations.
pub(crate) struct RamStorage(RefCell<Ram>);

// SAFETY: each instance is confined to a single guest hart, or is accessed
// under the enclosing test mutex on the host. See the constructor contract.
unsafe impl Sync for RamStorage {}

impl RamStorage {
    /// Bind this workspace to its dedicated page pool.
    ///
    /// # Safety
    /// Serialize all access, including shared borrows. The kernel uses a single hart
    /// and host tests hold the workspace mutex. `RefCell` alone cannot synchronize
    /// concurrent callers of this `Sync` wrapper.
    pub(crate) const unsafe fn new(pool: &'static mut FilePages) -> Self {
        Self(RefCell::new(Ram::new(pool)))
    }

    pub(super) fn borrow(&self) -> Ref<'_, Ram> {
        self.0.borrow()
    }

    pub(super) fn borrow_mut(&self) -> RefMut<'_, Ram> {
        self.0.borrow_mut()
    }
}

#[derive(Clone, Copy)]
struct MountLimit {
    root: u32,
    max_blocks: usize,
}

// Keep inode numbers stable without allocating the entire file table in the ELF.
// Keep the low-memory boot path heap-backed. Large namespaces borrow
// individual, non-contiguous pages from the same guarded source as file
// contents. Slots retain their generation until the next suite reset.
const CHUNK: usize = 16;

enum NodeChunk {
    Heap(Vec<Node>),
    #[cfg(target_arch = "riscv64")]
    Page(crate::mm::FrameTracker),
    #[cfg(target_arch = "loongarch64")]
    Page(usize),
}

impl NodeChunk {
    fn new(first: usize) -> Result<Self> {
        #[cfg(any(target_arch = "riscv64", target_arch = "loongarch64"))]
        if first >= 8192
            && let Some(chunk) = Self::borrow()
        {
            const {
                assert!(
                    size_of::<[Node; CHUNK]>() <= BLOCK && BLOCK.is_multiple_of(align_of::<Node>())
                )
            };
            let base = chunk.pointer();
            // SAFETY: a fresh, exclusive, aligned frame. Initialize all
            // elements before exposing any reference. No user mapping or
            // file data can use the same loan until this chunk is dropped.
            for i in 0..CHUNK {
                unsafe { base.add(i).write(Node::EMPTY) };
            }
            return Ok(chunk);
        }

        // Preserve the old capacity without a high bank. Do not exhaust
        // the kernel heap if VM pressure prevents a new loan.
        if first >= 65_536 && cfg!(any(target_arch = "riscv64", target_arch = "loongarch64")) {
            return Err(ENOSPC);
        }
        let mut nodes = Vec::new();
        nodes.try_reserve_exact(CHUNK).map_err(|_| ENOSPC)?;
        nodes.resize_with(CHUNK, || Node::EMPTY);
        Ok(Self::Heap(nodes))
    }

    #[cfg(target_arch = "riscv64")]
    fn borrow() -> Option<Self> {
        if FilePages::available_extra() == 0 {
            return None;
        }
        crate::mm::frame_alloc().map(Self::Page)
    }

    #[cfg(target_arch = "loongarch64")]
    fn borrow() -> Option<Self> {
        crate::la_user_cpu::image_pool::borrow_file_page().map(Self::Page)
    }

    #[cfg(any(target_arch = "riscv64", target_arch = "loongarch64"))]
    fn pointer(&self) -> *mut Node {
        let addr = match self {
            Self::Heap(_) => unreachable!(),
            #[cfg(target_arch = "riscv64")]
            Self::Page(frame) => crate::mm::PhysAddr::from(frame.ppn).0,
            #[cfg(target_arch = "loongarch64")]
            Self::Page(addr) => *addr,
        };
        core::ptr::with_exposed_provenance_mut(addr)
    }

    fn nodes(&self) -> &[Node] {
        match self {
            Self::Heap(v) => v,
            #[cfg(any(target_arch = "riscv64", target_arch = "loongarch64"))]
            // SAFETY: new initialized this extent and self owns the loan.
            Self::Page(_) => unsafe { core::slice::from_raw_parts(self.pointer(), CHUNK) },
        }
    }

    fn nodes_mut(&mut self) -> &mut [Node] {
        match self {
            Self::Heap(v) => v,
            #[cfg(any(target_arch = "riscv64", target_arch = "loongarch64"))]
            // SAFETY: same extent as nodes(), now exclusively borrowed.
            Self::Page(_) => unsafe { core::slice::from_raw_parts_mut(self.pointer(), CHUNK) },
        }
    }
}

#[cfg(any(target_arch = "riscv64", target_arch = "loongarch64"))]
impl Drop for NodeChunk {
    fn drop(&mut self) {
        if let Self::Page(_) = self {
            // SAFETY: destroy the initialized nodes exactly once before
            // returning the page. RV's FrameTracker drops automatically.
            unsafe {
                core::ptr::drop_in_place(self.pointer().cast::<[Node; CHUNK]>());
                #[cfg(target_arch = "loongarch64")]
                crate::la_user_cpu::image_pool::return_file_page(self.pointer() as usize);
            }
        }
    }
}

struct Nodes {
    chunks: Vec<NodeChunk>,
}

impl Nodes {
    const fn new() -> Self {
        Self { chunks: Vec::new() }
    }

    fn reserve(&mut self, index: usize) -> Result<()> {
        if index >= SLOTS {
            return Err(ENOSPC);
        }
        if index / CHUNK >= self.chunks.len() {
            debug_assert_eq!(index, self.chunks.len() * CHUNK);
            self.chunks.try_reserve(1).map_err(|_| ENOSPC)?;
            self.chunks.push(NodeChunk::new(index)?);
        }
        Ok(())
    }

    fn iter(&self, end: usize) -> impl Iterator<Item = &Node> {
        self.chunks[..end.div_ceil(CHUNK)]
            .iter()
            .flat_map(NodeChunk::nodes)
            .take(end)
    }

    fn iter_mut(&mut self, end: usize) -> impl Iterator<Item = &mut Node> {
        self.chunks[..end.div_ceil(CHUNK)]
            .iter_mut()
            .flat_map(NodeChunk::nodes_mut)
            .take(end)
    }

    fn pair(&mut self, a: usize, b: usize) -> Result<[&mut Node; 2]> {
        let (ac, bc) = (a / CHUNK, b / CHUNK);
        if ac == bc {
            return self.chunks[ac]
                .nodes_mut()
                .get_disjoint_mut([a % CHUNK, b % CHUNK])
                .map_err(|_| EINVAL);
        }
        let [left, right] = self.chunks.get_disjoint_mut([ac, bc]).map_err(|_| EINVAL)?;
        Ok([
            &mut left.nodes_mut()[a % CHUNK],
            &mut right.nodes_mut()[b % CHUNK],
        ])
    }
}

impl core::ops::Index<usize> for Nodes {
    type Output = Node;
    fn index(&self, i: usize) -> &Node {
        &self.chunks[i / CHUNK].nodes()[i % CHUNK]
    }
}

impl core::ops::IndexMut<usize> for Nodes {
    fn index_mut(&mut self, i: usize) -> &mut Node {
        &mut self.chunks[i / CHUNK].nodes_mut()[i % CHUNK]
    }
}

#[cfg(test)]
#[test]
fn namespace_slots_straddle_the_old_limit_and_reset() {
    let mut nodes = Nodes::new();
    for i in 0..=65_536 {
        nodes.reserve(i).unwrap();
        nodes[i].generation = i as u32;
    }
    assert_eq!(nodes.iter(65_537).count(), 65_537);
    let [low, high] = nodes.pair(0, 65_536).unwrap();
    assert_eq!(low.generation, 0);
    assert_eq!(high.generation, 65_536);
    high.generation = 99;
    assert_eq!(nodes[0].generation, 0);
    assert_eq!(nodes[65_536].generation, 99);
    assert_eq!(nodes.reserve(SLOTS), Err(ENOSPC));
    nodes.chunks.clear();
    nodes.reserve(0).unwrap();
    assert_eq!(nodes[0].generation, 0);
}

#[cfg(test)]
#[test]
fn directory_counts_stay_exact_above_16_bits() {
    let mut dir = Node::EMPTY;
    dir.adjust_counts(65_536, 65_536);
    assert_eq!(dir.linked_subdirs, 65_536);
    dir.adjust_counts(-4, -4);
    assert_eq!(dir.linked_subdirs, 65_532);
    assert_eq!(dir.live_children, 65_532);
}

#[test]
fn a_single_lookup_removes_exactly_one_collision_or_alias() {
    // SAFETY: only this test touches this storage and it runs single threaded.
    static mut POOL: FilePages = FilePages::new();
    static STORAGE: RamStorage = unsafe { RamStorage::new(&mut *core::ptr::addr_of_mut!(POOL)) };
    let mut ram = STORAGE.borrow_mut();
    let keys = ["entry3", "entry2380", "entry10855", "entry19610"]
        .map(|s| ChildName::new(2, s.as_bytes()));
    assert!(keys.iter().all(|k| k.bucket == keys[0].bucket));
    let first_id = ram.add_named(keys[0], 0o100600, None).unwrap();
    let stale = ram.find(keys[0]).unwrap();
    let mut ids = keys.map(|key| {
        Some(if key.name == keys[0].name {
            first_id
        } else {
            ram.add_named(key, 0o100600, None).unwrap()
        })
    });
    // A changed head must never splice out the intervening entries.
    assert_eq!(ram.detach_found(stale), Err(ENOENT));
    let first = ids[0].unwrap();
    ram.link(first, 2, b"alias", None).unwrap();
    // Middle, head, tail, last. A hard link survives the primary name.
    for index in [1, 3, 0, 2] {
        let found = ram.find(keys[index]).unwrap();
        assert_eq!(ram.entry_inode(found.entry), ids[index].take());
        ram.detach_found(found).unwrap();
        for (key, expected) in keys.iter().zip(ids) {
            assert_eq!(ram.child(key.parent, key.name), expected);
        }
        assert_eq!(ram.child(2, b"alias"), Some(first));
    }
    let alias = ram.find(ChildName::new(2, b"alias")).unwrap();
    ram.detach_found(alias).unwrap();
    assert!(ram.unlinked(first));
    assert_eq!(ram.child(2, b"alias"), None);
}

#[test]
fn gather_into_reused_pages_keeps_holes_zero_and_accounts_for_short_writes() {
    // SAFETY: no other test uses this backing store.
    static mut POOL: FilePages = FilePages::new();
    static STORE: RamStorage = unsafe { RamStorage::new(&mut *core::ptr::addr_of_mut!(POOL)) };
    let mut ram = STORE.borrow_mut();
    let old = ram.add(2, b"old", 0o100600, None).unwrap();
    ram.write(old, 0, &[0xa5; BLOCK * 3]).unwrap();
    ram.detach(Entry::node(old)).unwrap();
    assert_eq!(ram.collect(old), Some(2));

    let ino = ram.add(2, b"new", 0o100600, None).unwrap();
    let index = ram.index(ino).unwrap();
    let mut one = [1u8; 100];
    let mut two = [2u8; BLOCK];
    let mut three = [3u8; BLOCK];
    let slices = [
        (one.as_mut_ptr(), one.len()),
        (one.as_mut_ptr(), 0),
        (two.as_mut_ptr(), two.len()),
        (three.as_mut_ptr(), 31),
    ];
    // SAFETY: disjoint, initialized inputs, an unmapped file and a live index.
    let n = unsafe { ram.write_slices_fast(index, ino, 0, Some(2), 23, &slices, None) };
    assert_eq!(n, Ok(BLOCK + 131));
    assert_eq!(ram.pool.used, 2);
    let pages = &ram.nodes[index].pages;
    ram.pool.edit(pages[0].slot, |p| {
        assert!(p[..23].iter().all(|&b| b == 0));
        assert_eq!(&p[23..123], &one);
        assert!(p[123..].iter().all(|&b| b == 2));
    });
    ram.pool.edit(pages[1].slot, |p| {
        assert!(p[..123].iter().all(|&b| b == 2));
        assert_eq!(&p[123..154], &three[..31]);
        assert!(p[154..].iter().all(|&b| b == 0));
    });
    // A partial overwrite preserves bytes on both sides. The quota limits
    // growth to the last byte of the second page, even across two slices.
    let pos = BLOCK as u64 + 7;
    // SAFETY: same buffer and file guarantees as above.
    let n = unsafe { ram.write_slices_fast(index, ino, 0, Some(2), pos, &slices[..1], None) };
    assert_eq!(n, Ok(100));
    ram.pool.edit(ram.nodes[index].pages[1].slot, |p| {
        assert_eq!(p[6], 2);
        assert_eq!(&p[7..107], &one);
        assert_eq!(p[107], 2);
    });
    // SAFETY: same buffer and file guarantees as above.
    let n = unsafe { ram.write_slices_fast(index, ino, 0, Some(2), pos, &slices, None) };
    assert_eq!(n, Ok(BLOCK - 7));
    assert_eq!(ram.metadata(ino).unwrap().size, (BLOCK * 2) as u64);
    assert_eq!(ram.pool.used, 2);
    // SAFETY: same buffer and file guarantees as above.
    let n =
        unsafe { ram.write_slices_fast(index, ino, 0, Some(2), 2 * BLOCK as u64, &slices, None) };
    assert_eq!(n, Err(ENOSPC));
}

pub(super) struct Ram {
    nodes: Nodes,
    node_end: usize,
    first_free: usize,
    buckets: [u32; HASH_BUCKETS],
    aliases: Vec<Option<Alias>>,
    alias_count: usize,
    mount_limits: [Option<MountLimit>; MAX_MOUNT_LIMITS],
    pool: PagePool,
    logical_reserved_total: usize,
    generation: u64,
    next_mapping_id: u64,
}

impl Ram {
    pub(super) const fn new(pool: &'static mut FilePages) -> Self {
        Self {
            nodes: Nodes::new(),
            node_end: 0,
            first_free: 0,
            buckets: [NO_NODE; HASH_BUCKETS],
            aliases: Vec::new(),
            alias_count: 0,
            mount_limits: [None; MAX_MOUNT_LIMITS],
            pool: PagePool::new(pool),
            logical_reserved_total: 0,
            generation: 0,
            next_mapping_id: 0,
        }
    }

    fn index_insert(&mut self, index: usize) {
        let loc = &self.nodes[index].location;
        debug_assert!(loc.linked);
        let bucket = dentry_bucket(loc.parent, loc.name());
        self.nodes[index].hash_next = self.buckets[bucket];
        self.buckets[bucket] = index as u32;
    }

    #[inline]
    fn unlink_at(&mut self, index: usize, bucket: usize, previous: u32) -> Result<()> {
        let next = self.nodes[index].hash_next;
        let link = if previous == NO_NODE {
            &mut self.buckets[bucket]
        } else {
            &mut self.nodes[previous as usize].hash_next
        };
        // Never splice a chain through a cursor invalidated by an insertion.
        if *link != index as u32 {
            return Err(ENOENT);
        }
        *link = next;
        self.nodes[index].hash_next = NO_NODE;
        Ok(())
    }

    // 冲突链按原父目录与名称定位。重命名或移动节点时必须先用旧键摘链，
    // 修改位置后才能按新键插入，否则删除操作会查找错误的桶。
    fn index_remove(&mut self, index: usize) {
        let loc = &self.nodes[index].location;
        let bucket = dentry_bucket(loc.parent, loc.name());
        let target = index as u32;
        let mut cursor = self.buckets[bucket];
        let mut prev = NO_NODE;
        while cursor != NO_NODE {
            let next = self.nodes[cursor as usize].hash_next;
            if cursor == target {
                self.unlink_at(index, bucket, prev).expect("just located");
                return;
            }
            prev = cursor;
            cursor = next;
        }
    }

    fn adjust_parent_counts(&mut self, parent: u32, live_delta: i32, subdir_delta: i32) {
        if let Ok(idx) = self.index(parent) {
            self.nodes[idx].adjust_counts(live_delta, subdir_delta);
        }
    }

    fn rebuild_index(&mut self) {
        self.buckets.fill(NO_NODE);
        self.first_free = 0;
        self.alias_count = 0;
        for node in self.nodes.iter_mut(self.node_end) {
            node.hash_next = NO_NODE;
            node.live_children = 0;
            node.linked_subdirs = 0;
        }
        for index in 0..self.node_end {
            if !self.nodes[index].live {
                continue;
            }
            let parent = self.nodes[index].location.parent;
            let linked = self.nodes[index].location.linked;
            let is_dir = self.nodes[index].mode & 0xf000 == 0x4000;
            if linked {
                self.index_insert(index);
            }
            self.adjust_parent_counts(parent, 1, i32::from(linked && is_dir));
        }
        let mut alias_parents = Vec::new();
        for alias in self.aliases.iter().flatten() {
            self.alias_count += 1;
            alias_parents.push(alias.location.parent);
        }
        for parent in alias_parents {
            self.adjust_parent_counts(parent, 1, 0);
        }
    }

    fn alloc_node_slot(&mut self) -> Result<usize> {
        let mut index = self.first_free;
        while index < self.node_end && self.nodes[index].live {
            index += 1;
        }
        self.nodes.reserve(index)?;
        self.first_free = index + 1;
        self.node_end = self.node_end.max(index + 1);
        self.nodes[index].generation = self.nodes[index].generation.wrapping_add(1);
        Ok(index)
    }

    pub(super) fn node_generation(&self, inode: u32) -> Result<u32> {
        Ok(self.get(inode)?.generation)
    }

    pub(super) fn set_current_memcg(&mut self, dir: u32) -> u32 {
        core::mem::replace(&mut self.pool.current_memcg, dir)
    }

    pub(super) fn reparent_memcg(&mut self, from: u32, to: u32) {
        if from == 0 || from == to {
            return;
        }
        let Some(pos) = self.pool.memcg_pages.iter().position(|(d, _)| *d == from) else {
            return;
        };
        let (_, moved) = self.pool.memcg_pages.swap_remove(pos);
        let mut target = to;
        if target != 0 {
            if let Some((_, count)) = self.pool.memcg_pages.iter_mut().find(|(d, _)| *d == target) {
                *count += moved;
            } else if self.pool.memcg_pages.try_reserve(1).is_ok() {
                self.pool.memcg_pages.push((target, moved));
            } else {
                target = 0;
            }
        }
        for slot in &mut self.pool.slots {
            if slot.memcg == from {
                slot.memcg = target;
            }
        }
        if self.pool.current_memcg == from {
            self.pool.current_memcg = target;
        }
    }

    pub(super) fn set_loop_cache_enabled(&mut self, enabled: bool) {
        self.pool.cache_enabled = enabled;
    }

    pub(super) fn clear_memcg(&mut self) {
        for index in 0..self.pool.clean.len() {
            self.pool.discard_loop(index);
        }
        self.pool.cache_enabled = false;
        if !self.pool.memcg_pages.is_empty() {
            for slot in &mut self.pool.slots {
                slot.memcg = 0;
            }
            self.pool.memcg_pages.clear();
        }
        self.pool.current_memcg = 0;
    }

    pub(super) fn memcg_bytes(&self, dir: u32, inside: impl Fn(u32) -> bool) -> (usize, usize) {
        let mut direct = 0usize;
        let mut total = 0usize;
        for &(owner, pages) in &self.pool.memcg_pages {
            if inside(owner) {
                let bytes = pages.saturating_mul(BLOCK);
                total = total.saturating_add(bytes);
                if owner == dir {
                    direct = direct.saturating_add(bytes);
                }
            }
        }
        (direct, total)
    }

    pub(super) fn memory(&self) -> super::memory::MemoryPages {
        let used = self.pool.used;
        // The RV VM already counts loans. On LA this is the only place
        // accounting for the shared high bank. Do not count borrowed slots
        // again, or mistake the VFS slot cap for the physical RAM limit.
        let (total, free) = (RESERVED_PAGES, self.pool.reserved_free());
        #[cfg(target_arch = "loongarch64")]
        let (total, free) = {
            let (pages, available) = crate::la_user_cpu::image_pool::high_ram_pages();
            (total + pages, free + available)
        };
        super::memory::MemoryPages {
            total,
            free,
            shared: used - self.pool.disk.len() - self.pool.clean_count(),
            cached: used,
        }
    }

    pub(super) fn reset(&mut self) {
        // The suite stops the previous address space before a new case.
        // A delayed unpin from a retired VM must never affect the next case.
        self.generation = self
            .generation
            .checked_add(1)
            .expect("file suite generation");
        self.pool.reset();
        self.logical_reserved_total = 0;
        self.aliases.clear();
        self.alias_count = 0;
        self.mount_limits.fill(None);
        // Include trimmed chunks, whose vacant slots retain their generations.
        self.nodes.chunks.clear();
        self.node_end = 0;
        self.first_free = 0;
        self.buckets.fill(NO_NODE);
    }

    const fn inode(index: usize) -> u32 {
        FIRST_INODE + index as u32
    }

    fn index(&self, inode: u32) -> Result<usize> {
        let index = inode.checked_sub(FIRST_INODE).ok_or(EINVAL)? as usize;
        (index < self.node_end).then_some(index).ok_or(ENOENT)
    }

    fn get(&self, inode: u32) -> Result<&Node> {
        let node = &self.nodes[self.index(inode)?];
        node.live.then_some(node).ok_or(ENOENT)
    }

    pub(super) fn primary_entry(&self, inode: u32) -> Result<Entry> {
        self.get(inode)?;
        Ok(Entry(self.index(inode)?))
    }

    pub(super) fn entry(&self, parent: u32, name: &[u8]) -> Option<Entry> {
        self.find(ChildName::new(parent, name)).map(|hit| hit.entry)
    }

    #[inline]
    pub(super) fn find(&self, key: ChildName<'_>) -> Option<Found> {
        let ChildName {
            parent,
            name,
            bucket,
        } = key;
        let mut previous = NO_NODE;
        let mut cursor = self.buckets[bucket];
        while cursor != NO_NODE {
            let index = cursor as usize;
            let node = &self.nodes[index];
            let loc = &node.location;
            if loc.linked && loc.parent == parent && loc.name() == name {
                return Some(Found {
                    entry: Entry(index),
                    bucket,
                    previous,
                });
            }
            previous = cursor;
            cursor = node.hash_next;
        }
        if self.alias_count == 0 {
            return None;
        }
        self.aliases
            .iter()
            .position(|alias| {
                alias.as_ref().is_some_and(|alias| {
                    alias.location.linked
                        && alias.location.parent == parent
                        && alias.location.name() == name
                })
            })
            .map(|index| Found {
                entry: Entry(index + SLOTS),
                bucket,
                previous,
            })
    }

    pub(super) fn child(&self, parent: u32, name: &[u8]) -> Option<u32> {
        self.entry_inode(self.entry(parent, name)?)
    }

    pub(super) fn entry_inode(&self, Entry(index): Entry) -> Option<u32> {
        Some(if index < SLOTS {
            Self::inode(index)
        } else {
            self.aliases[index - SLOTS].as_ref()?.inode
        })
    }

    pub(super) fn children(
        &self,
        parent: u32,
        start: usize,
    ) -> impl Iterator<Item = (usize, u32, u8, &[u8])> {
        let nodes = self
            .nodes
            .iter(self.node_end)
            .enumerate()
            .skip(start)
            .map(|(index, node)| (index, Self::inode(index), node.mode, &node.location));
        let alias_slice = if self.alias_count == 0 {
            &[][..]
        } else {
            &self.aliases[..]
        };
        let aliases = alias_slice
            .iter()
            .enumerate()
            .skip(start.saturating_sub(SLOTS))
            .filter_map(|(index, alias)| {
                let alias = alias.as_ref()?;
                let mode = self.get(alias.inode).ok()?.mode;
                Some((SLOTS + index, alias.inode, mode, &alias.location))
            });
        nodes
            .chain(aliases)
            .filter(move |(_, _, _, entry)| entry.linked && entry.parent == parent)
            .map(|(index, inode, mode, entry)| (index, inode, (mode >> 12) as u8, entry.name()))
    }

    pub(super) fn add(
        &mut self,
        parent: u32,
        name: &[u8],
        mode: u16,
        now: Option<(i64, u32)>,
    ) -> Result<u32> {
        self.add_named(ChildName::new(parent, name), mode, now)
    }

    pub(super) fn add_named(
        &mut self,
        key: ChildName<'_>,
        mode: u16,
        now: Option<(i64, u32)>,
    ) -> Result<u32> {
        let ChildName {
            parent,
            name,
            bucket,
        } = key;
        // A lower parent has no RAM counters. For RAM keep its index, not a
        // reference across the potentially allocating child reservation.
        let directory = if parent >= FIRST_INODE {
            let i = self.index(parent)?;
            let node = &self.nodes[i];
            if !node.live || !node.location.linked {
                return Err(ENOENT);
            }
            Some(i)
        } else {
            None
        };
        let location = Dentry::new(parent, name)?;
        let index = self.alloc_node_slot()?;
        let mount = if let Some(i) = directory {
            let dir = &mut self.nodes[i];
            dir.adjust_counts(1, i32::from(mode & 0xf000 == 0x4000));
            if let Some(t) = now {
                dir.times[1] = t;
                dir.times[2] = t;
            }
            dir.mount
        } else {
            0
        };
        let node = &mut self.nodes[index];
        node.live = true;
        node.mount = mount;
        node.location = location;
        node.mode = mode;
        node.links = 1;
        node.times = [now.unwrap_or_default(); 3];
        node.hash_next = self.buckets[bucket];
        self.buckets[bucket] = index as u32;
        Ok(Self::inode(index))
    }

    #[cfg(any(test, feature = "ltp-job-groups"))]
    pub(super) fn stamp_scratch(&mut self, inode: u32, root: u32, generation: u32) {
        if self.in_subtree(root, inode)
            && self.node_generation(root) == Ok(generation)
            && let Ok(index) = self.index(inode)
        {
            self.nodes[index].scratch_origin = Some((root, generation));
        }
    }
    #[cfg(any(test, feature = "ltp-job-groups"))]
    pub(super) fn owned_scratch(&self, inode: u32, root: u32, generation: u32) -> bool {
        self.get(inode).is_ok_and(|n| {
            n.scratch_origin == Some((root, generation))
                && n.links == 1
                && n.mappings == 0
                && n.fs_flags == 0
        })
    }

    pub(super) fn initialize_owner(&mut self, inode: u32, uid: u32, gid: u32) {
        let index = self.index(inode).expect("fresh RAM inode");
        let node = &mut self.nodes[index];
        node.uid = uid;
        node.gid = gid;
    }

    pub(super) fn add_tmpfile(
        &mut self,
        parent: u32,
        mode: u16,
        linkable: bool,
        now: Option<(i64, u32)>,
    ) -> Result<u32> {
        self.check_parent(parent)?;
        let mut location = Dentry::new(parent, b"#tmpfile")?;
        location.linked = false;
        let mount = self.mount_root(parent);
        let index = self.alloc_node_slot()?;
        let node = &mut self.nodes[index];
        node.live = true;
        node.linkable = linkable;
        node.mount = mount;
        node.location = location;
        node.mode = 0o100000 | (mode & 0o7777);
        node.links = 0;
        node.times = [now.unwrap_or_default(); 3];
        self.adjust_parent_counts(parent, 1, 0);
        Ok(Self::inode(index))
    }

    pub(super) fn add_memfd(
        &mut self,
        name: &[u8],
        mode: u16,
        seals: u32,
        now: Option<(i64, u32)>,
    ) -> Result<u32> {
        let mut location = Dentry::new(super::ext4::ROOT, name)?;
        location.linked = false;
        let index = self.alloc_node_slot()?;
        let node = &mut self.nodes[index];
        node.live = true;
        node.linkable = false;
        node.is_memfd = true;
        node.seals = seals;
        node.mount = 0;
        node.location = location;
        node.mode = 0o100000 | (mode & 0o7777);
        node.links = 0;
        node.times = [now.unwrap_or_default(); 3];
        Ok(Self::inode(index))
    }

    pub(super) fn seals(&self, inode: u32) -> Result<u32> {
        let node = self.get(inode)?;
        if !node.is_memfd {
            return Err(EINVAL);
        }
        Ok(node.seals)
    }

    pub(super) fn add_seals(&mut self, inode: u32, seals: u32) -> Result<()> {
        let index = self.index(inode)?;
        let node = &mut self.nodes[index];
        if !node.live {
            return Err(ENOENT);
        }
        if !node.is_memfd || seals & !F_SEAL_ALL != 0 {
            return Err(EINVAL);
        }
        if node.seals & F_SEAL_SEAL != 0 {
            return Err(EPERM);
        }
        if seals & F_SEAL_WRITE != 0
            && node.seals & F_SEAL_WRITE == 0
            && node.writable_mappings != 0
        {
            return Err(EBUSY);
        }
        node.seals |= seals;
        Ok(())
    }

    pub(super) fn has_write_seal(&self, inode: u32) -> bool {
        self.get(inode)
            .is_ok_and(|node| node.seals & (F_SEAL_WRITE | F_SEAL_FUTURE_WRITE) != 0)
    }

    pub(super) fn fs_flags(&self, inode: u32) -> Result<u32> {
        Ok(self.get(inode)?.fs_flags)
    }

    pub(super) fn set_fs_flags(
        &mut self,
        inode: u32,
        flags: u32,
        now: Option<(i64, u32)>,
    ) -> Result<()> {
        if flags & !FS_SUPPORTED_FL != 0 {
            return Err(EOPNOTSUPP);
        }
        self.get(inode)?;
        let index = self.index(inode)?;
        let node = &mut self.nodes[index];
        node.fs_flags = flags;
        if let Some(now) = now {
            node.times[2] = now;
        }
        Ok(())
    }

    pub(super) fn is_immutable(&self, inode: u32) -> bool {
        self.get(inode)
            .is_ok_and(|node| node.fs_flags & FS_IMMUTABLE_FL != 0)
    }

    pub(super) fn is_append(&self, inode: u32) -> bool {
        self.get(inode)
            .is_ok_and(|node| node.fs_flags & FS_APPEND_FL != 0)
    }

    pub(super) fn mount_root(&self, inode: u32) -> u32 {
        self.get(inode).map_or(0, |node| node.mount)
    }

    pub(super) fn add_device(
        &mut self,
        parent: u32,
        name: &[u8],
        mode: u16,
        rdev: u32,
        now: Option<(i64, u32)>,
    ) -> Result<u32> {
        let inode = self.add(parent, name, mode, now)?;
        let index = self.index(inode)?;
        self.nodes[index].rdev = rdev;
        Ok(inode)
    }

    pub(super) fn add_mount(&mut self, mode: u16, now: Option<(i64, u32)>) -> Result<u32> {
        // A mount root has an inode but no name in the underlying namespace.
        let inode = self.add(0, b"", 0o040000 | mode, now)?;
        let index = self.index(inode)?;
        self.nodes[index].mount = inode;
        Ok(inode)
    }

    pub(super) fn set_mount_limit(&mut self, root: u32, max_blocks: usize) -> Result<()> {
        if let Some(entry) = self
            .mount_limits
            .iter_mut()
            .flatten()
            .find(|entry| entry.root == root)
        {
            entry.max_blocks = max_blocks;
            return Ok(());
        }
        let slot = self
            .mount_limits
            .iter_mut()
            .find(|slot| slot.is_none())
            .ok_or(ENOSPC)?;
        *slot = Some(MountLimit { root, max_blocks });
        Ok(())
    }

    fn mount_limit(&self, root: u32) -> Option<usize> {
        if root == 0 {
            return None;
        }
        self.mount_limits
            .iter()
            .flatten()
            .find(|entry| entry.root == root)
            .map(|entry| entry.max_blocks)
    }

    fn mount_blocks(&self, root: u32) -> usize {
        self.nodes
            .iter(self.node_end)
            .filter(|node| node.live && node.mount == root)
            .map(|node| node.pages.len())
            .sum()
    }

    fn check_mount_quota(&self, mount: u32, needed_pages: usize) -> Result<()> {
        if needed_pages == 0 {
            return Ok(());
        }
        if let Some(max_blocks) = self.mount_limit(mount)
            && self.mount_blocks(mount).saturating_add(needed_pages) > max_blocks
        {
            return Err(ENOSPC);
        }
        Ok(())
    }

    #[allow(dead_code)]
    pub(super) fn is_ancestor(&self, ancestor: u32, mut node: u32) -> bool {
        if ancestor == node {
            return true;
        }
        while node >= FIRST_INODE {
            let Ok(parent) = self.parent(node) else {
                return false;
            };
            if parent == ancestor {
                return true;
            }
            if parent == 0 || parent == node {
                return false;
            }
            node = parent;
        }
        false
    }

    pub(super) fn has_noatime(&self, inode: u32) -> bool {
        let Ok(index) = self.index(inode) else {
            return true;
        };
        let node = &self.nodes[index];
        !node.live || node.fs_flags & FS_NOATIME_FL != 0
    }

    pub(super) fn accessed(&mut self, inode: u32, now: (i64, u32), relative: bool) {
        let Ok(index) = self.index(inode) else {
            return;
        };
        let node = &mut self.nodes[index];
        if !node.live || node.fs_flags & FS_NOATIME_FL != 0 {
            return;
        }
        let [atime, mtime, ctime] = node.times;
        if !relative || atime <= mtime || atime <= ctime || now.0.saturating_sub(atime.0) >= 86400 {
            node.times[0] = now;
        }
    }

    pub(super) fn touch_times(
        &mut self,
        inode: u32,
        mtime: bool,
        ctime: bool,
        now: Option<(i64, u32)>,
    ) {
        let Some(now) = now else {
            return;
        };
        let Ok(index) = self.index(inode) else {
            return;
        };
        let node = &mut self.nodes[index];
        if !node.live {
            return;
        }
        if mtime {
            node.times[1] = now;
        }
        if ctime {
            node.times[2] = now;
        }
    }

    #[allow(dead_code)]
    pub(super) fn copy_metadata(&mut self, dst: u32, meta: Metadata) -> Result<()> {
        let index = self.index(dst)?;
        let node = &mut self.nodes[index];
        if !node.live {
            return Err(ENOENT);
        }
        node.mode = (node.mode & !0o7777) | (meta.mode & 0o7777);
        node.uid = meta.uid;
        node.gid = meta.gid;
        node.rdev = meta.rdev;
        node.times = [meta.atime, meta.mtime, meta.ctime];
        Ok(())
    }

    #[allow(dead_code)]
    pub(super) fn copy_xattrs(&mut self, src: u32, dst: u32) -> Result<()> {
        let src_index = self.index(src)?;
        let dst_index = self.index(dst)?;
        if src_index == dst_index {
            return Ok(());
        }
        if !self.nodes[src_index].live || !self.nodes[dst_index].live {
            return Err(ENOENT);
        }
        let mut cloned = Vec::new();
        for entry in &self.nodes[src_index].xattrs {
            if entry.name.starts_with(b"trusted.overlay.") {
                continue;
            }
            let mut name = Vec::new();
            name.try_reserve_exact(entry.name.len())
                .map_err(|_| ENOSPC)?;
            name.extend_from_slice(&entry.name);
            let mut value = Vec::new();
            value
                .try_reserve_exact(entry.value.len())
                .map_err(|_| ENOSPC)?;
            value.extend_from_slice(&entry.value);
            cloned.try_reserve(1).map_err(|_| ENOSPC)?;
            cloned.push(XattrEntry { name, value });
        }
        let dst_xattrs = &mut self.nodes[dst_index].xattrs;
        dst_xattrs.try_reserve(cloned.len()).map_err(|_| ENOSPC)?;
        for entry in cloned {
            if let Some(existing) = dst_xattrs.iter_mut().find(|e| e.name == entry.name) {
                existing.value = entry.value;
            } else {
                dst_xattrs.push(entry);
            }
        }
        Ok(())
    }

    #[allow(dead_code)]
    pub(super) fn set_raw_xattr(&mut self, inode: u32, name: &[u8], value: &[u8]) -> Result<()> {
        self.get(inode)?;
        let index = self.index(inode)?;
        let node = &mut self.nodes[index];
        if let Some(existing) = node.xattrs.iter_mut().find(|entry| entry.name == name) {
            let mut buf = Vec::new();
            buf.try_reserve_exact(value.len()).map_err(|_| ENOSPC)?;
            buf.extend_from_slice(value);
            existing.value = buf;
            return Ok(());
        }
        let mut key = Vec::new();
        key.try_reserve_exact(name.len()).map_err(|_| ENOSPC)?;
        key.extend_from_slice(name);
        let mut buf = Vec::new();
        buf.try_reserve_exact(value.len()).map_err(|_| ENOSPC)?;
        buf.extend_from_slice(value);
        node.xattrs.try_reserve(1).map_err(|_| ENOSPC)?;
        node.xattrs.push(XattrEntry {
            name: key,
            value: buf,
        });
        Ok(())
    }

    #[allow(dead_code)]
    pub(super) fn get_raw_xattr(&self, inode: u32, name: &[u8]) -> Option<&[u8]> {
        let node = self.get(inode).ok()?;
        node.xattrs
            .iter()
            .find(|entry| entry.name == name)
            .map(|entry| entry.value.as_slice())
    }

    #[allow(dead_code)]
    pub(super) fn remove_raw_xattr(&mut self, inode: u32, name: &[u8]) -> bool {
        let Ok(index) = self.index(inode) else {
            return false;
        };
        let node = &mut self.nodes[index];
        if !node.live {
            return false;
        }
        let Some(pos) = node.xattrs.iter().position(|entry| entry.name == name) else {
            return false;
        };
        node.xattrs.remove(pos);
        true
    }

    #[allow(dead_code)]
    pub(super) fn add_whiteout(
        &mut self,
        parent: u32,
        name: &[u8],
        now: Option<(i64, u32)>,
    ) -> Result<u32> {
        self.add_device(parent, name, 0o020000, 0, now)
    }

    #[allow(dead_code)]
    pub(super) fn is_whiteout(&self, inode: u32) -> bool {
        self.get(inode)
            .is_ok_and(|node| node.mode & 0o170000 == 0o020000 && node.rdev == 0)
    }

    pub(super) fn mount_has_mappings(&self, root: u32, write_only: bool) -> bool {
        self.nodes.iter(self.node_end).any(|node| {
            node.mount == root
                && if write_only {
                    node.writable_mappings != 0
                } else {
                    node.mappings != 0
                        || node
                            .pages
                            .iter()
                            .any(|page| self.pool.slots[page.slot as usize].pins != 0)
                }
        })
    }

    pub(super) fn remove_mount(&mut self, root: u32) {
        // Clear slots in place to preserve other mounts' dentry indices.
        for alias in &mut self.aliases {
            if alias
                .as_ref()
                .is_some_and(|alias| self.nodes[(alias.inode - FIRST_INODE) as usize].mount == root)
            {
                *alias = None;
            }
        }
        for node in self.nodes.iter_mut(self.node_end) {
            if node.mount == root {
                self.logical_reserved_total = self
                    .logical_reserved_total
                    .saturating_sub(node.logical_reserved_pages);
                for page in &node.pages {
                    self.pool.free(page.slot);
                }
                *node = Node::EMPTY;
            }
        }
        for slot in &mut self.mount_limits {
            if slot.is_some_and(|entry| entry.root == root) {
                *slot = None;
            }
        }
        self.trim_nodes();
        self.rebuild_index();
    }

    pub(super) fn alloc_pipe_page(&mut self) -> Result<u32> {
        match self.pool.allocate_kind(false, Owner::Pipe) {
            Err(ENOSPC) if self.pool.pipe_used != u16::MAX => {
                let index = self.pool.pipe_used.trailing_ones() as usize;
                self.pool.pipe_used |= 1 << index;
                Ok((PAGE_COUNT + index) as u32)
            }
            other => other,
        }
    }

    pub(super) fn free_pipe_page(&mut self, slot: u32) {
        if let Some(index) = (slot as usize).checked_sub(PAGE_COUNT) {
            debug_assert_ne!(self.pool.pipe_used & (1 << index), 0);
            self.pool.pipe_used &= !(1 << index);
        } else {
            self.pool.free(slot);
        }
    }

    pub(super) fn edit_pipe_page<T>(&self, slot: u32, f: impl FnOnce(&mut [u8; BLOCK]) -> T) -> T {
        if let Some(index) = (slot as usize).checked_sub(PAGE_COUNT) {
            debug_assert_ne!(self.pool.pipe_used & (1 << index), 0);
            // SAFETY: just like FilePages::edit, the VFS serializes queue
            // access. The page belongs to one live queue, is never mapped,
            // and only bytes covered by the committed count can be read.
            let page = self.pool.backing.pipe_reserve[index].0.get();
            unsafe { f(&mut *page) }
        } else {
            self.pool.edit(slot, f)
        }
    }

    pub(super) fn pipe_available_pages(&self) -> usize {
        self.pool.available()
    }

    pub(super) fn mount_usage(&self, root: u32) -> super::ext4::SpaceUsage {
        let mut blocks = 0;
        let mut inodes = 0;
        for node in self
            .nodes
            .iter(self.node_end)
            .filter(|node| node.mount == root)
        {
            blocks += node.pages.len() as u64;
            inodes += 1;
        }
        let mut free_blocks = self.pool.available() as u64;
        let total_blocks = if let Some(max_blocks) = self.mount_limit(root) {
            let max_blocks = max_blocks as u64;
            free_blocks = free_blocks.min(max_blocks.saturating_sub(blocks));
            max_blocks
        } else {
            blocks + free_blocks
        };
        let used = self
            .nodes
            .iter(self.node_end)
            .filter(|node| node.live)
            .count();
        let free_inodes = (SLOTS - used) as u64;
        super::ext4::SpaceUsage {
            blocks: total_blocks,
            free_blocks,
            available_blocks: free_blocks,
            inodes: inodes + free_inodes,
            free_inodes,
            fsid: u64::from(root),
        }
    }

    // 硬链接新增一个可独立删除的名字。别名仍指向同一个 inode，
    // 文件大小、数据页和链接数随节点共享，不随目录项复制。
    pub(super) fn link(
        &mut self,
        inode: u32,
        parent: u32,
        name: &[u8],
        now: Option<(i64, u32)>,
    ) -> Result<()> {
        self.check_parent(parent)?;
        let (links, linkable) = {
            let node = self.get(inode)?;
            if node.fs_flags & (FS_IMMUTABLE_FL | FS_APPEND_FL) != 0 {
                return Err(EPERM);
            }
            (node.links, node.linkable)
        };
        if links == 0 {
            if !linkable {
                return Err(ENOENT);
            }
            let location = Dentry::new(parent, name)?;
            let idx = self.index(inode)?;
            let old_parent = self.nodes[idx].location.parent;
            let is_dir = self.nodes[idx].mode & 0xf000 == 0x4000;
            if old_parent != parent {
                self.adjust_parent_counts(old_parent, -1, 0);
                self.adjust_parent_counts(parent, 1, i32::from(is_dir));
            } else if is_dir {
                self.adjust_parent_counts(parent, 0, 1);
            }
            let node = &mut self.nodes[idx];
            node.location = location;
            node.links = 1;
            node.linkable = false;
            if let Some(now) = now {
                node.times[2] = now;
            }
            self.index_insert(idx);
            return Ok(());
        }
        let links = links.checked_add(1).ok_or(-31isize)?; // EMLINK
        let alias = Alias {
            inode,
            location: Dentry::new(parent, name)?,
        };
        let idx = self.index(inode)?;
        if let Some(slot) = self.aliases.iter_mut().find(|slot| slot.is_none()) {
            *slot = Some(alias);
        } else {
            self.aliases.try_reserve(1).map_err(|_| ENOSPC)?;
            self.aliases.push(Some(alias));
        }
        self.alias_count += 1;
        self.adjust_parent_counts(parent, 1, 0);
        let node = &mut self.nodes[idx];
        node.links = links;
        if let Some(now) = now {
            node.times[2] = now;
        }
        Ok(())
    }

    #[cfg(any(test, feature = "ltp-job-groups"))]
    pub(super) fn in_subtree(&self, root: u32, mut inode: u32) -> bool {
        for _ in 0..SLOTS {
            if root == inode {
                return true;
            }
            if inode < FIRST_INODE {
                return false;
            }
            let Ok(p) = self.parent(inode) else {
                return false;
            };
            if p == inode {
                return false;
            }
            inode = p;
        }
        false
    }

    pub(super) fn parent(&self, inode: u32) -> Result<u32> {
        Ok(self.get(inode)?.location.parent)
    }

    fn check_parent(&self, inode: u32) -> Result<()> {
        if inode >= FIRST_INODE && !self.get(inode)?.location.linked {
            return Err(ENOENT);
        }
        Ok(())
    }

    pub(super) fn rename(
        &mut self,
        entry: Entry,
        parent: u32,
        name: &[u8],
        replaced: Option<Entry>,
    ) -> Result<()> {
        self.check_parent(parent)?;
        let location = Dentry::new(parent, name)?;
        if let Some(target) = replaced {
            self.detach(target)?;
        }
        let Entry(idx) = entry;
        if idx < SLOTS {
            let old_linked = self.nodes[idx].location.linked;
            let old_parent = self.nodes[idx].location.parent;
            let is_dir = self.nodes[idx].mode & 0xf000 == 0x4000;
            if old_linked {
                self.index_remove(idx);
            }
            if old_parent != parent {
                self.adjust_parent_counts(old_parent, -1, -i32::from(old_linked && is_dir));
                self.adjust_parent_counts(parent, 1, i32::from(is_dir));
            } else if !old_linked && is_dir {
                self.adjust_parent_counts(parent, 0, 1);
            }
            self.nodes[idx].location = location;
            self.index_insert(idx);
        } else {
            let old_parent = self.aliases[idx - SLOTS]
                .as_ref()
                .expect("live alias")
                .location
                .parent;
            if old_parent != parent {
                self.adjust_parent_counts(old_parent, -1, 0);
                self.adjust_parent_counts(parent, 1, 0);
            }
            self.aliases[idx - SLOTS]
                .as_mut()
                .expect("live alias")
                .location = location;
        }
        Ok(())
    }

    pub(super) fn check_rename_parent(&self, inode: u32, mut parent: u32) -> Result<()> {
        while parent >= FIRST_INODE {
            if parent == inode {
                return Err(EINVAL);
            }
            parent = self.parent(parent)?;
        }
        Ok(())
    }

    pub(super) fn exchange(&mut self, source: Entry, target: Entry) {
        if source == target {
            return;
        }
        let Entry(s_idx) = source;
        let Entry(t_idx) = target;
        let s_dir = s_idx < SLOTS && self.nodes[s_idx].mode & 0xf000 == 0x4000;
        let t_dir = t_idx < SLOTS && self.nodes[t_idx].mode & 0xf000 == 0x4000;
        let (src_parent, _, src_linked) = self.entry_location(source);
        let (dst_parent, _, dst_linked) = self.entry_location(target);
        if s_idx < SLOTS && src_linked {
            self.index_remove(s_idx);
        }
        if t_idx < SLOTS && dst_linked {
            self.index_remove(t_idx);
        }
        if src_parent != dst_parent {
            self.adjust_parent_counts(src_parent, -1, -i32::from(src_linked && s_dir));
            self.adjust_parent_counts(dst_parent, 1, i32::from(dst_linked && s_dir));
            self.adjust_parent_counts(dst_parent, -1, -i32::from(dst_linked && t_dir));
            self.adjust_parent_counts(src_parent, 1, i32::from(src_linked && t_dir));
        }
        let src = core::mem::replace(self.entry_mut(source), Dentry::EMPTY);
        let dst = core::mem::replace(self.entry_mut(target), src);
        *self.entry_mut(source) = dst;
        if s_idx < SLOTS && dst_linked {
            self.index_insert(s_idx);
        }
        if t_idx < SLOTS && src_linked {
            self.index_insert(t_idx);
        }
    }

    pub(super) fn entry_location(&self, Entry(index): Entry) -> (u32, &[u8], bool) {
        let location = if index < SLOTS {
            &self.nodes[index].location
        } else {
            &self.aliases[index - SLOTS]
                .as_ref()
                .expect("held alias")
                .location
        };
        (location.parent, location.name(), location.linked)
    }

    pub(super) fn entry_name(&self, inode: u32) -> Result<(&[u8], bool)> {
        let location = &self.get(inode)?.location;
        Ok((location.name(), location.linked))
    }

    pub(super) fn linked_name(&self, inode: u32) -> Result<&[u8]> {
        let (name, linked) = self.entry_name(inode)?;
        linked.then_some(name).ok_or(ENOENT)
    }

    fn entry_mut(&mut self, Entry(index): Entry) -> &mut Dentry {
        if index < SLOTS {
            &mut self.nodes[index].location
        } else {
            &mut self.aliases[index - SLOTS]
                .as_mut()
                .expect("live alias")
                .location
        }
    }

    pub(super) fn detach(&mut self, entry: Entry) -> Result<()> {
        self.detach_inner(entry, None)
    }

    pub(super) fn detach_found(&mut self, found: Found) -> Result<()> {
        self.detach_inner(found.entry, Some(found))
    }

    // 普通目录项占用节点位置，额外硬链接位于别名表。先确定两者共同指向的
    // inode，再撤下指定名字。这里只减少链接数，打开文件和映射仍可能存活。
    #[inline]
    fn detach_inner(&mut self, entry: Entry, found: Option<Found>) -> Result<()> {
        let Entry(index) = entry;
        let inode = if index < SLOTS {
            Self::inode(index)
        } else {
            self.aliases[index - SLOTS]
                .as_ref()
                .expect("live alias")
                .inode
        };
        if index < SLOTS {
            if !self.nodes[index].location.linked {
                return Err(ENOENT);
            }
            if let Some(hit) = found {
                self.unlink_at(index, hit.bucket, hit.previous)?;
            } else {
                self.index_remove(index);
            }
            let parent = self.nodes[index].location.parent;
            let is_dir = self.nodes[index].mode & 0xf000 == 0x4000;
            self.nodes[index].location.linked = false;
            if is_dir {
                self.adjust_parent_counts(parent, 0, -1);
            }
        } else {
            let location = self.entry_mut(entry);
            if !location.linked {
                return Err(ENOENT);
            }
            location.linked = false;
        }
        let index = self.index(inode)?;
        self.nodes[index].links -= 1;
        Ok(())
    }

    pub(super) fn collect_alias(&mut self, Entry(index): Entry) -> Option<u32> {
        let slot = self.aliases.get_mut(index.checked_sub(SLOTS)?)?;
        let entry = &slot.as_ref()?.location;
        if entry.linked {
            return None;
        }
        let parent = entry.parent;
        *slot = None;
        self.alias_count -= 1;
        self.adjust_parent_counts(parent, -1, 0);
        Some(parent)
    }

    // Unlink only needs the live owner for the sticky bit. Do not materialize
    // stat data or walk the inode table separately for each flag.
    pub(super) fn removable_regular(&self, entry: Entry) -> Option<(u32, u32)> {
        let inode = self.entry_inode(entry)?;
        let node = self.get(inode).ok()?;
        (node.mode & 0xf000 == 0x8000 && node.fs_flags & (FS_IMMUTABLE_FL | FS_APPEND_FL) == 0)
            .then_some((inode, node.uid))
    }

    pub(super) fn linked_regular(&self, inode: u32) -> bool {
        self.get(inode)
            .is_ok_and(|node| node.links != 0 && node.mode & 0xf000 == 0x8000)
    }

    pub(super) fn unlinked(&self, inode: u32) -> bool {
        self.get(inode).is_ok_and(|node| node.links == 0)
    }

    pub(super) fn is_directory(&self, inode: u32) -> bool {
        self.get(inode)
            .is_ok_and(|node| node.mode & 0xf000 == 0x4000)
    }

    #[inline]
    pub(super) fn collect(&mut self, inode: u32) -> Option<u32> {
        let index = self.index(inode).ok()?;
        let node = &mut self.nodes[index];
        if !node.live
            || node.links != 0
            || node.live_children != 0
            || node.mappings != 0
            || node
                .pages
                .iter()
                .any(|page| self.pool.slots[page.slot as usize].pins != 0)
        {
            return None;
        }
        let parent = node.location.parent;
        let next_gen = node.generation;
        self.logical_reserved_total = self
            .logical_reserved_total
            .saturating_sub(node.logical_reserved_pages);
        for page in &node.pages {
            self.pool.free(page.slot);
        }
        // 回收时只保留槽位代数。一次构造空槽，避免先写零代数再覆盖。
        *node = Node {
            generation: next_gen,
            ..Node::EMPTY
        };
        self.first_free = self.first_free.min(index);
        self.adjust_parent_counts(parent, -1, 0);
        if index + 1 == self.node_end {
            self.trim_nodes();
        }
        Some(parent)
    }

    // 只收缩扫描范围。内部空位留给以后复用，压紧节点会改变已有 inode
    // 对应的下标，使打开对象与目录索引指向错误的文件。
    fn trim_nodes(&mut self) {
        while self.node_end != 0 && !self.nodes[self.node_end - 1].live {
            self.node_end -= 1;
        }
    }

    pub(super) fn metadata(&self, inode: u32) -> Result<Metadata> {
        let node = self.get(inode)?;
        let is_dir = node.mode & 0xf000 == 0x4000;
        let links = if is_dir && node.location.linked {
            // The shared on-disk metadata ABI has 16-bit links. Keep
            // the exact count internally even if reporting must saturate.
            u16::try_from(2 + node.linked_subdirs).unwrap_or(u16::MAX)
        } else {
            node.links
        };
        Ok(Metadata {
            inode,
            mode: node.mode,
            size: node.size as u64,
            uid: node.uid,
            gid: node.gid,
            rdev: node.rdev,
            links,
            blocks: (node.pages.len() + node.logical_reserved_pages) as u64 * (BLOCK as u64 / 512),
            atime: node.times[0],
            mtime: node.times[1],
            ctime: node.times[2],
        })
    }

    pub(super) fn chmod(&mut self, inode: u32, mode: u16, now: Option<(i64, u32)>) -> Result<()> {
        self.get(inode)?;
        let index = self.index(inode)?;
        let node = &mut self.nodes[index];
        if node.fs_flags & (FS_IMMUTABLE_FL | FS_APPEND_FL) != 0 {
            return Err(EPERM);
        }
        if node.seals & F_SEAL_EXEC != 0 && ((mode ^ node.mode) & 0o111 != 0) {
            return Err(EPERM);
        }
        node.mode = (node.mode & !0o7777) | (mode & 0o7777);
        if let Some(now) = now {
            node.times[2] = now;
        }
        Ok(())
    }

    pub(super) fn chown(
        &mut self,
        inode: u32,
        uid: u32,
        gid: u32,
        now: Option<(i64, u32)>,
    ) -> Result<()> {
        self.get(inode)?;
        let index = self.index(inode)?;
        let node = &mut self.nodes[index];
        if node.fs_flags & (FS_IMMUTABLE_FL | FS_APPEND_FL) != 0 {
            return Err(EPERM);
        }
        if uid != u32::MAX {
            node.uid = uid;
        }
        if gid != u32::MAX {
            node.gid = gid;
        }
        if node.mode & 0xf000 != 0x4000 {
            node.mode &= !0o4000;
            if node.mode & 0o010 != 0 {
                node.mode &= !0o2000;
            }
        }
        if let Some(now) = now {
            node.times[2] = now;
        }
        Ok(())
    }

    pub(super) fn set_times(
        &mut self,
        inode: u32,
        updates: [Option<(i64, u32)>; 2],
        changed: (i64, u32),
    ) -> Result<()> {
        self.get(inode)?;
        let index = self.index(inode)?;
        let node = &mut self.nodes[index];
        if node.fs_flags & (FS_IMMUTABLE_FL | FS_APPEND_FL) != 0 {
            return Err(EPERM);
        }
        let times = &mut node.times;
        for (time, update) in times.iter_mut().zip(updates) {
            if let Some(value) = update {
                *time = value;
            }
        }
        times[2] = changed;
        Ok(())
    }

    pub(super) fn regular_size(&self, inode: u32) -> Result<u64> {
        let node = self.get(inode)?;
        if node.mode & 0xf000 == 0x4000 {
            return Err(super::EISDIR);
        }
        Ok(node.size as u64)
    }

    pub(super) fn seek_info(&self, inode: u32) -> Result<(bool, u64)> {
        let node = self.get(inode)?;
        Ok((node.mode & 0xf000 == 0x4000, node.size as u64))
    }

    pub(super) fn write_preflight(
        &self,
        inode: u32,
        offset: u64,
        len: usize,
        append: bool,
    ) -> Result<u64> {
        let node = self.get(inode)?;
        if node.mode & 0xf000 == 0x4000 {
            return Err(super::EISDIR);
        }
        let position = if append { node.size as u64 } else { offset };
        if node.fs_flags & FS_IMMUTABLE_FL != 0
            || node.seals & (F_SEAL_WRITE | F_SEAL_FUTURE_WRITE) != 0
        {
            return Err(EPERM);
        }
        if len != 0 && node.seals & F_SEAL_GROW != 0 {
            let end = position.checked_add(len as u64).ok_or(EFBIG)?;
            if end > node.size as u64 {
                return Err(EPERM);
            }
        }
        Ok(position)
    }

    pub(super) fn read(&self, inode: u32, offset: u64, output: &mut [u8]) -> Result<usize> {
        let node = self.get(inode)?;
        let offset = usize::try_from(offset).map_err(|_| EINVAL)?;
        let len = output.len().min(node.size.saturating_sub(offset));
        if len == 0 {
            return Ok(0);
        }
        Self::read_pages(&self.pool, node, offset, &mut output[..len]);
        Ok(len)
    }

    // The caller clips the range at EOF. A missing page reads as zero even
    // when the destination already contains data.
    fn read_pages(pool: &PagePool, node: &Node, offset: usize, output: &mut [u8]) {
        let len = output.len();
        let within = offset % BLOCK;
        if len <= BLOCK - within {
            if let Some(slot) = node.page(offset / BLOCK) {
                pool.edit(slot, |data| {
                    output.copy_from_slice(&data[within..within + len])
                });
            } else {
                output.fill(0);
            }
            return;
        }
        let mut done = 0;
        let mut hint = offset / BLOCK;
        while done < len {
            let position = offset + done;
            let within = position % BLOCK;
            let count = (BLOCK - within).min(len - done);
            let bytes = &mut output[done..done + count];
            if let Some(slot) = node.page_with_hint(position / BLOCK, &mut hint) {
                pool.edit(slot, |data| {
                    bytes.copy_from_slice(&data[within..within + count])
                });
            } else {
                bytes.fill(0);
            }
            done += count;
        }
    }

    /// Copy directly between distinct RAM inodes. None leaves the request
    /// untouched for the buffered path, including its per-page grow-seal
    /// checks and accounting for logically reserved sparse images.
    pub(super) fn try_copy_range(
        &mut self,
        source: u32,
        read: u64,
        target: u32,
        write: u64,
        len: usize,
    ) -> Result<Option<usize>> {
        let dst = self.get(target)?;
        if source == target || dst.logical_reserved_pages != 0 || dst.seals & F_SEAL_GROW != 0 {
            return Ok(None);
        }
        let read = usize::try_from(read).map_err(|_| EINVAL)?;
        let len = len.min(self.get(source)?.size.saturating_sub(read));
        if len == 0 {
            return Ok(Some(0));
        }
        self.write_preflight(target, write, len, false)?;
        let write = usize::try_from(write).map_err(|_| EFBIG)?;
        if len > MAX_FILE_SIZE.saturating_sub(write) {
            return Err(EFBIG);
        }

        // No other writer can run during this borrow. Charge only new pages,
        // so an overwrite still succeeds on a full mount.
        // A dense prefix through the last page cannot require allocation.
        let last = (write + len - 1) / BLOCK;
        let mut quota = self
            .mount_limit(dst.mount)
            .filter(|_| dst.pages.get(last).is_none_or(|page| page.logical != last))
            .map(|limit| limit.saturating_sub(self.mount_blocks(dst.mount)))
            .unwrap_or(usize::MAX);
        self.pool.invalidate_backing(target, None);
        let [src, dst] = self.nodes.pair(self.index(source)?, self.index(target)?)?;
        let mut done = 0;
        while done < len {
            let pos = write + done;
            let logical = pos / BLOCK;
            let within = pos % BLOCK;
            let count = (BLOCK - within).min(len - done);
            let before = dst.pages.len();
            let page = if quota == 0 && dst.page(logical).is_none() {
                Err(ENOSPC)
            } else {
                dst.ensure_page(&mut self.pool, logical, count != BLOCK)
            };
            let index = match page {
                Ok(index) => index,
                Err(_) if done != 0 => break,
                Err(error) => return Err(error),
            };
            quota -= dst.pages.len() - before;
            if done == 0 {
                dst.zero_growth_gap(&self.pool, write);
            }
            // Live RAM inodes own disjoint slots. Fill the destination in
            // place to keep existing shared mappings coherent, never alias
            // the source page or publish uninitialized bytes.
            let page = &mut dst.pages[index];
            self.pool.edit(page.slot, |data| {
                Self::read_pages(
                    &self.pool,
                    src,
                    read + done,
                    &mut data[within..within + count],
                );
            });
            page.initialized = true;
            done += count;
        }
        dst.size = dst.size.max(write + done);
        Ok(Some(done))
    }

    /// Copy an unmapped file directly to userspace. A mapped file may alias
    /// the destination, so the caller must use its staging buffer for it.
    pub(super) fn read_user<U: super::User>(
        &self,
        inode: u32,
        offset: u64,
        address: usize,
        len: usize,
    ) -> Result<Option<usize>> {
        let node = self.get(inode)?;
        if node.mappings != 0 {
            return Ok(None);
        }
        let offset = usize::try_from(offset).map_err(|_| EINVAL)?;
        let len = len.min(node.size.saturating_sub(offset));
        if len == 0 {
            return Ok(Some(0));
        }
        let within = offset % BLOCK;
        if len <= BLOCK - within
            && len <= BLOCK - address % BLOCK
            && address.checked_add(len).is_some()
        {
            if let Some(slot) = node.page(offset / BLOCK) {
                self.pool
                    .edit(slot, |page| U::store(address, &page[within..within + len]))?;
            } else {
                U::zero_user(address, len)?;
            }
            return Ok(Some(len));
        }
        let mut done = 0;
        let mut hint = offset / BLOCK;
        while done < len {
            let position = offset + done;
            let within = position % BLOCK;
            let start = done;
            let end = done + (BLOCK - within).min(len - done);
            let status = if let Some(slot) = node.page_with_hint(position / BLOCK, &mut hint) {
                self.pool.edit(slot, |page| -> Result<()> {
                    while done < end {
                        let dst = address.checked_add(done).ok_or(super::EFAULT)?;
                        let count = (end - done).min(BLOCK - dst % BLOCK);
                        let page_start = within + (done - start);
                        U::store(dst, &page[page_start..page_start + count])?;
                        done += count;
                    }
                    Ok(())
                })
            } else {
                let mut result = Ok(());
                while done < end {
                    let dst = match address.checked_add(done) {
                        Some(dst) => dst,
                        None => {
                            result = Err(super::EFAULT);
                            break;
                        }
                    };
                    let count = (end - done).min(BLOCK - dst % BLOCK);
                    if let Err(error) = U::zero_user(dst, count) {
                        result = Err(error);
                        break;
                    }
                    done += count;
                }
                result
            };
            if let Err(error) = status {
                if done == 0 {
                    return Err(error);
                }
                break;
            }
        }
        Ok(Some(done))
    }
}

/// Pre-validated immutable metadata for a regular RAM node during a single
/// non-blocking resident/inline syscall batch.
#[cfg(any(target_arch = "riscv64", target_arch = "loongarch64", test))]
#[derive(Clone, Copy)]
pub(super) struct FastNodeMeta {
    pub(super) index: usize,
    pub(super) mount_root: u32,
    pub(super) mount_limit: Option<usize>,
    pub(super) can_read: bool,
    pub(super) can_write: bool,
    pub(super) noatime: bool,
}

impl Ram {
    #[cfg(any(target_arch = "riscv64", target_arch = "loongarch64", test))]
    pub(super) fn inspect_fast_node(&self, inode: u32) -> Result<FastNodeMeta> {
        let index = self.index(inode)?;
        let node = &self.nodes[index];
        if !node.live {
            return Err(ENOENT);
        }
        let mount_root = node.mount;
        let can_read = node.mappings == 0;
        let can_write = can_read
            && node.logical_reserved_pages == 0
            && node.mode & 0o170000 != 0o040000
            && node.fs_flags & FS_IMMUTABLE_FL == 0
            && node.seals & (F_SEAL_WRITE | F_SEAL_FUTURE_WRITE | F_SEAL_GROW) == 0;
        Ok(FastNodeMeta {
            index,
            mount_root,
            mount_limit: self.mount_limit(mount_root),
            can_read,
            can_write,
            noatime: node.fs_flags & FS_NOATIME_FL != 0,
        })
    }

    #[cfg(any(target_arch = "riscv64", target_arch = "loongarch64", test))]
    #[inline]
    pub(super) fn node_size_fast(&self, index: usize) -> usize {
        self.nodes[index].size
    }

    #[cfg(any(target_arch = "riscv64", target_arch = "loongarch64", test))]
    #[inline]
    fn update_atime_fast(node: &mut Node, atime: Option<((i64, u32), bool)>) {
        if let Some((now, relative)) = atime {
            if !relative {
                node.times[0] = now;
            } else {
                let [at, mt, ct] = node.times;
                if at <= mt || at <= ct || now.0.saturating_sub(at.0) >= 86400 {
                    node.times[0] = now;
                }
            }
        }
    }

    // 空洞也要消耗目标缓冲区的长度。每次按页尾和剩余请求中较小者推进，
    // 这样跨越空洞后，下一页的字节仍落在原来的文件相对位置。
    /// # Safety
    /// The caller must bound the file range by EOF and supply `len` writable bytes
    /// outside the page pool. The loop advances through holes as well as data pages,
    /// so the destination must cover the entire request.
    #[cfg(any(target_arch = "riscv64", target_arch = "loongarch64", test))]
    #[cold]
    #[inline(never)]
    unsafe fn read_raw_fast_multi(
        &mut self,
        index: usize,
        offset: usize,
        dst: *mut u8,
        len: usize,
    ) {
        let node = &self.nodes[index];
        let mut done = 0;
        let mut hint = offset >> 12;
        while done < len {
            let position = offset + done;
            let within = position & (BLOCK - 1);
            let count = (BLOCK - within).min(len - done);
            // SAFETY: `done + count <= len`.
            let target = unsafe { dst.add(done) };
            if let Some(slot) = node.page_with_hint(position >> 12, &mut hint) {
                self.pool.edit(slot, |page| {
                    // SAFETY: disjoint valid page slice and validated user slice.
                    unsafe { fast_copy_bytes(page.as_ptr().add(within), target, count) };
                });
            } else {
                // SAFETY: validated writable user slice.
                unsafe { fast_zero_bytes(target, count) };
            }
            done += count;
        }
    }

    /// Direct read from a batch-validated unmapped RAM node (`index`) into a
    /// pre-validated, resident, contiguous physical user buffer `dst..dst+len`.
    ///
    /// # Safety
    /// Caller must ensure `index` was validated by `inspect_fast_node` in the
    /// current non-blocking batch with `can_read == true`, and `dst..dst+len`
    /// is a valid, writable, non-aliased resident user buffer.
    #[cfg(any(target_arch = "riscv64", target_arch = "loongarch64", test))]
    #[inline]
    pub(super) unsafe fn read_raw_fast(
        &mut self,
        index: usize,
        offset: u64,
        dst: *mut u8,
        len: usize,
        atime: Option<((i64, u32), bool)>,
    ) -> Result<usize> {
        let node = &mut self.nodes[index];
        let offset = usize::try_from(offset).map_err(|_| EINVAL)?;
        let len = len.min(node.size.saturating_sub(offset));
        if len != 0 {
            let within = offset & (BLOCK - 1);
            if len <= BLOCK - within {
                if let Some(slot) = node.page(offset >> 12) {
                    self.pool.edit(slot, |page| {
                        // SAFETY: `dst..dst+len` is validated writable and disjoint from `page`.
                        unsafe { fast_copy_bytes(page.as_ptr().add(within), dst, len) };
                    });
                } else {
                    // SAFETY: `dst..dst+len` is validated writable.
                    unsafe { fast_zero_bytes(dst, len) };
                }
            } else {
                // SAFETY: caller validated `dst..dst+len`.
                unsafe { self.read_raw_fast_multi(index, offset, dst, len) };
            }
        }
        Self::update_atime_fast(&mut self.nodes[index], atime);
        Ok(len)
    }

    /// Direct scatter read from a batch-validated unmapped RAM node (`index`)
    /// into pre-validated resident physical user slices in one borrow.
    ///
    /// # Safety
    /// Same preconditions as `read_raw_fast` for every slice in `slices`.
    #[cfg(any(target_arch = "riscv64", target_arch = "loongarch64", test))]
    pub(super) unsafe fn read_slices_fast(
        &mut self,
        index: usize,
        offset: u64,
        slices: &[(*mut u8, usize)],
        atime: Option<((i64, u32), bool)>,
    ) -> Result<usize> {
        let node = &mut self.nodes[index];
        let base_off = usize::try_from(offset).map_err(|_| EINVAL)?;
        let avail = node.size.saturating_sub(base_off);
        let mut total = 0usize;
        let mut hint = base_off >> 12;
        if avail != 0 {
            for &(dst, req) in slices {
                if req == 0 {
                    continue;
                }
                let take = req.min(avail - total);
                if take == 0 {
                    break;
                }
                let off = base_off + total;
                let within = off & (BLOCK - 1);
                if take <= BLOCK - within {
                    if let Some(slot) = node.page_with_hint(off >> 12, &mut hint) {
                        self.pool.edit(slot, |page| {
                            // SAFETY: validated writable disjoint user slice.
                            unsafe { fast_copy_bytes(page.as_ptr().add(within), dst, take) };
                        });
                    } else {
                        // SAFETY: validated writable user slice.
                        unsafe { fast_zero_bytes(dst, take) };
                    }
                } else {
                    let mut done = 0usize;
                    while done < take {
                        let pos = off + done;
                        let within = pos & (BLOCK - 1);
                        let count = (BLOCK - within).min(take - done);
                        // SAFETY: `done + count <= take <= req`.
                        let target = unsafe { dst.add(done) };
                        if let Some(slot) = node.page_with_hint(pos >> 12, &mut hint) {
                            self.pool.edit(slot, |page| {
                                // SAFETY: validated writable disjoint user slice.
                                unsafe {
                                    fast_copy_bytes(page.as_ptr().add(within), target, count)
                                };
                            });
                        } else {
                            // SAFETY: validated writable user slice.
                            unsafe { fast_zero_bytes(target, count) };
                        }
                        done += count;
                    }
                }
                total += take;
                if take < req {
                    break;
                }
            }
        }
        Self::update_atime_fast(node, atime);
        Ok(total)
    }

    #[cfg(any(target_arch = "riscv64", target_arch = "loongarch64", test))]
    #[cold]
    #[inline(never)]
    fn alloc_single_page_fast(
        &mut self,
        index: usize,
        mount_root: u32,
        mount_limit: Option<usize>,
        logical: usize,
        insert_idx: usize,
    ) -> Result<usize> {
        if let Some(limit) = mount_limit
            && self.mount_blocks(mount_root) >= limit
        {
            return Err(ENOSPC);
        }
        let node = &mut self.nodes[index];
        node.pages.try_reserve(1).map_err(|_| ENOSPC)?;
        let slot = self.pool.allocate(false)?;
        node.pages.insert(
            insert_idx,
            PageEntry {
                logical,
                slot,
                initialized: false,
            },
        );
        Ok(insert_idx)
    }

    /// # Safety
    /// Check the offset and length before entry. Keep `len` initialized source bytes
    /// readable outside the pool even if a later allocation fails. A short write
    /// commits only the prefix already copied.
    #[cfg(any(target_arch = "riscv64", target_arch = "loongarch64", test))]
    #[cold]
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    unsafe fn write_raw_fast_multi(
        &mut self,
        index: usize,
        mount_root: u32,
        mount_limit: Option<usize>,
        offset: usize,
        src: *const u8,
        len: usize,
        now: Option<(i64, u32)>,
    ) -> Result<usize> {
        let mut mount_used: Option<usize> = None;
        // 首次分配就超限时报告空间不足。已经写入部分数据时要保留成功前缀，
        // 调用方依据返回字节数推进文件位置，不能把整次操作当成没有发生。
        let mut done = 0;
        let mut gapped = offset <= self.nodes[index].size;
        let mut hint = offset >> 12;
        while done < len {
            let position = offset + done;
            let logical = position >> 12;
            let within = position & (BLOCK - 1);
            let count = (BLOCK - within).min(len - done);
            let (page_idx, existed) = match self.nodes[index].page_index_hint(logical, hint) {
                Ok(idx) => (idx, true),
                Err(insert_idx) => {
                    if let Some(limit) = mount_limit {
                        let used = *mount_used.get_or_insert_with(|| self.mount_blocks(mount_root));
                        if used >= limit {
                            if done == 0 {
                                return Err(ENOSPC);
                            }
                            break;
                        }
                    }
                    let node = &mut self.nodes[index];
                    if node.pages.try_reserve(1).is_err() {
                        if done == 0 {
                            return Err(ENOSPC);
                        }
                        break;
                    }
                    let slot = match self.pool.allocate(false) {
                        Ok(slot) => slot,
                        Err(error) => {
                            if done == 0 {
                                return Err(error);
                            }
                            break;
                        }
                    };
                    node.pages.insert(
                        insert_idx,
                        PageEntry {
                            logical,
                            slot,
                            initialized: false,
                        },
                    );
                    if let Some(used) = mount_used.as_mut() {
                        *used += 1;
                    }
                    (insert_idx, false)
                }
            };
            hint = page_idx + 1;
            let node = &mut self.nodes[index];
            if !gapped {
                node.zero_growth_gap(&self.pool, offset);
                gapped = true;
            }
            let slot = node.pages[page_idx].slot;
            self.pool.edit(slot, |page| {
                // SAFETY: `done + count <= len`, disjoint valid source and destination.
                unsafe { fast_copy_bytes(src.add(done), page.as_mut_ptr().add(within), count) };
                if !existed && count != BLOCK && !PagePool::slot_prezeroed(slot) {
                    if within != 0 {
                        // SAFETY: inside `page`.
                        unsafe { fast_zero_bytes(page.as_mut_ptr(), within) };
                    }
                    if within + count < BLOCK {
                        // SAFETY: inside `page`.
                        unsafe {
                            fast_zero_bytes(
                                page.as_mut_ptr().add(within + count),
                                BLOCK - (within + count),
                            )
                        };
                    }
                }
            });
            node.pages[page_idx].initialized = true;
            done += count;
        }
        if done != 0 {
            let node = &mut self.nodes[index];
            node.size = node.size.max(offset + done);
            if let Some(ts) = now {
                node.times[1] = ts;
                node.times[2] = ts;
            }
        }
        Ok(done)
    }

    /// Direct write into a batch-validated unmapped RAM node (`index`) from a
    /// pre-validated, resident, contiguous physical user buffer `src..src+len`,
    /// updating `mtime`/`ctime` in place.
    ///
    /// # Safety
    /// Caller must ensure `index`/`mount_root`/`mount_limit` were validated by
    /// `inspect_fast_node` in the current non-blocking batch with `can_write == true`,
    /// and `src..src+len` is a valid, readable, non-aliased resident user buffer.
    #[cfg(any(target_arch = "riscv64", target_arch = "loongarch64", test))]
    #[inline]
    #[allow(clippy::too_many_arguments)]
    pub(super) unsafe fn write_raw_fast(
        &mut self,
        index: usize,
        inode: u32,
        mount_root: u32,
        mount_limit: Option<usize>,
        offset: u64,
        src: *const u8,
        len: usize,
        now: Option<(i64, u32)>,
    ) -> Result<usize> {
        // 直接读取调用方已验证的缓冲区。上层只能按实际写入量推进共享偏移。
        if len == 0 {
            return Ok(0);
        }
        let offset = usize::try_from(offset).map_err(|_| EFBIG)?;
        if offset >= MAX_FILE_SIZE {
            return Err(EFBIG);
        }
        let len = len.min(MAX_FILE_SIZE - offset);
        self.pool.invalidate_backing(inode, None);
        let within = offset & (BLOCK - 1);
        if len <= BLOCK - within {
            let logical = offset >> 12;
            let (page_idx, existed) = match self.nodes[index].page_index(logical) {
                Ok(idx) => (idx, true),
                Err(insert_idx) => (
                    self.alloc_single_page_fast(
                        index,
                        mount_root,
                        mount_limit,
                        logical,
                        insert_idx,
                    )?,
                    false,
                ),
            };
            let node = &mut self.nodes[index];
            if offset > node.size {
                node.zero_growth_gap(&self.pool, offset);
            }
            let slot = node.pages[page_idx].slot;
            self.pool.edit(slot, |page| {
                // SAFETY: `src..src+len` is validated readable and disjoint from `page`.
                unsafe { fast_copy_bytes(src, page.as_mut_ptr().add(within), len) };
                // 新页可能来自回收池。只有整块覆盖才能忽略旧内容，局部覆盖时还要
                // 清除写入区间两侧的字节，避免后续扩展文件时读到前一个所有者的数据。
                if !existed && len != BLOCK && !PagePool::slot_prezeroed(slot) {
                    if within != 0 {
                        // SAFETY: `within <= BLOCK`, inside `page`.
                        unsafe { fast_zero_bytes(page.as_mut_ptr(), within) };
                    }
                    if within + len < BLOCK {
                        // SAFETY: `within + len <= BLOCK`, inside `page`.
                        unsafe {
                            fast_zero_bytes(
                                page.as_mut_ptr().add(within + len),
                                BLOCK - (within + len),
                            )
                        };
                    }
                }
            });
            node.pages[page_idx].initialized = true;
            node.size = node.size.max(offset + len);
            if let Some(ts) = now {
                node.times[1] = ts;
                node.times[2] = ts;
            }
            return Ok(len);
        }
        // SAFETY: caller validated `src..src+len`.
        unsafe { self.write_raw_fast_multi(index, mount_root, mount_limit, offset, src, len, now) }
    }

    /// Direct gather write into a batch-validated unmapped RAM node (`index`)
    /// from pre-validated resident physical user slices in one borrow.
    ///
    /// # Safety
    /// Same preconditions as `write_raw_fast` for every slice in `slices`.
    #[cfg(any(target_arch = "riscv64", target_arch = "loongarch64", test))]
    #[allow(clippy::too_many_arguments)]
    pub(super) unsafe fn write_slices_fast(
        &mut self,
        index: usize,
        inode: u32,
        mount_root: u32,
        mount_limit: Option<usize>,
        offset: u64,
        slices: &[(*mut u8, usize)],
        now: Option<(i64, u32)>,
    ) -> Result<usize> {
        let base_off = usize::try_from(offset).map_err(|_| EFBIG)?;
        if base_off >= MAX_FILE_SIZE {
            return Err(EFBIG);
        }
        let max_total = MAX_FILE_SIZE - base_off;
        self.pool.invalidate_backing(inode, None);
        let mut mount_used: Option<usize> = None;
        let mut total = 0usize;
        let mut gapped = base_off <= self.nodes[index].size;
        let mut hint = base_off >> 12;
        // Input slices split on *user* page boundaries. Several consecutive
        // slices can fill the same new file page. Until we leave that page
        // it is private to this borrow, so clear only its final unused tail.
        let mut pending_tail = None;
        'outer: for &(ptr, req) in slices {
            if req == 0 {
                continue;
            }
            let src = ptr.cast_const();
            let take = req.min(max_total - total);
            if take == 0 {
                break;
            }
            let mut done = 0usize;
            while done < take {
                let position = base_off + total + done;
                let logical = position >> 12;
                let within = position & (BLOCK - 1);
                let count = (BLOCK - within).min(take - done);
                let (page_idx, existed) = match self.nodes[index].page_index_hint(logical, hint) {
                    Ok(idx) => (idx, true),
                    Err(insert_idx) => {
                        if let Some(limit) = mount_limit {
                            let used =
                                *mount_used.get_or_insert_with(|| self.mount_blocks(mount_root));
                            if used >= limit {
                                if total + done == 0 {
                                    return Err(ENOSPC);
                                }
                                total += done;
                                break 'outer;
                            }
                        }
                        let node = &mut self.nodes[index];
                        if node.pages.try_reserve(1).is_err() {
                            if total + done == 0 {
                                return Err(ENOSPC);
                            }
                            total += done;
                            break 'outer;
                        }
                        let slot = match self.pool.allocate(false) {
                            Ok(slot) => slot,
                            Err(error) => {
                                if total + done == 0 {
                                    return Err(error);
                                }
                                total += done;
                                break 'outer;
                            }
                        };
                        let entry = PageEntry {
                            logical,
                            slot,
                            initialized: false,
                        };
                        if insert_idx == node.pages.len() {
                            node.pages.push(entry);
                        } else {
                            node.pages.insert(insert_idx, entry);
                        }
                        if let Some(used) = mount_used.as_mut() {
                            *used += 1;
                        }
                        (insert_idx, false)
                    }
                };
                hint = if within + count == BLOCK {
                    page_idx + 1
                } else {
                    page_idx
                };
                let node = &mut self.nodes[index];
                if !gapped {
                    node.zero_growth_gap(&self.pool, base_off);
                    gapped = true;
                }
                let slot = node.pages[page_idx].slot;
                self.pool.edit(slot, |page| {
                    // SAFETY: `done + count <= take <= req`, disjoint valid buffers.
                    unsafe { fast_copy_bytes(src.add(done), page.as_mut_ptr().add(within), count) };
                    if !existed && within != 0 && !PagePool::slot_prezeroed(slot) {
                        // SAFETY: the hole ends at the start of the write.
                        unsafe { fast_zero_bytes(page.as_mut_ptr(), within) };
                    }
                });
                if within + count == BLOCK {
                    pending_tail = None;
                } else if !existed && !PagePool::slot_prezeroed(slot) {
                    pending_tail = Some(slot);
                }
                node.pages[page_idx].initialized = true;
                done += count;
            }
            total += done;
            if done < req {
                break;
            }
        }
        // Short writes due to quota or allocation failure stop before a
        // new page. A partial last page can only be the one just written.
        if let Some(slot) = pending_tail {
            let end = (base_off + total) & (BLOCK - 1);
            debug_assert_ne!(end, 0);
            self.pool.edit(slot, |page| {
                // SAFETY: the suffix lies wholly inside this new page.
                unsafe { fast_zero_bytes(page.as_mut_ptr().add(end), BLOCK - end) };
            });
        }
        // 文件大小和时间戳依据实际完成量更新。请求长度可能跨越多个用户片段，
        // 分配中途停止时不能把尚未复制的部分一起计入文件。
        if total != 0 {
            let node = &mut self.nodes[index];
            node.size = node.size.max(base_off + total);
            if let Some(ts) = now {
                node.times[1] = ts;
                node.times[2] = ts;
            }
        }
        Ok(total)
    }

    /// Copy directly from userspace into an unmapped RAM file. Mapped files
    /// fall back to the staging buffer so overlapping mappings stay coherent.
    pub(super) fn write_user<U: super::User>(
        &mut self,
        inode: u32,
        offset: u64,
        address: usize,
        len: usize,
    ) -> Result<Option<usize>> {
        let index = self.index(inode)?;
        let mount = self.nodes[index].mount;
        let mount_limit = self.mount_limit(mount);
        // Compute mount_used lazily only when allocating a new page, avoiding
        // an O(inodes) scan on every in-place overwrite.
        let mut mount_used: Option<usize> = None;
        let node = &self.nodes[index];
        if !node.live {
            return Err(ENOENT);
        }
        if node.mode & 0o170000 == 0o040000 {
            return Err(super::EISDIR);
        }
        if node.fs_flags & FS_IMMUTABLE_FL != 0
            || node.seals & (F_SEAL_WRITE | F_SEAL_FUTURE_WRITE) != 0
        {
            return Err(EPERM);
        }
        if node.mappings != 0 || node.logical_reserved_pages != 0 {
            return Ok(None);
        }
        if len == 0 {
            return Ok(Some(0));
        }
        let offset = usize::try_from(offset).map_err(|_| EFBIG)?;
        if offset >= MAX_FILE_SIZE {
            return Err(EFBIG);
        }
        let len = len.min(MAX_FILE_SIZE - offset);
        if node.seals & F_SEAL_GROW != 0 && offset.saturating_add(len) > node.size {
            return Err(EPERM);
        }
        self.pool.invalidate_backing(inode, None);
        // Fast path for a single-page write from a single user page (e.g. 1 KiB
        // or 4 KiB writes into an existing or newly extended RAM file).
        let within = offset % BLOCK;
        if len <= BLOCK - within
            && len <= BLOCK - address % BLOCK
            && address.checked_add(len).is_some()
        {
            let logical = offset / BLOCK;
            let (page_idx, existed) = match self.nodes[index].page_index(logical) {
                Ok(idx) => (idx, true),
                Err(insert_idx) => {
                    if let Some(limit) = mount_limit
                        && self.mount_blocks(mount) >= limit
                    {
                        return Err(ENOSPC);
                    }
                    let node = &mut self.nodes[index];
                    node.pages.try_reserve(1).map_err(|_| ENOSPC)?;
                    let slot = self.pool.allocate(false)?;
                    node.pages.insert(
                        insert_idx,
                        PageEntry {
                            logical,
                            slot,
                            initialized: false,
                        },
                    );
                    (insert_idx, false)
                }
            };
            let node = &mut self.nodes[index];
            if offset > node.size {
                node.zero_growth_gap(&self.pool, offset);
            }
            let slot = node.pages[page_idx].slot;
            if let Err(error) = self.pool.edit(slot, |page| {
                U::load(address, &mut page[within..within + len])?;
                if !existed && len != BLOCK && !PagePool::slot_prezeroed(slot) {
                    if within != 0 {
                        // SAFETY: `within <= BLOCK`, inside `page`.
                        unsafe { fast_zero_bytes(page.as_mut_ptr(), within) };
                    }
                    if within + len < BLOCK {
                        // SAFETY: `within + len <= BLOCK`, inside `page`.
                        unsafe {
                            fast_zero_bytes(
                                page.as_mut_ptr().add(within + len),
                                BLOCK - (within + len),
                            )
                        };
                    }
                }
                Ok(())
            }) {
                if !existed {
                    let removed = node.pages.remove(page_idx);
                    self.pool.free(removed.slot);
                }
                return Err(error);
            }
            node.pages[page_idx].initialized = true;
            node.size = node.size.max(offset + len);
            return Ok(Some(len));
        }
        // No existing page or reservation can overlap a page-aligned
        // append past the last recorded block. Publish only complete pages
        // and release an uncommitted frame on a user fault.
        if offset == self.nodes[index].size
            && offset.is_multiple_of(BLOCK)
            && address.is_multiple_of(BLOCK)
            && len.is_multiple_of(BLOCK)
            && self.nodes[index]
                .pages
                .last()
                .is_none_or(|e| e.logical < offset / BLOCK)
        {
            let mut used = if mount_limit.is_some() {
                self.mount_blocks(mount)
            } else {
                0
            };
            let node = &mut self.nodes[index];
            let mut done = 0;
            while done < len {
                let result = (|| {
                    if mount_limit.is_some_and(|limit| used >= limit) {
                        return Err(ENOSPC);
                    }
                    let src = address.checked_add(done).ok_or(super::EFAULT)?;
                    node.pages.try_reserve(1).map_err(|_| ENOSPC)?;
                    let slot = self.pool.allocate(false)?;
                    if let Err(error) = self.pool.edit(slot, |page| U::load(src, page)) {
                        self.pool.free(slot);
                        return Err(error);
                    }
                    node.pages.push(PageEntry {
                        logical: (offset + done) / BLOCK,
                        slot,
                        initialized: true,
                    });
                    Ok(())
                })();
                if let Err(error) = result {
                    if done == 0 {
                        return Err(error);
                    }
                    break;
                }
                used += 1;
                done += BLOCK;
            }
            node.size += done;
            return Ok(Some(done));
        }
        let mut done = 0;
        let mut gapped = offset <= self.nodes[index].size;
        let mut hint = offset / BLOCK;
        while done < len {
            let position = offset + done;
            let logical = position / BLOCK;
            let within = position % BLOCK;
            let page_target = (BLOCK - within).min(len - done);
            let (page_idx, existed, clear) = match self.nodes[index].page_index_hint(logical, hint)
            {
                Ok(idx) => (idx, true, false),
                Err(insert_idx) => {
                    if let Some(max_blocks) = mount_limit {
                        let used = *mount_used.get_or_insert_with(|| self.mount_blocks(mount));
                        if used >= max_blocks {
                            if done == 0 {
                                return Err(ENOSPC);
                            }
                            break;
                        }
                    }
                    let clear = page_target != BLOCK;
                    let node = &mut self.nodes[index];
                    if node.pages.try_reserve(1).is_err() {
                        if done == 0 {
                            return Err(ENOSPC);
                        }
                        break;
                    }
                    let slot = match self.pool.allocate(clear) {
                        Ok(slot) => slot,
                        Err(error) => {
                            if done == 0 {
                                return Err(error);
                            }
                            break;
                        }
                    };
                    node.pages.insert(
                        insert_idx,
                        PageEntry {
                            logical,
                            slot,
                            initialized: false,
                        },
                    );
                    if let Some(used) = mount_used.as_mut() {
                        *used += 1;
                    }
                    (insert_idx, false, clear)
                }
            };
            hint = page_idx + 1;
            let node = &mut self.nodes[index];
            if !gapped {
                node.zero_growth_gap(&self.pool, offset);
                gapped = true;
            }
            let slot = node.pages[page_idx].slot;
            let page_start = done;
            let page_end = done + page_target;
            let status = self.pool.edit(slot, |page| -> Result<()> {
                while done < page_end {
                    let src = address.checked_add(done).ok_or(super::EFAULT)?;
                    let count = (page_end - done).min(BLOCK - src % BLOCK);
                    let off = within + (done - page_start);
                    if let Err(error) = U::load(src, &mut page[off..off + count]) {
                        // Only a newly allocated, uncleared page can contain
                        // stale bytes. A short overwrite keeps the old suffix.
                        if !existed && !clear && done > page_start {
                            page[off..].fill(0);
                        }
                        return Err(error);
                    }
                    done += count;
                }
                Ok(())
            });
            if done > page_start {
                node.pages[page_idx].initialized = true;
            } else if !existed {
                let removed = node.pages.remove(page_idx);
                self.pool.free(removed.slot);
                hint = page_idx;
            }
            if let Err(error) = status {
                if done == 0 {
                    return Err(error);
                }
                break;
            }
        }
        if done != 0 {
            let node = &mut self.nodes[index];
            node.size = node.size.max(offset + done);
        }
        Ok(Some(done))
    }

    pub(super) fn write(&mut self, inode: u32, offset: u64, input: &[u8]) -> Result<usize> {
        let index = self.index(inode)?;
        if !input.is_empty() {
            self.pool.invalidate_backing(inode, None);
        }
        if self.nodes[index].logical_reserved_pages != 0 {
            return self.write_sparse(inode, offset, input);
        }
        let node = &mut self.nodes[index];
        if !node.live {
            return Err(ENOENT);
        }
        if node.fs_flags & FS_IMMUTABLE_FL != 0
            || node.seals & (F_SEAL_WRITE | F_SEAL_FUTURE_WRITE) != 0
        {
            return Err(EPERM);
        }
        if input.is_empty() {
            return Ok(0);
        }
        let offset = usize::try_from(offset).map_err(|_| EFBIG)?;
        if offset >= MAX_FILE_SIZE {
            return Err(EFBIG);
        }
        let input = &input[..input.len().min(MAX_FILE_SIZE - offset)];
        let end = offset + input.len();
        if node.seals & F_SEAL_GROW != 0 && end > node.size {
            return Err(EPERM);
        }
        let first = offset / BLOCK;
        let last_end = end.div_ceil(BLOCK);
        if first + 1 == last_end {
            let mount = self.nodes[index].mount;
            let mount_limit = self.mount_limit(mount);
            let page_idx = match self.nodes[index].page_index(first) {
                Ok(idx) => idx,
                Err(insert_idx) => {
                    if let Some(max_blocks) = mount_limit
                        && self.mount_blocks(mount).saturating_add(1) > max_blocks
                    {
                        return Err(ENOSPC);
                    }
                    let node = &mut self.nodes[index];
                    node.pages.try_reserve(1).map_err(|_| ENOSPC)?;
                    let slot = self.pool.allocate(input.len() != BLOCK)?;
                    node.pages.insert(
                        insert_idx,
                        PageEntry {
                            logical: first,
                            slot,
                            initialized: false,
                        },
                    );
                    insert_idx
                }
            };
            let node = &mut self.nodes[index];
            if offset > node.size {
                node.zero_growth_gap(&self.pool, offset);
            }
            let within = offset % BLOCK;
            let page = &mut node.pages[page_idx];
            self.pool.edit(page.slot, |data| {
                data[within..within + input.len()].copy_from_slice(input)
            });
            page.initialized = true;
            node.size = node.size.max(end);
            return Ok(input.len());
        }
        let range = first..last_end;
        let mount = self.nodes[index].mount;
        if self.mount_limit(mount).is_some() {
            let missing = {
                let node = &self.nodes[index];
                let begin = node
                    .pages
                    .partition_point(|page| page.logical < range.start);
                let finish = node.pages.partition_point(|page| page.logical < range.end);
                range.len() - (finish - begin)
            };
            self.check_mount_quota(mount, missing)?;
        }
        let node = &mut self.nodes[index];
        node.reserve_pages(&mut self.pool, range.clone())?;
        let page_start = node.page_index(first).expect("reserved first page");
        if offset > node.size {
            node.zero_growth_gap(&self.pool, offset);
        }
        let mut done = 0;
        let mut within = offset % BLOCK;
        for page in &mut node.pages[page_start..page_start + range.len()] {
            let count = (BLOCK - within).min(input.len() - done);
            self.pool.edit(page.slot, |data| {
                data[within..within + count].copy_from_slice(&input[done..done + count])
            });
            page.initialized = true;
            done += count;
            within = 0;
        }
        node.size = node.size.max(end);
        Ok(input.len())
    }

    /// Write bytes while keeping unallocated all-zero pages sparse (no physical slot
    /// consumed until non-zero data is written). Used by loop devices and logically
    /// preallocated RAM files such as large test disk images.
    pub(super) fn write_sparse(&mut self, inode: u32, offset: u64, input: &[u8]) -> Result<usize> {
        self.get(inode)?;
        let index = self.index(inode)?;
        let mount = self.nodes[index].mount;
        let mount_limit = self.mount_limit(mount);
        let mut mount_used = if mount_limit.is_some() {
            self.mount_blocks(mount)
        } else {
            0
        };
        let node = &mut self.nodes[index];
        if node.fs_flags & FS_IMMUTABLE_FL != 0
            || node.seals & (F_SEAL_WRITE | F_SEAL_FUTURE_WRITE) != 0
        {
            return Err(EPERM);
        }
        if input.is_empty() {
            return Ok(0);
        }
        let offset = usize::try_from(offset).map_err(|_| EFBIG)?;
        if offset >= MAX_FILE_SIZE {
            return Err(EFBIG);
        }
        let input = &input[..input.len().min(MAX_FILE_SIZE - offset)];
        let end = offset + input.len();
        if node.seals & F_SEAL_GROW != 0 && end > node.size {
            return Err(EPERM);
        }
        if offset > node.size {
            node.zero_growth_gap(&self.pool, offset);
        }
        let mut done = 0;
        let mut hint = offset / BLOCK;
        while done < input.len() {
            let pos = offset + done;
            let logical = pos / BLOCK;
            let within = pos % BLOCK;
            let count = (BLOCK - within).min(input.len() - done);
            let chunk = &input[done..done + count];
            match node.page_index_hint(logical, hint) {
                Ok(page_idx) => {
                    let page = &mut node.pages[page_idx];
                    self.pool.edit(page.slot, |data| {
                        data[within..within + count].copy_from_slice(chunk)
                    });
                    page.initialized = true;
                    hint = page_idx + 1;
                }
                Err(insert_idx) => {
                    if mount_limit.is_none() && chunk.iter().all(|&b| b == 0) {
                        hint = insert_idx;
                    } else {
                        if let Some(max_blocks) = mount_limit
                            && mount_used >= max_blocks
                        {
                            return if done == 0 { Err(ENOSPC) } else { Ok(done) };
                        }
                        if node.pages.try_reserve(1).is_err() {
                            return if done == 0 { Err(ENOSPC) } else { Ok(done) };
                        }
                        let slot = match self.pool.allocate(count != BLOCK) {
                            Ok(slot) => slot,
                            Err(error) => return if done == 0 { Err(error) } else { Ok(done) },
                        };
                        self.pool.edit(slot, |data| {
                            data[within..within + count].copy_from_slice(chunk)
                        });
                        node.pages.insert(
                            insert_idx,
                            PageEntry {
                                logical,
                                slot,
                                initialized: true,
                            },
                        );
                        mount_used += 1;
                        if node.logical_reserved_pages > 0 {
                            node.logical_reserved_pages -= 1;
                            self.logical_reserved_total =
                                self.logical_reserved_total.saturating_sub(1);
                        }
                        hint = insert_idx + 1;
                    }
                }
            }
            done += count;
        }
        node.size = node.size.max(offset + done);
        Ok(done)
    }

    pub(super) fn seek_data_or_hole(&self, inode: u32, offset: i64, data: bool) -> Result<u64> {
        const ENXIO: isize = -6;
        let node = self.get(inode)?;
        let offset = usize::try_from(offset).map_err(|_| ENXIO)?;
        if offset >= node.size {
            return Err(ENXIO);
        }
        let start = offset / BLOCK;
        let first = node.pages.partition_point(|page| page.logical < start);
        let initialized = node.pages[first..].iter().filter(|page| page.initialized);
        if data {
            return initialized
                .map(|page| (page.logical * BLOCK).max(offset))
                .next()
                .filter(|&position| position < node.size)
                .map(|position| position as u64)
                .ok_or(ENXIO);
        }
        let mut hole = start;
        for page in initialized {
            if page.logical != hole {
                break;
            }
            hole += 1;
        }
        Ok(((hole * BLOCK).max(offset).min(node.size)) as u64)
    }

    pub(super) fn fallocate(
        &mut self,
        inode: u32,
        range: Range<u64>,
        mode: FallocateMode,
        now: Option<(i64, u32)>,
        logical_budget: usize,
    ) -> Result<Option<(u64, usize)>> {
        if range.end > MAX_FILE_SIZE as u64 {
            return Err(EFBIG);
        }
        self.get(inode)?;
        let index = self.index(inode)?;
        let mount = self.nodes[index].mount;
        let has_mount_limit = self.mount_limit(mount).is_some();
        let start = range.start as usize;
        let end = range.end as usize;
        self.pool.invalidate_backing(inode, None);
        let mut missing_pages = 0usize;
        if matches!(
            mode,
            FallocateMode::Allocate { .. } | FallocateMode::ZeroRange { .. }
        ) {
            let pages = start / BLOCK..end.div_ceil(BLOCK);
            let node = &self.nodes[index];
            // 区间按页向外取整，但配额只收取缺少的页。利用有序索引计算已有页数，
            // 否则重复预分配同一段也会耗尽挂载额度。
            let begin = node
                .pages
                .partition_point(|page| page.logical < pages.start);
            let finish = node.pages.partition_point(|page| page.logical < pages.end);
            missing_pages = pages.len() - (finish - begin);
            self.check_mount_quota(mount, missing_pages)?;
        }
        let node = &mut self.nodes[index];
        if node.fs_flags & FS_IMMUTABLE_FL != 0
            || (node.fs_flags & FS_APPEND_FL != 0
                && !matches!(mode, FallocateMode::Allocate { .. }))
        {
            return Err(EPERM);
        }
        let len = end - start;
        let mut invalidation = None;
        match mode {
            FallocateMode::Allocate { keep_size } => {
                if !keep_size && end > node.size && node.seals & F_SEAL_GROW != 0 {
                    return Err(EPERM);
                }
                let page_range = start / BLOCK..end.div_ceil(BLOCK);
                // Large fallocate reservations keep their original logical
                // allocation policy even on machines that can lend more RAM.
                if !has_mount_limit && missing_pages > self.pool.available().min(BASE_PAGES) {
                    let target_logical = page_range
                        .end
                        .saturating_sub(node.pages.len())
                        .max(node.logical_reserved_pages);
                    let delta = target_logical.saturating_sub(node.logical_reserved_pages);
                    let available_logical =
                        logical_budget.saturating_sub(self.logical_reserved_total);
                    if delta > available_logical {
                        return Err(ENOSPC);
                    }
                    node.logical_reserved_pages = target_logical;
                    self.logical_reserved_total += delta;
                } else {
                    node.reserve_pages(&mut self.pool, page_range)?;
                }
                if !keep_size && end > node.size {
                    node.zero_growth_gap(&self.pool, end);
                    node.size = end;
                    if let Some(now) = now {
                        node.times[1] = now;
                    }
                }
            }
            FallocateMode::PunchHole => {
                if node.seals & (F_SEAL_WRITE | F_SEAL_FUTURE_WRITE) != 0 {
                    return Err(EPERM);
                }
                let first_full = start.div_ceil(BLOCK);
                let last_full = end / BLOCK;
                if !start.is_multiple_of(BLOCK) {
                    let page_idx = start / BLOCK;
                    if let Some(slot) = node.page(page_idx) {
                        let page_start = start % BLOCK;
                        let page_end = (end - page_idx * BLOCK).min(BLOCK);
                        self.pool
                            .edit(slot, |data| data[page_start..page_end].fill(0));
                    }
                }
                if !end.is_multiple_of(BLOCK) && end / BLOCK != start / BLOCK {
                    let page_idx = end / BLOCK;
                    if let Some(slot) = node.page(page_idx) {
                        self.pool.edit(slot, |data| data[..end % BLOCK].fill(0));
                    }
                }
                if first_full < last_full {
                    let begin = node.pages.partition_point(|page| page.logical < first_full);
                    let finish = node.pages.partition_point(|page| page.logical < last_full);
                    if begin < finish {
                        for page in node.pages.drain(begin..finish) {
                            self.pool.retire(page.slot);
                        }
                        if node.mappings != 0 {
                            invalidation = Some((node.mapping_id, first_full * BLOCK));
                        }
                    }
                    // 逻辑预留与实际占用的页分开计数。打洞只退还完整覆盖的预留页，
                    // 退还数量还受该节点剩余预留量限制。
                    let punched_logical = (last_full - first_full).min(node.logical_reserved_pages);
                    if punched_logical != 0 {
                        node.logical_reserved_pages -= punched_logical;
                        self.logical_reserved_total =
                            self.logical_reserved_total.saturating_sub(punched_logical);
                    }
                }
                if node.pages.is_empty() {
                    node.pages = Vec::new();
                }
                if let Some(now) = now {
                    node.times[1] = now;
                }
            }
            FallocateMode::ZeroRange { keep_size } => {
                if node.seals & (F_SEAL_WRITE | F_SEAL_FUTURE_WRITE) != 0 {
                    return Err(EPERM);
                }
                if !keep_size && end > node.size && node.seals & F_SEAL_GROW != 0 {
                    return Err(EPERM);
                }
                node.reserve_pages(&mut self.pool, start / BLOCK..end.div_ceil(BLOCK))?;
                let mut pos = start;
                while pos < end {
                    let page_idx = pos / BLOCK;
                    let off = pos % BLOCK;
                    let count = (end - pos).min(BLOCK - off);
                    let slot = node.page(page_idx).expect("reserved zero page");
                    self.pool.edit(slot, |data| data[off..off + count].fill(0));
                    pos += count;
                }
                if !keep_size && end > node.size {
                    node.zero_growth_gap(&self.pool, end);
                    node.size = end;
                }
                if let Some(now) = now {
                    node.times[1] = now;
                }
            }
            FallocateMode::CollapseRange => {
                if node.seals & (F_SEAL_SHRINK | F_SEAL_WRITE | F_SEAL_FUTURE_WRITE) != 0 {
                    return Err(EPERM);
                }
                if !start.is_multiple_of(BLOCK) || !len.is_multiple_of(BLOCK) || end >= node.size {
                    return Err(EINVAL);
                }
                let start_blk = start / BLOCK;
                let end_blk = end / BLOCK;
                let delta = end_blk - start_blk;
                let begin = node.pages.partition_point(|page| page.logical < start_blk);
                let finish = node.pages.partition_point(|page| page.logical < end_blk);
                for page in node.pages.drain(begin..finish) {
                    self.pool.retire(page.slot);
                }
                for page in &mut node.pages[begin..] {
                    page.logical -= delta;
                }
                node.size -= len;
                if node.pages.is_empty() {
                    node.pages = Vec::new();
                }
                if node.mappings != 0 {
                    invalidation = Some((node.mapping_id, start));
                }
                if let Some(now) = now {
                    node.times[1] = now;
                }
            }
            FallocateMode::InsertRange => {
                if node.seals & (F_SEAL_GROW | F_SEAL_WRITE | F_SEAL_FUTURE_WRITE) != 0 {
                    return Err(EPERM);
                }
                if !start.is_multiple_of(BLOCK) || !len.is_multiple_of(BLOCK) || start >= node.size
                {
                    return Err(EINVAL);
                }
                let new_size = node
                    .size
                    .checked_add(len)
                    .filter(|&size| size <= MAX_FILE_SIZE)
                    .ok_or(EFBIG)?;
                let start_blk = start / BLOCK;
                let delta = len / BLOCK;
                let begin = node.pages.partition_point(|page| page.logical < start_blk);
                for page in &mut node.pages[begin..] {
                    page.logical += delta;
                }
                node.size = new_size;
                if node.mappings != 0 {
                    invalidation = Some((node.mapping_id, start));
                }
                if let Some(now) = now {
                    node.times[1] = now;
                }
            }
        }
        if let Some(now) = now {
            node.times[2] = now;
        }
        Ok(invalidation)
    }

    /// Return the mapped file identity and beginning of the invalidated
    /// range. Detached pages with pins remain unavailable for reuse until
    /// the VM has revoked each leaf and released its resident reference.
    pub(super) fn truncate(&mut self, inode: u32, size: u64) -> Result<Option<(u64, usize)>> {
        // 截短后再扩展不能暴露原文件尾部的数据，需同时处理跨页和页内截断。
        self.get(inode)?;
        if size > MAX_FILE_SIZE as u64 {
            return Err(EFBIG);
        }
        let size = size as usize;
        let index = self.index(inode)?;
        let node = &mut self.nodes[index];
        if node.fs_flags & (FS_IMMUTABLE_FL | FS_APPEND_FL) != 0 {
            return Err(EPERM);
        }
        if size < node.size && node.seals & F_SEAL_SHRINK != 0 {
            return Err(EPERM);
        }
        if size > node.size && node.seals & F_SEAL_GROW != 0 {
            return Err(EPERM);
        }
        self.pool.invalidate_backing(inode, None);
        let first = size.div_ceil(BLOCK);
        let invalidation = if size <= node.size {
            let first_removed = node.pages.partition_point(|page| page.logical < first);
            for page in node.pages.drain(first_removed..) {
                self.pool.retire(page.slot);
            }
            let max_logical = first.saturating_sub(node.pages.len());
            if node.logical_reserved_pages > max_logical {
                let delta = node.logical_reserved_pages - max_logical;
                node.logical_reserved_pages = max_logical;
                self.logical_reserved_total = self.logical_reserved_total.saturating_sub(delta);
            }
            if let Some(slot) = node
                .page(size / BLOCK)
                .filter(|_| !size.is_multiple_of(BLOCK))
            {
                self.pool.edit(slot, |data| data[size % BLOCK..].fill(0));
            }
            (size < node.size && node.mappings != 0).then_some((node.mapping_id, first * BLOCK))
        } else {
            node.zero_growth_gap(&self.pool, size);
            None
        };
        if node.pages.is_empty() {
            node.pages = Vec::new();
        }
        node.size = size;
        Ok(invalidation)
    }

    // 页固定保护返回地址的有效期，文件映射计数保护节点的生命周期。
    // 一次映射可以按需触及多个页，不能用其中一个计数替代另一个。
    fn pin(&mut self, inode: u32, slot: u32) -> FilePage {
        let index = slot as usize;
        let count = &mut self.pool.slots[index].pins;
        *count = count.checked_add(1).expect("file map refcount");
        FilePage {
            #[cfg(test)]
            may_write: false,
            inode,
            slot,
            generation: self.generation,
            address: self.pool.backing.pointer(index).expose_provenance(),
        }
    }

    #[cfg(any(test, target_arch = "riscv64", target_arch = "loongarch64"))]
    pub(super) fn file_size(&self, inode: u32) -> u64 {
        self.get(inode).expect("live mapped inode").size as u64
    }

    // 可写映射建立后，用户态写入可以绕过常规 write 路径。登记写权限时
    // 先使旧的后备缓存失效，避免另一条读路径继续命中早先的内容。
    #[cfg(any(test, target_arch = "riscv64", target_arch = "loongarch64"))]
    pub(super) fn retain_mapping(&mut self, inode: u32, may_write: bool) -> Result<u64> {
        let index = self.index(inode)?;
        let node = &mut self.nodes[index];
        if node.mapping_id == 0 {
            self.next_mapping_id = self.next_mapping_id.checked_add(1).ok_or(-12isize)?;
            node.mapping_id = self.next_mapping_id;
        }
        if may_write {
            self.pool.invalidate_backing(inode, None);
        }
        node.mappings += 1;
        node.writable_mappings += usize::from(may_write);
        Ok(node.mapping_id)
    }

    // 返回 true 只表示当前映射身份的最后一个引用已释放。后续能否回收
    // 还要核对目录链接和打开引用，旧身份的释放请求不能减少新节点的计数。
    #[cfg(any(test, target_arch = "riscv64", target_arch = "loongarch64"))]
    pub(super) fn release_mapping(&mut self, inode: u32, identity: u64, may_write: bool) -> bool {
        let index = self.index(inode).expect("mapped inode");
        let node = &mut self.nodes[index];
        if node.mapping_id != identity {
            return false; // A retired case cannot release a reused inode.
        }
        node.mappings -= 1;
        node.writable_mappings -= usize::from(may_write);
        node.mappings == 0
    }

    /// A fault can expose adjacent full pages already in the cache.
    /// Never instantiate a sparse hole, uninitialised extent or EOF tail.
    pub(super) fn pin_cached_block(&mut self, inode: u32, position: usize) -> Option<FilePage> {
        let node = self.get(inode).ok()?;
        if !position.is_multiple_of(BLOCK) || position.checked_add(BLOCK)? > node.size {
            return None;
        }
        let page = &node.pages[node.page_index(position / BLOCK).ok()?];
        if !page.initialized {
            return None;
        }
        Some(self.pin(inode, page.slot))
    }

    pub(super) fn map_ram(&mut self, inode: u32, position: usize) -> Result<FilePage> {
        let index = self.index(inode)?;
        let logical = position / BLOCK;
        if self.nodes[index].page_index(logical).is_err() {
            let mount = self.nodes[index].mount;
            self.check_mount_quota(mount, 1)?;
        }
        let node = &mut self.nodes[index];
        let index = node.ensure_page(&mut self.pool, logical, true)?;
        let page = &mut node.pages[index];
        // A shmem fault instantiates data even when the user only reads it.
        page.initialized = true;
        let slot = page.slot;
        Ok(self.pin(inode, slot))
    }

    // 相同 inode 与偏移命中后直接增加 pin。未命中时先填充整块缓冲区，
    // 读取失败立即归还页槽，成功后才把键放入有序缓存供下一次查询。
    pub(super) fn map_disk(
        &mut self,
        inode: u32,
        position: u64,
        read: impl FnOnce(&mut [u8; BLOCK]) -> Result<()>,
    ) -> Result<FilePage> {
        let key = (inode, position);
        let index = match self
            .pool
            .disk
            .binary_search_by_key(&key, |page| (page.inode, page.offset))
        {
            Ok(index) => return Ok(self.pin(inode, self.pool.disk[index].slot)),
            Err(index) => index,
        };
        self.pool.disk.try_reserve(1).map_err(|_| -12isize)?;
        let slot = self.pool.allocate(true).map_err(|_| -12isize)?;
        if let Err(error) = self.pool.edit(slot, read) {
            self.pool.free(slot);
            return Err(error);
        }
        self.pool.slots[slot as usize].owner = Owner::Disk;
        self.pool.disk.insert(
            index,
            DiskPage {
                inode,
                offset: position,
                slot,
            },
        );
        Ok(self.pin(inode, slot))
    }

    #[cfg(any(test, target_arch = "riscv64"))]
    pub(super) fn retain(&mut self, page: FilePage) {
        assert_eq!(self.generation, page.generation);
        self.pin(page.inode, page.slot);
    }

    pub(super) fn retired(&self, page: FilePage) -> bool {
        self.generation == page.generation
            && self.pool.slots[page.slot as usize].owner == Owner::Retired
    }

    pub(super) fn release(&mut self, page: FilePage) -> Option<u32> {
        if page.generation != self.generation {
            return None;
        }
        let slot = &mut self.pool.slots[page.slot as usize];
        slot.pins = slot.pins.checked_sub(1).expect("mapped file page");
        if slot.pins != 0 {
            return None;
        }
        if slot.owner == Owner::Disk {
            let index = self
                .pool
                .disk
                .iter()
                .position(|entry| entry.slot == page.slot)
                .expect("pinned disk page");
            self.pool.disk.remove(index);
            self.pool.free(page.slot);
        } else if slot.owner == Owner::Retired {
            self.pool.free(page.slot);
        }
        Some(page.inode)
    }

    pub(super) fn set_xattr(
        &mut self,
        inode: u32,
        name: &[u8],
        value: &[u8],
        create_only: bool,
        replace_only: bool,
        now: Option<(i64, u32)>,
    ) -> Result<()> {
        const EEXIST: isize = -17;
        const ENODATA: isize = -61;
        self.get(inode)?;
        let index = self.index(inode)?;
        let node = &mut self.nodes[index];
        if node.fs_flags & (FS_IMMUTABLE_FL | FS_APPEND_FL) != 0 {
            return Err(EPERM);
        }
        let existing = node.xattrs.iter().position(|entry| entry.name == name);
        match (existing, create_only, replace_only) {
            (Some(_), true, _) => return Err(EEXIST),
            (None, _, true) => return Err(ENODATA),
            (Some(idx), false, _) => {
                let mut buf = Vec::new();
                buf.try_reserve_exact(value.len()).map_err(|_| ENOSPC)?;
                buf.extend_from_slice(value);
                node.xattrs[idx].value = buf;
            }
            (None, _, false) => {
                let mut key = Vec::new();
                key.try_reserve_exact(name.len()).map_err(|_| ENOSPC)?;
                key.extend_from_slice(name);
                let mut buf = Vec::new();
                buf.try_reserve_exact(value.len()).map_err(|_| ENOSPC)?;
                buf.extend_from_slice(value);
                node.xattrs.try_reserve(1).map_err(|_| ENOSPC)?;
                node.xattrs.push(XattrEntry {
                    name: key,
                    value: buf,
                });
            }
        }
        if let Some(now) = now {
            node.times[2] = now;
        }
        Ok(())
    }

    pub(super) fn get_xattr(&self, inode: u32, name: &[u8]) -> Result<&[u8]> {
        const ENODATA: isize = -61;
        let node = self.get(inode)?;
        node.xattrs
            .iter()
            .find(|entry| entry.name == name)
            .map(|entry| entry.value.as_slice())
            .ok_or(ENODATA)
    }

    pub(super) fn list_xattr(
        &self,
        inode: u32,
        mut include: impl FnMut(&[u8]) -> bool,
        mut out: Option<&mut [u8]>,
    ) -> Result<usize> {
        const ERANGE: isize = -34;
        let node = self.get(inode)?;
        let mut total = 0usize;
        for entry in &node.xattrs {
            if !include(&entry.name) {
                continue;
            }
            let need = entry.name.len() + 1;
            if let Some(buf) = out.as_deref_mut() {
                if total + need > buf.len() {
                    return Err(ERANGE);
                }
                buf[total..total + entry.name.len()].copy_from_slice(&entry.name);
                buf[total + entry.name.len()] = 0;
            }
            total += need;
        }
        Ok(total)
    }

    pub(super) fn remove_xattr(
        &mut self,
        inode: u32,
        name: &[u8],
        now: Option<(i64, u32)>,
    ) -> Result<()> {
        const ENODATA: isize = -61;
        self.get(inode)?;
        let index = self.index(inode)?;
        let node = &mut self.nodes[index];
        if node.fs_flags & (FS_IMMUTABLE_FL | FS_APPEND_FL) != 0 {
            return Err(EPERM);
        }
        let idx = node
            .xattrs
            .iter()
            .position(|entry| entry.name == name)
            .ok_or(ENODATA)?;
        node.xattrs.remove(idx);
        if let Some(now) = now {
            node.times[2] = now;
        }
        Ok(())
    }
}

/// 文件页与已验证的用户缓冲区共用同一条复制路径。
///
/// # Safety
/// 调用方保证整个源区间可读、目标区间可写，二者不重叠且映射在复制期间保持有效。
/// 此处只处理常规内存，不能用于设备寄存器。
#[inline(never)]
pub(crate) unsafe fn fast_copy_bytes(mut src: *const u8, mut dst: *mut u8, mut len: usize) {
    if len == 0 {
        return;
    }
    if cfg!(all(target_arch = "loongarch64", target_os = "none")) {
        // SAFETY: 通过上层检查的常规内存，直接复用 LA 的非重叠复制实现。
        unsafe { src.copy_to_nonoverlapping(dst, len) };
        return;
    }
    if len >= 16 && (src as usize & 7) == (dst as usize & 7) {
        let head = (8 - (dst as usize & 7)) & 7;
        for _ in 0..head {
            // SAFETY: within valid non-overlapping bounds.
            unsafe {
                dst.write(src.read());
                src = src.add(1);
                dst = dst.add(1);
            }
        }
        len -= head;
        let mut s = src.cast::<u64>();
        let mut d = dst.cast::<u64>();
        // Equal alignment is already established. Group loads together
        // to avoid switching between two translations on every word.
        /// # Safety
        /// `s` and `d` must be aligned, disjoint ranges of eight `u64` words each,
        /// initialized at the source and exclusively writable at the destination.
        #[inline(always)]
        unsafe fn copy_64(s: *const u64, d: *mut u64) {
            // SAFETY: only called on aligned, disjoint 64-byte blocks.
            unsafe {
                let w0 = s.read();
                let w1 = s.add(1).read();
                let w2 = s.add(2).read();
                let w3 = s.add(3).read();
                let w4 = s.add(4).read();
                let w5 = s.add(5).read();
                let w6 = s.add(6).read();
                let w7 = s.add(7).read();
                d.write_volatile(w0);
                d.add(1).write_volatile(w1);
                d.add(2).write_volatile(w2);
                d.add(3).write_volatile(w3);
                d.add(4).write_volatile(w4);
                d.add(5).write_volatile(w5);
                d.add(6).write_volatile(w6);
                d.add(7).write_volatile(w7);
            }
        }
        /// # Safety
        /// Reserve 32 aligned words on each side, with initialized input and exclusive
        /// output. The complete ranges must be disjoint across all four subcopies.
        #[inline(always)]
        unsafe fn copy_256(s: *const u64, d: *mut u64) {
            // SAFETY: each of the four aligned pairs is inside this block.
            unsafe {
                copy_64(s, d);
                copy_64(s.add(8), d.add(8));
                copy_64(s.add(16), d.add(16));
                copy_64(s.add(24), d.add(24));
            }
        }
        // 只对齐整的 1 KiB 块展开，页首、短尾和错位副本走原有的逐段边界检查。
        const GROUP: usize = 1024;
        while len >= GROUP {
            // SAFETY: this group is wholly inside both aligned ranges.
            unsafe {
                copy_256(s, d);
                copy_256(s.add(32), d.add(32));
                copy_256(s.add(64), d.add(64));
                copy_256(s.add(96), d.add(96));
                s = s.add(GROUP / 8);
                d = d.add(GROUP / 8);
            }
            len -= GROUP;
        }
        while len >= 64 {
            // SAFETY: at least one complete block remains.
            unsafe {
                copy_64(s, d);
                s = s.add(8);
                d = d.add(8);
            }
            len -= 64;
        }
        while len >= 8 {
            // SAFETY: 8-byte aligned disjoint ranges of at least 8 bytes.
            unsafe {
                d.write_volatile(s.read());
                s = s.add(1);
                d = d.add(1);
            }
            len -= 8;
        }
        src = s.cast::<u8>();
        dst = d.cast::<u8>();
    } else if len >= 32 {
        // Align `dst` to 8 bytes and advance at least `skew` bytes so every
        // aligned 64-bit load from `src - skew` stays strictly inside `[src, src+len)`.
        let mut head = (8 - (dst as usize & 7)) & 7;
        let skew = (src as usize + head) & 7;
        if head < skew {
            head += 8;
        }
        for _ in 0..head {
            // SAFETY: `head <= 15 < len`, within valid non-overlapping bounds.
            unsafe {
                dst.write(src.read());
                src = src.add(1);
                dst = dst.add(1);
            }
        }
        len -= head;
        let rshift = skew * 8;
        let lshift = 64 - rshift;
        // SAFETY: `head >= skew`, so `src.sub(skew)` is 8-byte aligned and `>= original_src`.
        let mut s = unsafe { src.sub(skew) }.cast::<u64>();
        let mut d = dst.cast::<u64>();
        // SAFETY: `s` is 8-byte aligned inside `[original_src, original_src + original_len)`.
        let mut prev = unsafe { s.read() };
        // SAFETY: advancing to the next 8-byte aligned word inside the buffer.
        s = unsafe { s.add(1) };
        while len >= 40 {
            // SAFETY: `s..s+4` reads up to `src + (8 - skew) + 31 <= src + 38 < src + len`.
            unsafe {
                let w0 = s.read();
                let w1 = s.add(1).read();
                let w2 = s.add(2).read();
                let w3 = s.add(3).read();
                d.write_volatile((prev >> rshift) | (w0 << lshift));
                d.add(1).write_volatile((w0 >> rshift) | (w1 << lshift));
                d.add(2).write_volatile((w1 >> rshift) | (w2 << lshift));
                d.add(3).write_volatile((w2 >> rshift) | (w3 << lshift));
                prev = w3;
                s = s.add(4);
                d = d.add(4);
                src = src.add(32);
                dst = dst.add(32);
            }
            len -= 32;
        }
        while len >= 16 {
            // SAFETY: `s` reads up to `src + (8 - skew) + 7 <= src + 14 < src + len`.
            unsafe {
                let w = s.read();
                d.write_volatile((prev >> rshift) | (w << lshift));
                prev = w;
                s = s.add(1);
                d = d.add(1);
                src = src.add(8);
                dst = dst.add(8);
            }
            len -= 8;
        }
    }
    while len > 0 {
        // SAFETY: remaining tail within valid non-overlapping bounds.
        unsafe {
            dst.write(src.read());
            src = src.add(1);
            dst = dst.add(1);
        }
        len -= 1;
    }
}

/// Unrolled 64-byte word zeroing for a valid writable range.
///
/// # Safety
/// `dst..dst+len` must be valid and writable.
#[inline(never)]
pub(crate) unsafe fn fast_zero_bytes(mut dst: *mut u8, mut len: usize) {
    if len == 0 {
        return;
    }
    if cfg!(all(target_arch = "loongarch64", target_os = "none")) {
        // SAFETY: 只清空已核对边界的常规内存，LA 复用同一套填充实现。
        unsafe { dst.write_bytes(0, len) };
        return;
    }
    if len >= 16 {
        let head = (8 - (dst as usize & 7)) & 7;
        for _ in 0..head {
            // SAFETY: within valid writable bounds.
            unsafe {
                dst.write(0);
                dst = dst.add(1);
            }
        }
        len -= head;
        let mut d = dst.cast::<u64>();
        while len >= 64 {
            // SAFETY: 8-byte aligned writable range of at least 64 bytes.
            unsafe {
                d.write_volatile(0);
                d.add(1).write_volatile(0);
                d.add(2).write_volatile(0);
                d.add(3).write_volatile(0);
                d.add(4).write_volatile(0);
                d.add(5).write_volatile(0);
                d.add(6).write_volatile(0);
                d.add(7).write_volatile(0);
                d = d.add(8);
            }
            len -= 64;
        }
        while len >= 8 {
            // SAFETY: 8-byte aligned writable range of at least 8 bytes.
            unsafe {
                d.write_volatile(0);
                d = d.add(1);
            }
            len -= 8;
        }
        dst = d.cast::<u8>();
    }
    while len > 0 {
        // SAFETY: remaining tail within valid writable bounds.
        unsafe {
            dst.write(0);
            dst = dst.add(1);
        }
        len -= 1;
    }
}
