//! Single-hart LoongArch paging and device address translation for QEMU virt.
#[cfg(target_arch = "loongarch64")]
use core::arch::asm;
use core::ptr::NonNull;
#[cfg(feature = "la-suite")]
use core::sync::atomic::{AtomicUsize, Ordering::Relaxed};

#[cfg(feature = "la-suite")]
static USER_RAM_BASE: AtomicUsize = AtomicUsize::new(0);
#[cfg(feature = "la-suite")]
static USER_RAM_END: AtomicUsize = AtomicUsize::new(0);
#[cfg(feature = "la-suite")]
pub(crate) fn set_user_high_ram(base: usize, end: usize) {
    USER_RAM_BASE.store(base, Relaxed);
    USER_RAM_END.store(end, Relaxed);
}

fn user_address(backing: NonNull<u8>, bytes: usize) -> Option<u64> {
    #[cfg(feature = "la-suite")]
    {
        let start = backing.as_ptr().addr();
        let end = start.checked_add(bytes)?;
        if start >= USER_RAM_BASE.load(Relaxed) && end <= USER_RAM_END.load(Relaxed) {
            return Some(start as u64);
        }
    }
    dma_address(backing, bytes)
}

pub const PAGE_SIZE: usize = 4096;
pub const ECAM: usize = 0x2000_0000;
pub const PCI_MMIO: usize = 0x4000_0000;
pub const PCI_MMIO_END: usize = 0x8000_0000;
const MMIO_WINDOW: usize = 0x8000_0000_0000_0000;
const LOW_RAM_START: usize = 0x20_0000;
const LOW_RAM_END: usize = 0x1000_0000;
const ENTRIES: usize = PAGE_SIZE / size_of::<u64>();
const PAGE_MASK: usize = PAGE_SIZE - 1;
pub(crate) const USER_VA_BITS: usize = 39; // Three 9-bit levels and a 12-bit offset.
pub(crate) const USER_END: usize = 1 << USER_VA_BITS;
pub(super) const PTE_VALID_USER: u64 = 1 | (3 << 2); // MAT=0, matching the kernel RAM window.
const PTE_DIRTY: u64 = 1 << 1;
const PTE_NR: u64 = 1 << 61;
const PTE_NX: u64 = 1 << 62;

/// Map a range from the host bridge's ECAM or PCI MMIO aperture through DMW1.
pub fn device_address(physical: usize, bytes: usize) -> Option<NonNull<u8>> {
    // 整个区间必须落在同一个设备窗口内。这里生成的地址供 CPU 访问寄存器，
    // 设备队列需要的总线地址由 dma_address 单独校验。
    let end = physical.checked_add(bytes)?;
    if bytes == 0
        || !((physical >= ECAM && end <= ECAM + 0x0800_0000)
            || (physical >= PCI_MMIO && end <= PCI_MMIO_END))
    {
        return None;
    }
    NonNull::new((MMIO_WINDOW | physical) as *mut u8)
}

/// Translate a range in the low RAM identity window to a PCI DMA address.
/// The owner must reserve the whole contiguous allocation until DMA stops.
pub fn dma_address(kernel: NonNull<u8>, bytes: usize) -> Option<u64> {
    let start = kernel.as_ptr().addr();
    let end = start.checked_add(bytes)?;
    (bytes != 0 && start >= LOW_RAM_START && end <= LOW_RAM_END).then_some(start as u64)
}

#[repr(C, align(4096))]
pub struct Table([u64; ENTRIES]);

impl Table {
    pub const EMPTY: Self = Self([0; ENTRIES]);
}

fn access_bits(readable: bool, writable: bool, executable: bool) -> u64 {
    (if readable { 0 } else { PTE_NR })
        | (if writable { PTE_DIRTY } else { 0 })
        | (if executable { 0 } else { PTE_NX })
}

// The high anonymous window can be much larger than physical RAM. Only
// transient translations use the ring. VmLayout and Pages own all backing.
#[cfg(feature = "la-suite")]
pub(crate) const SPARSE_LEAVES: usize = 256;
#[cfg(feature = "la-suite")]
struct SparseLeaves {
    range: core::ops::Range<usize>,
    next: usize,
    // Flat parent slot in tables. Zero denotes an unused slot, since a
    // level-one directory is never table 0 (the root).
    parent: [u32; SPARSE_LEAVES],
}

// Keep one bit per eight PTEs for the first few tables used on almost
// every image switch. Larger address spaces retain the full clear fallback.
#[cfg(feature = "la-suite")]
const TRACKED_TABLES: usize = 32;
#[cfg(feature = "la-suite")]
const BLOCK_ENTRIES: usize = ENTRIES / u64::BITS as usize;

// Memory translations never outlive the boot hart's ASID generation.
// All user leaves are non-global. Each root retains its tag when parked,
// but a changed PTE or an unexpected PC still requires a cold entry.
#[cfg(feature = "la-suite")]
#[derive(Clone, Copy, Default)]
struct Translation {
    root: usize,
    serial: usize,
    continuation: Option<usize>,
}

#[cfg(feature = "la-suite")]
#[derive(Default)]
pub(super) struct Asids {
    issued: usize,
    current: usize,
}

#[cfg(feature = "la-suite")]
impl Asids {
    pub const NEW: Self = Self {
        issued: 0,
        current: 0,
    };

    /// Return the new CSR value, if any, and whether every TLB entry
    /// must be invalidated before reuse. Reserve ASID 0 for the fallback.
    pub fn enter(
        &mut self,
        space: &AddressSpace<'_>,
        pc: usize,
        width: usize,
    ) -> (Option<usize>, bool) {
        let mut entry = space.translation.get();
        let changed = space.needs_flush(entry.root);
        if width != 10 || self.issued >= usize::MAX - 2 {
            // An unknown platform or exhausted serial uses no tagged entries.
            self.current = 0;
            space.translation.set(Translation::default());
            return (Some(0), true);
        }
        let mut flush = false;
        // 页表根地址相同也可能已重建映射。只有页表、返回点和代次都匹配才复用标签。
        // 低十位回绕时须清空旧翻译并跳过保留的 ASID 0。
        if changed || entry.continuation != Some(pc) || entry.serial >> 10 != self.issued >> 10 {
            self.issued += 1;
            if self.issued & 1023 == 0 {
                flush = true;
                self.issued += 1;
            }
            entry.root = space.physical;
            entry.serial = self.issued;
        }
        entry.continuation = None;
        space.translation.set(entry);
        let change = self.current != entry.serial;
        self.current = entry.serial;
        (change.then_some(entry.serial & 1023), flush)
    }
}

/// Tables remain at stable physical addresses in caller-owned RAM.
pub struct AddressSpace<'a> {
    tables: &'a mut [Table],
    physical: usize,
    used: usize,
    // Unlike the TLB dirty flag these bits survive clear() until the
    // corresponding physical table is actually recycled.
    #[cfg(feature = "la-suite")]
    touched: [u64; TRACKED_TABLES],
    #[cfg(feature = "la-suite")]
    sparse: Option<SparseLeaves>,
    #[cfg(feature = "la-suite")]
    dirty: core::cell::Cell<bool>,
    #[cfg(feature = "la-suite")]
    translation: core::cell::Cell<Translation>,
    // Physical frames checked for writable aliases. The executable VA
    // and actual instruction words are still checked on every dispatch.
    #[cfg(feature = "la-nx-guard")]
    immutable: [core::cell::Cell<usize>; 16],
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MapError {
    Address,
    AlreadyMapped,
    NotMapped,
    OutOfTables,
}

impl<'a> AddressSpace<'a> {
    pub fn new(tables: &'a mut [Table]) -> Result<Self, MapError> {
        let bytes = core::mem::size_of_val(tables);
        let start = NonNull::new(tables.as_mut_ptr().cast()).ok_or(MapError::Address)?;
        let physical = dma_address(start, bytes).ok_or(MapError::Address)? as usize;
        Ok(Self::in_ram(tables, physical))
    }

    // 页表只能放在 PLV0 恒等映射且由内核独占的内存中。
    fn in_ram(tables: &'a mut [Table], physical: usize) -> Self {
        tables[0] = Table::EMPTY;
        Self {
            tables,
            physical,
            used: 1,
            #[cfg(feature = "la-suite")]
            touched: [u64::MAX; TRACKED_TABLES],
            #[cfg(feature = "la-suite")]
            sparse: None,
            #[cfg(feature = "la-suite")]
            dirty: core::cell::Cell::new(true),
            #[cfg(feature = "la-suite")]
            translation: core::cell::Cell::default(),
            #[cfg(feature = "la-nx-guard")]
            immutable: core::array::from_fn(|_| core::cell::Cell::new(0)),
        }
    }

    /// # Safety
    /// 调用方必须独占这块经设备树确认的高端物理内存，直至该页表不再使用。
    #[cfg(feature = "la-suite")]
    pub(crate) unsafe fn high_root(tables: &'a mut [Table]) -> Self {
        let physical = tables.as_ptr().addr();
        let user_end = USER_RAM_END.load(Relaxed);
        assert!(!tables.is_empty() && user_end != 0 && physical >= user_end);
        Self::in_ram(tables, physical)
    }

    #[cfg(feature = "la-suite")]
    pub(super) fn needs_flush(&self, previous: usize) -> bool {
        self.dirty.replace(false) || previous != self.physical
    }

    #[cfg(feature = "la-suite")]
    pub(super) fn allow_continuation(&self, pc: usize) {
        let mut entry = self.translation.get();
        entry.continuation = Some(pc);
        self.translation.set(entry);
    }

    // 根表仍占用第一个表页。清空根目录项后从第二页开始复用下级表，
    // 同时丢弃稀疏叶表的父项记录，否则新映射会沿用上个空间的父子关系。
    /// Recycle every directory after stopping the previous user context.
    /// Each table is cleared on reuse. Flush before the next PLV3 entry.
    #[cfg(feature = "la-firstcase")]
    pub fn clear(&mut self) {
        #[cfg(feature = "la-suite")]
        self.dirty.set(true);
        self.reset_table(0);
        self.used = 1;
        #[cfg(feature = "la-suite")]
        if let Some(pool) = &mut self.sparse {
            // The ring fills sequentially. Before its first wrap only
            // the prefix is live, usually empty for short-lived children.
            if pool.parent[SPARSE_LEAVES - 1] != 0 {
                pool.parent.fill(0);
            } else {
                pool.parent[..pool.next].fill(0);
            }
            pool.next = 0;
        }
        #[cfg(feature = "la-nx-guard")]
        self.immutable.fill(core::cell::Cell::new(0));
    }

    #[cfg(target_arch = "loongarch64")]
    pub(super) fn root(&self) -> usize {
        self.physical
    }

    /// Map one PLV3 page. Kernel aliases for the same backing use MAT=0.
    ///
    /// # Safety
    /// The caller keeps a full aligned backing page alive while mapped, using
    /// ownership or a shared pin. No conflicting Rust references may remain
    /// live while a user can write the page through any mapping.
    #[cfg(all(feature = "la-platform", not(feature = "la-firstcase")))]
    pub unsafe fn map_user(
        &mut self,
        va: usize,
        backing: NonNull<u8>,
        writable: bool,
        executable: bool,
    ) -> Result<(), MapError> {
        // SAFETY: same backing ownership and alignment contract as map_user_access.
        unsafe { self.map_user_access(va, backing, true, writable, executable) }
    }

    /// Map one PLV3 page with independent read, write and execute permissions.
    ///
    /// # Safety
    /// Keep the complete, page-aligned backing pinned until the last mapping is removed.
    /// If any alias permits user writes, no conflicting Rust reference may span user execution.
    pub unsafe fn map_user_access(
        &mut self,
        va: usize,
        backing: NonNull<u8>,
        readable: bool,
        writable: bool,
        executable: bool,
    ) -> Result<(), MapError> {
        let pa = user_address(backing, PAGE_SIZE).ok_or(MapError::Address)?;
        if va == 0 || va >= USER_END || (va | pa as usize) & PAGE_MASK != 0 {
            return Err(MapError::Address);
        }
        let entry = &mut self.entries_to_map(va, 1)?[0];
        if *entry != 0 {
            return Err(MapError::AlreadyMapped);
        }
        *entry = pa | PTE_VALID_USER | access_bits(readable, writable, executable);
        #[cfg(feature = "la-nx-guard")]
        if writable {
            let slot = &self.immutable[pa as usize / PAGE_SIZE % self.immutable.len()];
            if slot.get() == pa as usize {
                slot.set(0);
            }
        }
        Ok(())
    }

    /// Map one packed ELF segment in an inactive address space. Walk each
    /// leaf table once, but retain every page's current mprotect flags.
    /// On error discard the partial image before entering PLV3.
    ///
    /// # Safety
    /// As for map_user_access for all flags.len() contiguous backing pages.
    #[cfg(feature = "la-firstcase")]
    pub(crate) unsafe fn map_image_pages(
        &mut self,
        mut va: usize,
        backing: NonNull<u8>,
        mut flags: &[u8],
    ) -> Result<(), MapError> {
        let bytes = flags
            .len()
            .checked_mul(PAGE_SIZE)
            .ok_or(MapError::Address)?;
        let mut pa = user_address(backing, bytes).ok_or(MapError::Address)?;
        if bytes == 0
            || va == 0
            || (va | pa as usize) & PAGE_MASK != 0
            || va.checked_add(bytes).is_none_or(|end| end > USER_END)
        {
            return Err(MapError::Address);
        }
        #[cfg(feature = "la-nx-guard")]
        if flags.iter().any(|access| access & 2 != 0) {
            self.immutable.fill(core::cell::Cell::new(0));
        }
        while !flags.is_empty() {
            let start = (va >> 12) & (ENTRIES - 1);
            let count = flags.len().min(ENTRIES - start);
            let entries = self.entries_to_map(va, count)?;
            for (entry, &access) in entries.iter_mut().zip(flags) {
                if *entry != 0 {
                    return Err(MapError::AlreadyMapped);
                }
                *entry = pa
                    | PTE_VALID_USER
                    | access_bits(access & 4 != 0, access & 2 != 0, access & 1 != 0);
                pa += PAGE_SIZE as u64;
            }
            flags = &flags[count..];
            va += count * PAGE_SIZE;
        }
        Ok(())
    }

    /// Only enable this for VMAs that the fault handler can reconstruct.
    /// The caller budgets directories separately from this leaf pool.
    #[cfg(feature = "la-suite")]
    pub(crate) fn reserve_sparse(&mut self, start: usize, len: usize) {
        assert!(self.used == 1 && self.tables.len() > SPARSE_LEAVES);
        assert!(self.tables.len() <= u32::MAX as usize / ENTRIES);
        assert!(start.is_multiple_of(1 << 30) && len.is_multiple_of(1 << 30));
        assert!(start <= USER_END && len <= USER_END - start);
        self.sparse = Some(SparseLeaves {
            range: start..start + len,
            next: 0,
            parent: [0; SPARSE_LEAVES],
        });
    }

    fn reset_table(&mut self, table: usize) {
        let entries = &mut self.tables[table].0;
        #[cfg(feature = "la-suite")]
        if let Some(bits) = self.touched.get_mut(table) {
            let mut pending = core::mem::take(bits);
            // First use may see arbitrary contents from a previous suite.
            if pending != u64::MAX {
                let (blocks, _) = entries.as_chunks_mut::<BLOCK_ENTRIES>();
                while pending != 0 {
                    blocks[pending.trailing_zeros() as usize].fill(0);
                    pending &= pending - 1;
                }
                return;
            }
        }
        entries.fill(0);
    }

    // Account for every zero -> nonzero transition, including directories.
    // Protection changes and removals only modify already tracked entries.
    #[cfg(feature = "la-suite")]
    #[inline]
    fn mark_entries(&mut self, table: usize, first: usize, count: usize) {
        debug_assert!(count > 0 && first + count <= ENTRIES);
        if let Some(bits) = self.touched.get_mut(table) {
            let left = first / BLOCK_ENTRIES;
            let right = (ENTRIES - first - count) / BLOCK_ENTRIES;
            *bits |= (u64::MAX << left) & (u64::MAX >> right);
        }
    }

    fn link_table(&mut self, parent: usize, index: usize, child: usize) {
        self.reset_table(child);
        #[cfg(feature = "la-suite")]
        self.mark_entries(parent, index, 1);
        self.tables[parent].0[index] = (self.physical + child * PAGE_SIZE) as u64;
    }

    fn entries_to_map(&mut self, va: usize, count: usize) -> Result<&mut [u64], MapError> {
        let first = (va >> 12) & (ENTRIES - 1);
        let table = self.ensure_leaf_table(va)?;
        // Mark the whole batch before exposing it. A duplicate halfway
        // through an ELF segment can leave a partially installed prefix.
        #[cfg(feature = "la-suite")]
        self.mark_entries(table, first, count);
        Ok(&mut self.tables[table].0[first..first + count])
    }

    #[cfg(feature = "la-suite")]
    fn sparse_leaf(&mut self, va: usize) -> Result<usize, MapError> {
        let root = (va >> 30) & (ENTRIES - 1);
        let dir = self.tables[0].0[root] as usize;
        let first = self.tables.len() - SPARSE_LEAVES;
        let dir = if dir == 0 {
            if self.used >= first {
                return Err(MapError::OutOfTables);
            }
            let dir = self.used;
            self.used += 1;
            self.link_table(0, root, dir);
            dir
        } else {
            (dir - self.physical) / PAGE_SIZE
        };
        let index = (va >> 21) & (ENTRIES - 1);
        let entry = self.tables[dir].0[index] as usize;
        if entry != 0 {
            return Ok((entry - self.physical) / PAGE_SIZE);
        }

        // PLV3 is stopped and ensure_leaf_table requested a TLB flush on
        // resume. Unlink the old translation before publishing its reuse.
        let pool = self.sparse.as_mut().unwrap();
        let i = pool.next;
        pool.next = (i + 1) % SPARSE_LEAVES;
        let old = pool.parent[i] as usize;
        if old != 0 {
            self.tables[old / ENTRIES].0[old % ENTRIES] = 0;
        }
        pool.parent[i] = (dir * ENTRIES + index) as u32;
        self.link_table(dir, index, first + i);
        Ok(first + i)
    }

    fn ensure_leaf_table(&mut self, va: usize) -> Result<usize, MapError> {
        #[cfg(feature = "la-suite")]
        self.dirty.set(true);
        let limit = self.tables.len();
        #[cfg(feature = "la-suite")]
        let limit = if let Some(pool) = &self.sparse {
            if pool.range.contains(&va) {
                return self.sparse_leaf(va);
            }
            limit - SPARSE_LEAVES
        } else {
            limit
        };
        let directory = self.tables[0].0[(va >> 30) & (ENTRIES - 1)] as usize;
        let needed = if directory == 0 {
            2
        } else {
            let index = (va >> 21) & (ENTRIES - 1);
            usize::from(self.tables[(directory - self.physical) / PAGE_SIZE].0[index] == 0)
        };
        if needed > limit - self.used {
            return Err(MapError::OutOfTables);
        }
        let mut table = 0;
        for shift in [30, 21] {
            let index = (va >> shift) & (ENTRIES - 1);
            let entry = self.tables[table].0[index] as usize;
            if entry == 0 {
                let next = self.used;
                self.link_table(table, index, next);
                self.used += 1;
                table = next;
            } else {
                table = (entry - self.physical) / PAGE_SIZE;
            }
        }
        Ok(table)
    }

    fn leaf_index(&self, va: usize) -> Result<(usize, usize), MapError> {
        if va == 0 || va >= USER_END || va & PAGE_MASK != 0 {
            return Err(MapError::Address);
        }
        let mut table = 0;
        for shift in [30, 21] {
            let index = (va >> shift) & (ENTRIES - 1);
            let entry = self.tables[table].0[index] as usize;
            if entry == 0 {
                return Err(MapError::NotMapped);
            }
            table = (entry - self.physical) / PAGE_SIZE;
        }
        let index = (va >> 12) & (ENTRIES - 1);
        if self.tables[table].0[index] == 0 {
            return Err(MapError::NotMapped);
        }
        Ok((table, index))
    }

    fn user_leaf(&mut self, va: usize) -> Result<&mut u64, MapError> {
        let (table, index) = self.leaf_index(va)?;
        Ok(&mut self.tables[table].0[index])
    }

    /// Reject writable data aliases. During a window the refill handler
    /// also masks writes through *all* executable mappings of this frame.
    /// The caller checks the actual bytes again before each new window.
    #[cfg(feature = "la-nx-guard")]
    pub(super) fn immutable_text(&self, pc: usize) -> Option<NonNull<u8>> {
        let backing = self.instruction_page(pc)?;
        let addr = backing.as_ptr().addr();
        let slot = &self.immutable[addr / PAGE_SIZE % self.immutable.len()];
        if slot.get() == addr {
            return Some(backing);
        }
        let mask = !(PTE_NR | PAGE_MASK as u64) | PTE_DIRTY;
        let writable = backing.as_ptr() as u64 | PTE_DIRTY | PTE_NX;
        if self.tables[..self.used]
            .iter()
            .any(|table| table.0.iter().any(|e| e & mask == writable))
        {
            return None;
        }
        slot.set(addr);
        Some(backing)
    }

    /// Fetch only aligned instructions from executable PLV3 mappings.
    #[cfg(feature = "la-suite")]
    pub(crate) fn user_code(&self, pc: usize) -> bool {
        pc.is_multiple_of(4)
            && self
                .leaf_index(pc & !PAGE_MASK)
                .is_ok_and(|(table, index)| {
                    self.tables[table].0[index] & (PTE_VALID_USER | PTE_NX) == PTE_VALID_USER
                })
    }

    #[cfg(feature = "la-nx-guard")]
    pub(super) fn instruction_page(&self, pc: usize) -> Option<NonNull<u8>> {
        let (table, index) = self.leaf_index(pc & !PAGE_MASK).ok()?;
        let pte = self.tables[table].0[index];
        if pc & 3 != 0 || pte & (PTE_VALID_USER | PTE_NX) != PTE_VALID_USER {
            return None;
        }
        let page = (pte & !PTE_NR) as usize & !PAGE_MASK;
        let ptr = NonNull::new(page as *mut u8)?;
        user_address(ptr, PAGE_SIZE)?;
        Some(ptr)
    }

    #[cfg(feature = "la-nx-guard")]
    pub(super) fn instruction(&self, pc: usize) -> Option<u32> {
        let page = self.instruction_page(pc)?.as_ptr();
        // SAFETY: map_user_access pins a full backing page. PLV3 is
        // stopped and an aligned 4-byte fetch cannot cross its end.
        Some(unsafe { page.add(pc & PAGE_MASK).cast::<u32>().read() })
    }

    /// Only expose live, owned user RAM. Preserve hardware protection
    /// faults for read-denied pages and for writes to clean/COW pages.
    #[cfg(feature = "la-nx-guard")]
    pub(super) fn data_byte(
        &self,
        va: usize,
        store: bool,
        require_nx: bool,
    ) -> Option<Result<NonNull<u8>, usize>> {
        let (table, index) = self.leaf_index(va & !PAGE_MASK).ok()?;
        let pte = self.tables[table].0[index];
        let required = PTE_VALID_USER | if require_nx { PTE_NX } else { 0 };
        if pte & required != required {
            return None;
        }
        if store && pte & PTE_DIRTY == 0 {
            return Some(Err(4)); // PME
        }
        if !store && pte & PTE_NR != 0 {
            return Some(Err(5)); // PNR
        }
        let page = (pte & !(PTE_NX | PTE_NR)) as usize & !PAGE_MASK;
        user_address(NonNull::new(page as *mut u8)?, PAGE_SIZE)?;
        Some(Ok(NonNull::new((page | (va & PAGE_MASK)) as *mut u8)?))
    }

    #[cfg(feature = "la-suite")]
    pub(crate) fn contains_user_page(&mut self, va: usize) -> bool {
        self.user_leaf(va).is_ok()
    }

    /// Change permissions while the address space is inactive; PLV3 resume
    /// flushes the TLB before using the tables again.
    #[allow(dead_code)] // Also used by future B address-space callers.
    pub fn protect_user(
        &mut self,
        va: usize,
        readable: bool,
        writable: bool,
        executable: bool,
    ) -> Result<(), MapError> {
        #[cfg(feature = "la-suite")]
        self.dirty.set(true);
        #[cfg(feature = "la-nx-guard")]
        if writable {
            self.immutable.fill(core::cell::Cell::new(0));
        }
        let entry = self.user_leaf(va)?;
        *entry =
            (*entry & !(PTE_DIRTY | PTE_NR | PTE_NX)) | access_bits(readable, writable, executable);
        Ok(())
    }

    /// Discard active-user leaves without allocating missing directories.
    /// A sparse reservation can include whole GiBs with no hardware tables.
    #[cfg(feature = "la-suite")]
    pub(crate) fn unmap_user_range(&mut self, range: core::ops::Range<usize>) {
        debug_assert!(
            range.end <= USER_END && range.start & PAGE_MASK == 0 && range.end & PAGE_MASK == 0
        );
        const SPAN: usize = ENTRIES * PAGE_SIZE;
        let mut va = range.start;
        while va < range.end {
            let next = ((va | (SPAN - 1)) + 1).min(range.end);
            let dir = self.tables[0].0[(va >> 30) & (ENTRIES - 1)] as usize;
            if dir != 0 {
                let table = self.tables[(dir - self.physical) / PAGE_SIZE].0
                    [(va >> 21) & (ENTRIES - 1)] as usize;
                if table != 0 {
                    let i = (va >> 12) & (ENTRIES - 1);
                    self.tables[(table - self.physical) / PAGE_SIZE].0
                        [i..i + (next - va) / PAGE_SIZE]
                        .fill(0);
                    self.dirty.set(true);
                }
            }
            va = next;
        }
    }

    /// Remove an inactive mapping. The owner still owns the backing page.
    #[allow(dead_code)] // Used by the suite VM and the platform probe.
    pub fn unmap_user(&mut self, va: usize) -> Result<(), MapError> {
        #[cfg(feature = "la-suite")]
        self.dirty.set(true);
        *self.user_leaf(va)? = 0;
        Ok(())
    }
}

/// Enable the PLV0 RAM/uncached-device windows and 4 KiB page translation.
/// Called once at boot before publishing any mapped pointers.
#[cfg(target_arch = "loongarch64")]
pub(super) fn enable() {
    const WALK: usize = 12 | (9 << 5) | (21 << 10) | (9 << 15) | (30 << 20) | (9 << 25);
    // SAFETY: the image, stack and early exception vector remain accessible
    // at the same aliases through DMW0. CRMD leaves interrupts disabled.
    unsafe {
        asm!(
            "csrwr {ram}, 0x180", "csrwr {mmio}, 0x181",
            "csrwr $zero, 0x182", "csrwr $zero, 0x183",
            "csrwr {walk}, 0x1c", "csrwr $zero, 0x1d",
            "csrwr {page_shift}, 0x1e", "csrwr $zero, 0x18",
            "csrwr $zero, 0x19", "csrwr $zero, 0x1a",
            "la.local {tmp}, __la_refill", "csrwr {tmp}, 0x88",
            "invtlb 0, $zero, $zero", "dbar 0", "ibar 0",
            "csrwr {mode}, 0x0", "ibar 0",
            ram = inout(reg) 1usize => _, mmio = inout(reg) (MMIO_WINDOW | 1) => _,
            walk = inout(reg) WALK => _, page_shift = inout(reg) 12usize => _,
            tmp = out(reg) _, mode = inout(reg) 16usize => _,
            options(nostack),
        );
    }
}

#[cfg(all(test, feature = "la-suite"))]
mod tests {
    use super::*;

    fn space(tables: &mut [Table]) -> AddressSpace<'_> {
        // Synthetic directory addresses are only used as table indices.
        AddressSpace {
            tables,
            physical: LOW_RAM_START,
            used: 1,
            #[cfg(feature = "la-suite")]
            touched: [u64::MAX; TRACKED_TABLES],
            #[cfg(feature = "la-suite")]
            sparse: None,
            #[cfg(feature = "la-suite")]
            dirty: core::cell::Cell::new(true),
            #[cfg(feature = "la-suite")]
            translation: core::cell::Cell::default(),
            #[cfg(feature = "la-nx-guard")]
            immutable: core::array::from_fn(|_| core::cell::Cell::new(0)),
        }
    }

    #[test]
    fn every_leaf_batch_marks_the_same_blocks_as_individual_entries() {
        let mut tables = [Table::EMPTY];
        let mut vm = space(&mut tables);
        for first in 0..ENTRIES {
            let mut expected = 0;
            for last in first..ENTRIES {
                expected |= 1u64 << (last / BLOCK_ENTRIES);
                vm.touched[0] = 0;
                vm.mark_entries(0, first, last - first + 1);
                assert_eq!(vm.touched[0], expected);
            }
        }
    }

    #[test]
    fn image_switch_recycles_only_populated_blocks() {
        let mut tables = [const { Table::EMPTY }; 6];
        let mut vm = space(&mut tables);
        let frame = NonNull::new(LOW_RAM_START as *mut u8).unwrap();
        // Synthetic mappings for an ELF, a stack, a restorer and heap.
        // No frame is dereferenced and PLV3 never runs.
        let text = 0x1_2000_0000;
        vm.clear();
        for _ in 0..3 {
            unsafe {
                vm.map_image_pages(text, frame, &[5; 384]).unwrap();
                vm.map_user_access(0x9f000, frame, true, true, false)
                    .unwrap();
                vm.map_user_access(0xa0000, frame, true, false, true)
                    .unwrap();
                vm.map_image_pages(0x400000, frame, &[6; 32]).unwrap();
            }
            // One root block, two directory blocks, two stack/restorer
            // blocks, 48 text blocks and four heap blocks.
            assert_eq!(vm.used, 6);
            let blocks: u32 = vm.touched[..vm.used].iter().map(|m| m.count_ones()).sum();
            assert_eq!(blocks, 1 + 2 + 2 + 48 + 4);
            vm.clear();
            assert!(!vm.contains_user_page(text));
            assert!(!vm.contains_user_page(0x9f000));
        }
    }

    #[test]
    fn reused_tables_match_fresh_tables_after_partial_maps_and_slot_changes() {
        // Include untracked tables and initially nonzero storage. Alternate
        // short and long images so leaves can become directories and a
        // previous child table can stay unused for several switches.
        let storage = || {
            (0..TRACKED_TABLES + 12)
                .map(|_| Table([u64::MAX; ENTRIES]))
                .collect::<Vec<_>>()
        };
        let mut tables = storage();
        let mut vm = space(&mut tables);
        let frame = NonNull::new(LOW_RAM_START as *mut u8).unwrap();
        for (round, count) in [36, 1, 4, 33, 2, 36].into_iter().enumerate() {
            vm.clear();
            let mut clean = storage();
            let mut fresh = space(&mut clean);
            fresh.clear();
            let map = |space: &mut AddressSpace<'_>| {
                for i in 0..count {
                    let root = (round * 83 + i / (9 + round)) % ENTRIES;
                    let dir = (511 + round * 13 - i) % ENTRIES;
                    let base = (root << 30) | (dir << 21);
                    let first = if i % 2 == 0 { 0 } else { ENTRIES - 25 };
                    let start = base + first * PAGE_SIZE;
                    let last = start + 24 * PAGE_SIZE;
                    // SAFETY: synthetic frame addresses are never dereferenced.
                    unsafe {
                        space
                            .map_user_access(last, frame, true, false, false)
                            .unwrap();
                        assert_eq!(
                            space.map_image_pages(start, frame, &[5; 25]),
                            Err(MapError::AlreadyMapped)
                        );
                    }
                    space.protect_user(start, true, true, false).unwrap();
                    space.unmap_user(last).unwrap();
                    assert!(space.contains_user_page(last - PAGE_SIZE));
                }
            };
            map(&mut vm);
            map(&mut fresh);
            assert_eq!(vm.used, fresh.used);
            for i in 0..vm.used {
                assert_eq!(
                    vm.tables[i].0, fresh.tables[i].0,
                    "round {round}, table {i}"
                );
            }
        }
    }

    #[test]
    fn high_leaf_reuse_preserves_low_mappings_and_unlinks_previous_parent() {
        let mut tables: Vec<_> = (0..SPARSE_LEAVES + 6).map(|_| Table::EMPTY).collect();
        let mut vm = space(&mut tables);
        let high = 1usize << 38;
        vm.reserve_sparse(high, 2 << 30);
        let frame = NonNull::new(LOW_RAM_START as *mut u8).unwrap();
        let low = PAGE_SIZE;
        let map = |space: &mut AddressSpace<'_>, va| {
            // SAFETY: synthetic page numbers only, the guest is never entered.
            unsafe {
                space
                    .map_user_access(va, frame, true, false, false)
                    .unwrap()
            }
        };
        map(&mut vm, low);
        for i in 0..SPARSE_LEAVES {
            map(&mut vm, high + (i << 21));
        }
        assert!(vm.contains_user_page(high));
        let root = vm.physical;
        assert!(vm.needs_flush(root));
        let next = high + (1 << 30);
        map(&mut vm, next);
        assert!(vm.needs_flush(root));
        assert!(!vm.contains_user_page(high));
        assert!(vm.contains_user_page(low));
        assert!(vm.contains_user_page(high + (2 << 20)));
        assert!(vm.contains_user_page(next));
        map(&mut vm, next + PAGE_SIZE);
        vm.unmap_user_range(high..next + PAGE_SIZE);
        assert!(!vm.contains_user_page(next));
        assert!(vm.contains_user_page(next + PAGE_SIZE));
        assert!(vm.contains_user_page(low));
        vm.clear();
        assert_eq!(vm.sparse.as_ref().unwrap().parent, [0; SPARSE_LEAVES]);
        map(&mut vm, next);
        assert!(!vm.contains_user_page(next + PAGE_SIZE));
        assert!(!vm.contains_user_page(low));
        vm.clear();
        assert_eq!(vm.sparse.as_ref().unwrap().parent, [0; SPARSE_LEAVES]);
        map(&mut vm, low);
        assert!(!vm.contains_user_page(next));
    }

    #[test]
    fn tagged_roots_need_continuations_and_never_survive_wrap() {
        let mut a = [Table::EMPTY];
        let mut b = [Table::EMPTY];
        let one = space(&mut a);
        let mut two = space(&mut b);
        two.physical += PAGE_SIZE;
        let mut tags = Asids::NEW;
        assert_eq!(tags.enter(&one, 100, 10), (Some(1), false));
        one.allow_continuation(104);
        assert_eq!(tags.enter(&one, 104, 10), (None, false));
        one.allow_continuation(108);
        assert_eq!(tags.enter(&two, 200, 10), (Some(2), false));
        two.allow_continuation(204);
        assert_eq!(tags.enter(&one, 108, 10), (Some(1), false));
        assert_eq!(tags.enter(&one, 108, 10), (Some(3), false));
        one.allow_continuation(112);
        assert_eq!(tags.enter(&one, 116, 10), (Some(4), false));
        two.clear();
        assert_eq!(tags.enter(&two, 204, 10), (Some(5), false));
        two.allow_continuation(208);
        for id in 6..=1023 {
            assert_eq!(tags.enter(&one, 100, 10), (Some(id), false));
        }
        assert_eq!(tags.enter(&one, 100, 10), (Some(1), true));
        assert_eq!(tags.enter(&two, 208, 10), (Some(2), false));
        two.allow_continuation(212);
        assert_eq!(tags.enter(&two, 212, 8), (Some(0), true));
        assert_eq!(tags.enter(&one, 100, 8), (Some(0), true));
    }

    #[test]
    fn reuse_only_unmodified_translations() {
        let mut tables = [const { Table::EMPTY }; 3];
        let mut vm = space(&mut tables);
        let root = vm.physical;
        assert!(vm.needs_flush(root)); // recycled root
        assert!(!vm.needs_flush(root));
        assert!(vm.needs_flush(root + PAGE_SIZE));
        let low = NonNull::new(LOW_RAM_START as *mut u8).unwrap();
        // Only synthetic addresses are installed, never dereferenced.
        unsafe {
            vm.map_user_access(PAGE_SIZE, low, true, true, false)
                .unwrap()
        };
        assert!(vm.needs_flush(root));
        assert!(vm.contains_user_page(PAGE_SIZE));
        assert!(!vm.needs_flush(root));
        vm.protect_user(PAGE_SIZE, true, false, true).unwrap();
        assert!(vm.needs_flush(root));
        vm.unmap_user(PAGE_SIZE).unwrap();
        assert!(vm.needs_flush(root));
        // The first leaf is committed before a new directory fails.
        let va = (1 << 21) - PAGE_SIZE;
        assert_eq!(
            unsafe { vm.map_image_pages(va, low, &[4, 6]) },
            Err(MapError::OutOfTables)
        );
        assert!(vm.contains_user_page(va));
        assert!(vm.needs_flush(root));
        vm.clear();
        assert!(vm.needs_flush(root));
        assert!(!vm.contains_user_page(va));
    }

    #[test]
    fn segment_matches_individual_leaves_across_both_levels() {
        let mut image = [const { Table::EMPTY }; 8];
        let base = NonNull::from(&mut image).cast::<u8>();
        let start = base.as_ptr().addr();
        set_user_high_ram(start, start + core::mem::size_of::<[Table; 8]>());
        let mut tables = [const { Table::EMPTY }; 5];
        let mut vm = space(&mut tables);
        let flags = [5, 6, 4, 0, 1, 2, 3, 7];
        for boundary in [1 << 21, 1 << 30, USER_END] {
            let va = boundary - if boundary == USER_END { 8 } else { 2 } * PAGE_SIZE;
            vm.clear();
            // SAFETY: image is aligned, lives across both mappings and PLV3 never runs.
            unsafe { vm.map_image_pages(va, base, &flags) }.unwrap();
            let entries =
                core::array::from_fn::<_, 8, _>(|i| *vm.user_leaf(va + i * PAGE_SIZE).unwrap());
            vm.clear();
            for (i, &access) in flags.iter().enumerate() {
                let addr = va + i * PAGE_SIZE;
                unsafe {
                    vm.map_user_access(
                        addr,
                        base.add(i * PAGE_SIZE),
                        access & 4 != 0,
                        access & 2 != 0,
                        access & 1 != 0,
                    )
                }
                .unwrap();
                assert_eq!(*vm.user_leaf(addr).unwrap(), entries[i]);
            }
        }
        vm.clear();
        assert!(!vm.contains_user_page(USER_END - PAGE_SIZE));
        set_user_high_ram(0, 0);
    }

    #[test]
    fn rejects_bad_spans_and_preserves_existing_pages() {
        let mut tables = [const { Table::EMPTY }; 3];
        let mut vm = space(&mut tables);
        // Model low RAM addresses only. These tables are never installed,
        // and the mapper never dereferences the backing address.
        let low = NonNull::new((LOW_RAM_END - 2 * PAGE_SIZE) as *mut u8).unwrap();
        let ptr = |at| NonNull::new(at as *mut u8).unwrap();
        let va = (1 << 21) - PAGE_SIZE;
        for (addr, pa) in [
            (0, low),
            (1, low),
            (usize::MAX - PAGE_MASK, low),
            (USER_END - PAGE_SIZE, low),
            (va, ptr(LOW_RAM_END - PAGE_SIZE)),
            (va, ptr(LOW_RAM_START + 1)),
        ] {
            assert_eq!(
                unsafe { vm.map_image_pages(addr, pa, &[4, 6]) },
                Err(MapError::Address)
            );
            assert_eq!(vm.used, 1);
        }
        assert_eq!(
            unsafe { vm.map_image_pages(va, low, &[4, 6]) },
            Err(MapError::OutOfTables)
        );
        assert!(!vm.contains_user_page(va + PAGE_SIZE));
        let first = *vm.user_leaf(va).unwrap();
        assert_eq!(
            unsafe { vm.map_image_pages(va, low, &[7]) },
            Err(MapError::AlreadyMapped)
        );
        assert_eq!(*vm.user_leaf(va).unwrap(), first);
        vm.clear();
        unsafe { vm.map_image_pages(va + PAGE_SIZE, low, &[6]) }.unwrap();
        assert!(!vm.contains_user_page(va));
    }
}
