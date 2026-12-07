// SPDX-License-Identifier: GPL-3.0-only
//! Bounded, volatile workspace for newly created files and directories.
use super::Metadata;
use super::{EINVAL, ENOENT, Result};
use alloc::vec::Vec;
use core::cell::{Ref, RefCell, RefMut, UnsafeCell};
use core::ops::Range;

pub(super) const BLOCK: usize = 4096;
const PAGE_COUNT: usize = 2048;
const MAX_FILE_PAGES: usize = 1024;
// A BusyBox applet installation populates several hundred directory entries.
pub(super) const SLOTS: usize = 512;
pub(super) const FIRST_INODE: u32 = u32::MAX - SLOTS as u32 + 1;
const ENOSPC: isize = -28;
const EFBIG: isize = -27;

#[repr(C, align(4096))]
struct Block(UnsafeCell<[u8; BLOCK]>);

/// Stable backing independent of the file tables. Each kernel transfers a
/// distinct static pool into its FileState once, before running any guest.
pub(crate) struct FilePages([Block; PAGE_COUNT]);

// SAFETY: a Ram owns exclusive access to the pool at construction; all later
// host access is serialized by its FileState, and the single guest hart is
// stopped while the kernel reads or writes a file. No slice escapes an I/O call.
unsafe impl Sync for FilePages {}

impl FilePages {
    pub(crate) const fn new() -> Self {
        Self([const { Block(UnsafeCell::new([0; BLOCK])) }; PAGE_COUNT])
    }

    fn edit<T>(&self, slot: usize, f: impl FnOnce(&mut [u8; BLOCK]) -> T) -> T {
        // SAFETY: the serialized access rule above covers the entire closure.
        unsafe { f(&mut *self.0[slot].0.get()) }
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
    slot: u16,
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
    pub(super) fn node(inode: u32) -> Self {
        debug_assert!(inode >= FIRST_INODE);
        Self((inode - FIRST_INODE) as usize)
    }
}

#[derive(Clone, Copy)]
struct Dentry {
    linked: bool,
    parent: u32,
    name_len: u8,
    name: [u8; 255],
}

impl Dentry {
    const EMPTY: Self = Self {
        linked: false,
        parent: 0,
        name_len: 0,
        name: [0; 255],
    };

    fn new(parent: u32, name: &[u8]) -> Result<Self> {
        let mut entry = Self {
            linked: true,
            parent,
            ..Self::EMPTY
        };
        entry.name_len = name.len().try_into().map_err(|_| EINVAL)?;
        entry.name[..name.len()].copy_from_slice(name);
        Ok(entry)
    }

    fn name(&self) -> &[u8] {
        &self.name[..usize::from(self.name_len)]
    }
}

struct Alias {
    inode: u32,
    location: Dentry,
}

struct Node {
    live: bool,
    location: Dentry,
    mode: u16,
    links: u16,
    uid: u32,
    gid: u32,
    size: usize,
    mapping_id: u64,
    mappings: usize,
    times: [(i64, u32); 3],
    // Zero is a hole. Nonzero entries are pool indices plus one.
    pages: [u16; MAX_FILE_PAGES],
}

impl Node {
    const EMPTY: Self = Self {
        live: false,
        location: Dentry::EMPTY,
        mode: 0,
        links: 0,
        uid: 0,
        gid: 0,
        size: 0,
        mapping_id: 0,
        mappings: 0,
        times: [(0, 0); 3],
        pages: [0; MAX_FILE_PAGES],
    };

    // A mapped writer can touch bytes after EOF in the final partial page.
    // If ftruncate or a sparse write later exposes those bytes, the new file
    // region must read as zero regardless of what its old padding held.
    fn zero_growth_gap(&self, pool: &FilePages, end: usize) {
        let within = self.size % BLOCK;
        if within == 0 || end <= self.size {
            return;
        }
        let page = self.pages[self.size / BLOCK];
        if page != 0 {
            let count = (end - self.size).min(BLOCK - within);
            pool.edit(usize::from(page - 1), |data| {
                data[within..within + count].fill(0)
            });
        }
    }

    fn reserve_pages(
        &mut self,
        pages: Range<usize>,
        allocated: &mut [bool; PAGE_COUNT],
        pool: &FilePages,
    ) -> Result<()> {
        let missing = self.pages[pages.clone()]
            .iter()
            .filter(|&&page| page == 0)
            .count();
        if missing == 0 {
            return Ok(());
        }
        // Check the entire request first. A failed reservation leaves file
        // size, contents and existing page pins unchanged.
        if allocated.iter().filter(|&&used| !used).count() < missing {
            return Err(ENOSPC);
        }
        let mut free = allocated.iter_mut().enumerate().filter(|(_, used)| !**used);
        for entry in self.pages[pages].iter_mut().filter(|page| **page == 0) {
            let (slot, used) = free.next().expect("free pages counted above");
            pool.edit(slot, |data| data.fill(0));
            *used = true;
            *entry = slot as u16 + 1;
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
    /// The caller must serialize every access to this workspace.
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

pub(super) struct Ram {
    nodes: [Node; SLOTS],
    aliases: Vec<Option<Alias>>,
    allocated: [bool; PAGE_COUNT],
    pool: &'static FilePages,
    pins: [u32; PAGE_COUNT],
    retired: [bool; PAGE_COUNT],
    // Only immutable disk pages use this cache. Writable temporary files use
    // their native node page table for both syscalls and hardware mappings.
    disk_keys: [Option<(u32, u64)>; PAGE_COUNT],
    generation: u64,
    next_mapping_id: u64,
}

impl Ram {
    pub(super) const fn new(pool: &'static mut FilePages) -> Self {
        Self {
            nodes: [const { Node::EMPTY }; SLOTS],
            aliases: Vec::new(),
            allocated: [false; PAGE_COUNT],
            pool,
            pins: [0; PAGE_COUNT],
            retired: [false; PAGE_COUNT],
            disk_keys: [None; PAGE_COUNT],
            generation: 0,
            next_mapping_id: 0,
        }
    }

    pub(super) fn memory(&self) -> super::memory::MemoryPages {
        let used = self.allocated.iter().filter(|&&used| used).count();
        // A disk-backed entry exists only while its physical page is pinned.
        // The other allocated pages hold mutable RAM files, including unlinked
        // files kept alive by descriptors or mappings.
        let disk_pages = self.disk_keys.iter().filter(|key| key.is_some()).count();
        super::memory::MemoryPages {
            total: self.allocated.len(),
            free: self.allocated.len() - used,
            shared: used - disk_pages,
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
        self.pins.fill(0);
        self.retired.fill(false);
        self.disk_keys.fill(None);
        self.allocated.fill(false);
        self.aliases.clear();
        for node in &mut self.nodes {
            *node = Node::EMPTY;
        }
    }

    const fn inode(index: usize) -> u32 {
        FIRST_INODE + index as u32
    }

    fn index(inode: u32) -> Result<usize> {
        inode
            .checked_sub(FIRST_INODE)
            .map(|index| index as usize)
            .ok_or(EINVAL)
    }

    fn get(&self, inode: u32) -> Result<&Node> {
        let node = &self.nodes[Self::index(inode)?];
        node.live.then_some(node).ok_or(ENOENT)
    }

    pub(super) fn entry(&self, parent: u32, name: &[u8]) -> Option<Entry> {
        let matches =
            |entry: &Dentry| entry.linked && entry.parent == parent && entry.name() == name;
        self.nodes
            .iter()
            .position(|node| matches(&node.location))
            .map(Entry)
            .or_else(|| {
                self.aliases
                    .iter()
                    .position(|alias| alias.as_ref().is_some_and(|alias| matches(&alias.location)))
                    .map(|index| Entry(index + SLOTS))
            })
    }

    pub(super) fn child(&self, parent: u32, name: &[u8]) -> Option<u32> {
        let Entry(index) = self.entry(parent, name)?;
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
            .iter()
            .enumerate()
            .skip(start)
            .map(|(index, node)| (index, Self::inode(index), node.mode, &node.location));
        let aliases = self
            .aliases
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
        self.check_parent(parent)?;
        let location = Dentry::new(parent, name)?;
        let index = self
            .nodes
            .iter()
            .position(|node| !node.live)
            .ok_or(ENOSPC)?;
        let node = &mut self.nodes[index];
        node.live = true;
        node.location = location;
        node.mode = mode;
        node.links = 1;
        node.times = [now.unwrap_or_default(); 3];
        Ok(Self::inode(index))
    }

    pub(super) fn link(
        &mut self,
        inode: u32,
        parent: u32,
        name: &[u8],
        now: Option<(i64, u32)>,
    ) -> Result<()> {
        self.check_parent(parent)?;
        let links = self.get(inode)?.links;
        if links == 0 {
            return Err(ENOENT);
        }
        let links = links.checked_add(1).ok_or(-31isize)?; // EMLINK
        let alias = Alias {
            inode,
            location: Dentry::new(parent, name)?,
        };
        let node = &mut self.nodes[Self::index(inode)?];
        if let Some(slot) = self.aliases.iter_mut().find(|slot| slot.is_none()) {
            *slot = Some(alias);
        } else {
            self.aliases.try_reserve(1).map_err(|_| ENOSPC)?;
            self.aliases.push(Some(alias));
        }
        node.links = links;
        if let Some(now) = now {
            node.times[2] = now;
        }
        Ok(())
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
        *self.entry_mut(entry) = location;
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
        let source_name = *self.entry_mut(source);
        let target_name = *self.entry_mut(target);
        *self.entry_mut(source) = target_name;
        *self.entry_mut(target) = source_name;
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
        let Entry(index) = entry;
        let inode = if index < SLOTS {
            Self::inode(index)
        } else {
            self.aliases[index - SLOTS]
                .as_ref()
                .expect("live alias")
                .inode
        };
        let location = self.entry_mut(entry);
        if !location.linked {
            return Err(ENOENT);
        }
        location.linked = false;
        self.nodes[Self::index(inode)?].links -= 1;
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
        Some(parent)
    }

    pub(super) fn collect(&mut self, inode: u32) -> Option<u32> {
        let index = Self::index(inode).ok()?;
        if self
            .nodes
            .iter()
            .any(|node| node.live && node.location.parent == inode)
            || self
                .aliases
                .iter()
                .flatten()
                .any(|alias| alias.location.parent == inode)
        {
            return None;
        }
        let node = &mut self.nodes[index];
        if node.live && !node.location.linked && node.links == 0 && node.mappings == 0 {
            if node
                .pages
                .iter()
                .any(|&p| p != 0 && self.pins[usize::from(p - 1)] != 0)
            {
                return None;
            }
            let parent = node.location.parent;
            for &page in &node.pages {
                if page != 0 {
                    self.allocated[usize::from(page - 1)] = false;
                }
            }
            *node = Node::EMPTY;
            return Some(parent);
        }
        None
    }

    pub(super) fn metadata(&self, inode: u32) -> Result<Metadata> {
        let node = self.get(inode)?;
        let is_dir = node.mode & 0xf000 == 0x4000;
        let links = if is_dir && node.location.linked {
            2 + self.children(inode, 0).filter(|entry| entry.2 == 4).count() as u16
        } else {
            node.links
        };
        Ok(Metadata {
            inode,
            mode: node.mode,
            size: node.size as u64,
            uid: node.uid,
            gid: node.gid,
            links,
            blocks: node.pages.iter().filter(|&&page| page != 0).count() as u64 * 8,
            atime: node.times[0],
            mtime: node.times[1],
            ctime: node.times[2],
        })
    }

    pub(super) fn chmod(&mut self, inode: u32, mode: u16, now: Option<(i64, u32)>) -> Result<()> {
        self.get(inode)?;
        let node = &mut self.nodes[Self::index(inode)?];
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
        let node = &mut self.nodes[Self::index(inode)?];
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
        let times = &mut self.nodes[Self::index(inode)?].times;
        for (time, update) in times.iter_mut().zip(updates) {
            if let Some(value) = update {
                *time = value;
            }
        }
        times[2] = changed;
        Ok(())
    }

    pub(super) fn read(&self, inode: u32, offset: u64, output: &mut [u8]) -> Result<usize> {
        let node = self.get(inode)?;
        let offset = usize::try_from(offset).map_err(|_| EINVAL)?;
        let len = output.len().min(node.size.saturating_sub(offset));
        let mut done = 0;
        while done < len {
            let position = offset + done;
            let within = position % BLOCK;
            let count = (BLOCK - within).min(len - done);
            let page = node.pages[position / BLOCK];
            let bytes = &mut output[done..done + count];
            if page == 0 {
                bytes.fill(0);
            } else {
                self.pool.edit(usize::from(page - 1), |data| {
                    bytes.copy_from_slice(&data[within..within + count])
                });
            }
            done += count;
        }
        Ok(len)
    }

    pub(super) fn write(&mut self, inode: u32, offset: u64, input: &[u8]) -> Result<usize> {
        self.get(inode)?;
        if input.is_empty() {
            return Ok(0);
        }
        let Some(end) = offset.checked_add(input.len() as u64) else {
            return Err(EFBIG);
        };
        if end > (MAX_FILE_PAGES * BLOCK) as u64 {
            return Err(EFBIG);
        }
        let offset = offset as usize;
        let end = end as usize;
        let node = &mut self.nodes[Self::index(inode)?];
        node.reserve_pages(
            offset / BLOCK..end.div_ceil(BLOCK),
            &mut self.allocated,
            self.pool,
        )?;
        node.zero_growth_gap(self.pool, offset);
        let mut done = 0;
        while done < input.len() {
            let position = offset + done;
            let within = position % BLOCK;
            let count = (BLOCK - within).min(input.len() - done);
            let page = node.pages[position / BLOCK];
            self.pool.edit(usize::from(page - 1), |data| {
                data[within..within + count].copy_from_slice(&input[done..done + count])
            });
            done += count;
        }
        node.size = node.size.max(end);
        Ok(input.len())
    }

    pub(super) fn fallocate(
        &mut self,
        inode: u32,
        range: Range<u64>,
        keep_size: bool,
        now: Option<(i64, u32)>,
    ) -> Result<()> {
        if range.end > (MAX_FILE_PAGES * BLOCK) as u64 {
            return Err(EFBIG);
        }
        self.get(inode)?;
        let node = &mut self.nodes[Self::index(inode)?];
        let end = range.end as usize;
        node.reserve_pages(
            range.start as usize / BLOCK..end.div_ceil(BLOCK),
            &mut self.allocated,
            self.pool,
        )?;
        if !keep_size && end > node.size {
            node.zero_growth_gap(self.pool, end);
            node.size = end;
            if let Some(now) = now {
                node.times[1] = now;
            }
        }
        if let Some(now) = now {
            node.times[2] = now;
        }
        Ok(())
    }

    /// Return the mapped file identity and beginning of the invalidated
    /// range. Detached pages with pins remain unavailable for reuse until
    /// the VM has revoked each leaf and released its resident reference.
    pub(super) fn truncate(&mut self, inode: u32, size: u64) -> Result<Option<(u64, usize)>> {
        self.get(inode)?;
        if size > (MAX_FILE_PAGES * BLOCK) as u64 {
            return Err(EFBIG);
        }
        let size = size as usize;
        let node = &mut self.nodes[Self::index(inode)?];
        let first = size.div_ceil(BLOCK);
        let invalidation = if size < node.size {
            for page in &mut node.pages[first..] {
                if *page != 0 {
                    let slot = usize::from(*page - 1);
                    if self.pins[slot] == 0 {
                        self.allocated[slot] = false;
                    } else {
                        self.retired[slot] = true;
                    }
                    *page = 0;
                }
            }
            if !size.is_multiple_of(BLOCK) {
                let page = node.pages[size / BLOCK];
                if page != 0 {
                    self.pool
                        .edit(usize::from(page - 1), |data| data[size % BLOCK..].fill(0));
                }
            }
            (node.mappings != 0).then_some((node.mapping_id, first * BLOCK))
        } else {
            None
        };
        node.zero_growth_gap(self.pool, size);
        node.size = size;
        Ok(invalidation)
    }

    fn pin(&mut self, inode: u32, slot: usize) -> FilePage {
        // The number of live PTEs is bounded by the suite VM arenas/tasks.
        self.pins[slot] = self.pins[slot].checked_add(1).expect("file map refcount");
        FilePage {
            #[cfg(test)]
            may_write: false,
            inode,
            slot: slot as u16,
            generation: self.generation,
            address: self.pool.0[slot].0.get().expose_provenance(),
        }
    }

    #[cfg(any(target_arch = "riscv64", target_arch = "loongarch64"))]
    pub(super) fn file_size(&self, inode: u32) -> u64 {
        self.get(inode).expect("live mapped inode").size as u64
    }

    #[cfg(any(target_arch = "riscv64", target_arch = "loongarch64"))]
    pub(super) fn retain_mapping(&mut self, inode: u32) -> Result<u64> {
        let node = &mut self.nodes[Self::index(inode)?];
        if node.mapping_id == 0 {
            self.next_mapping_id = self.next_mapping_id.checked_add(1).ok_or(-12isize)?;
            node.mapping_id = self.next_mapping_id;
        }
        node.mappings += 1;
        Ok(node.mapping_id)
    }

    #[cfg(any(target_arch = "riscv64", target_arch = "loongarch64"))]
    pub(super) fn release_mapping(&mut self, inode: u32, identity: u64) -> bool {
        let node = &mut self.nodes[Self::index(inode).expect("mapped inode")];
        if node.mapping_id != identity {
            return false; // A retired case cannot release a reused inode.
        }
        node.mappings -= 1;
        node.mappings == 0
    }

    pub(super) fn map_ram(&mut self, inode: u32, position: usize) -> Result<FilePage> {
        let entry = &mut self.nodes[Self::index(inode)?].pages[position / BLOCK];
        if *entry == 0 {
            let slot = self
                .allocated
                .iter()
                .position(|&used| !used)
                .ok_or(ENOSPC)?;
            self.pool.edit(slot, |data| data.fill(0));
            self.allocated[slot] = true;
            *entry = slot as u16 + 1;
        }
        let slot = usize::from(*entry - 1);
        Ok(self.pin(inode, slot))
    }

    pub(super) fn map_disk(
        &mut self,
        inode: u32,
        position: u64,
        read: impl FnOnce(&mut [u8; BLOCK]) -> Result<()>,
    ) -> Result<FilePage> {
        let key = Some((inode, position));
        if let Some(slot) = self.disk_keys.iter().position(|&entry| entry == key) {
            return Ok(self.pin(inode, slot));
        }
        let slot = self
            .allocated
            .iter()
            .position(|&used| !used)
            .ok_or(-12isize)?;
        self.pool.edit(slot, |data| {
            data.fill(0);
            read(data)
        })?;
        self.allocated[slot] = true;
        self.disk_keys[slot] = key;
        Ok(self.pin(inode, slot))
    }

    #[cfg(any(test, target_arch = "riscv64"))]
    pub(super) fn retain(&mut self, page: FilePage) {
        assert_eq!(self.generation, page.generation);
        self.pin(page.inode, usize::from(page.slot));
    }

    pub(super) fn release(&mut self, page: FilePage) -> Option<u32> {
        if page.generation != self.generation {
            return None;
        }
        let slot = usize::from(page.slot);
        self.pins[slot] = self.pins[slot].checked_sub(1).expect("mapped file page");
        if self.pins[slot] != 0 {
            return None;
        }
        let retired = core::mem::take(&mut self.retired[slot]);
        if self.disk_keys[slot].take().is_some() || retired {
            self.allocated[slot] = false;
        }
        Some(page.inode)
    }
}
