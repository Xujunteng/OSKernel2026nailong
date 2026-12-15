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
/// Software flag on private ELF pages only. Preserve PF_W in the logical
/// permissions but trap the first user write before the snapshot diverges.
#[cfg(feature = "la-firstcase")]
pub(crate) const ELF_CLEAN: u8 = 0x10;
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
const PTE_VALID_USER: u64 = 1 | (3 << 2); // MAT=0, matching the kernel RAM window.
const PTE_DIRTY: u64 = 1 << 1;
const PTE_NR: u64 = 1 << 61;
const PTE_NX: u64 = 1 << 62;

/// Map a range from the host bridge's ECAM or PCI MMIO aperture through DMW1.
pub fn device_address(physical: usize, bytes: usize) -> Option<NonNull<u8>> {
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

/// Tables remain at stable physical addresses in caller-owned low RAM.
pub struct AddressSpace<'a> {
    tables: &'a mut [Table],
    physical: usize,
    used: usize,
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
        #[cfg(all(feature = "la-suite", feature = "la-nx-refill"))]
        super::tlb::USER_TLB.changed();
        tables[0] = Table::EMPTY;
        Ok(Self {
            tables,
            physical,
            used: 1,
        })
    }

    /// Recycle every directory after stopping the previous user context.
    /// Each table is cleared when reused and resume_for flushes the old TLB.
    #[cfg(feature = "la-firstcase")]
    pub fn clear(&mut self) {
        #[cfg(all(feature = "la-suite", feature = "la-nx-refill"))]
        super::tlb::USER_TLB.changed();
        self.tables[0] = Table::EMPTY;
        self.used = 1;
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
    /// The backing must satisfy the same lifetime and alignment rules as map_user.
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
        let index = (va >> 12) & (ENTRIES - 1);
        let entry = &mut self.ensure_leaf_table(va)?[index];
        if *entry != 0 {
            return Err(MapError::AlreadyMapped);
        }
        *entry = pa | PTE_VALID_USER | access_bits(readable, writable, executable);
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
        while !flags.is_empty() {
            let start = (va >> 12) & (ENTRIES - 1);
            let count = flags.len().min(ENTRIES - start);
            let entries = &mut self.ensure_leaf_table(va)?[start..start + count];
            for (entry, &access) in entries.iter_mut().zip(flags) {
                if *entry != 0 {
                    return Err(MapError::AlreadyMapped);
                }
                *entry = pa
                    | PTE_VALID_USER
                    | access_bits(
                        access & 4 != 0,
                        access & (2 | ELF_CLEAN) == 2,
                        access & 1 != 0,
                    );
                pa += PAGE_SIZE as u64;
            }
            flags = &flags[count..];
            va += count * PAGE_SIZE;
        }
        Ok(())
    }

    /// Map one aligned bitmap word from the suite arena. Each word fits
    /// within a single leaf table. Protection flags are Linux PROT bits.
    ///
    /// # Safety
    /// As for map_user_access for every frame returned by the callback.
    #[cfg(feature = "la-suite")]
    pub(crate) unsafe fn map_vm_word(
        &mut self,
        start: usize,
        mut bits: u64,
        mut page: impl FnMut(usize) -> Option<(NonNull<u8>, u8)>,
    ) -> Result<(), MapError> {
        if start == 0 || start >= USER_END || !start.is_multiple_of(64 * PAGE_SIZE) {
            return Err(MapError::Address);
        }
        let offset = (start / PAGE_SIZE) % ENTRIES;
        let entries = &mut self.ensure_leaf_table(start)?[offset..offset + 64];
        while bits != 0 {
            let i = bits.trailing_zeros() as usize;
            bits &= bits - 1;
            let Some((address, prot)) = page(i) else {
                continue;
            };
            let pa = user_address(address, PAGE_SIZE).ok_or(MapError::Address)?;
            if pa as usize & PAGE_MASK != 0 {
                return Err(MapError::Address);
            }
            if entries[i] != 0 {
                return Err(MapError::AlreadyMapped);
            }
            entries[i] =
                pa | PTE_VALID_USER | access_bits(prot & 1 != 0, prot & 2 != 0, prot & 4 != 0);
        }
        Ok(())
    }

    fn ensure_leaf_table(&mut self, va: usize) -> Result<&mut [u64; ENTRIES], MapError> {
        #[cfg(all(feature = "la-suite", feature = "la-nx-refill"))]
        super::tlb::USER_TLB.changed();
        let directory = self.tables[0].0[(va >> 30) & (ENTRIES - 1)] as usize;
        let needed = if directory == 0 {
            2
        } else {
            let index = (va >> 21) & (ENTRIES - 1);
            usize::from(self.tables[(directory - self.physical) / PAGE_SIZE].0[index] == 0)
        };
        if needed > self.tables.len() - self.used {
            return Err(MapError::OutOfTables);
        }
        let mut table = 0;
        for shift in [30, 21] {
            let index = (va >> shift) & (ENTRIES - 1);
            let entry = self.tables[table].0[index] as usize;
            if entry == 0 {
                let next = self.used;
                self.tables[next].0.fill(0);
                self.tables[table].0[index] = (self.physical + next * PAGE_SIZE) as u64;
                self.used += 1;
                table = next;
            } else {
                table = (entry - self.physical) / PAGE_SIZE;
            }
        }
        Ok(&mut self.tables[table].0)
    }

    #[cfg(all(feature = "la-suite", any(test, feature = "la-nx-refill")))]
    pub(crate) fn can_fetch(&self, pc: usize) -> bool {
        if !pc.is_multiple_of(4) {
            return false;
        }
        let Ok((table, index)) = self.leaf_index(pc & !PAGE_MASK) else {
            return false;
        };
        self.tables[table].0[index] & (PTE_VALID_USER | PTE_NX) == PTE_VALID_USER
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
        Ok((table, (va >> 12) & (ENTRIES - 1)))
    }

    fn user_leaf(&mut self, va: usize) -> Result<&mut u64, MapError> {
        let (table, index) = self.leaf_index(va)?;
        let entry = &mut self.tables[table].0[index];
        if *entry == 0 {
            return Err(MapError::NotMapped);
        }
        Ok(entry)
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
        #[cfg(all(feature = "la-suite", feature = "la-nx-refill"))]
        super::tlb::USER_TLB.changed();
        let entry = self.user_leaf(va)?;
        *entry =
            (*entry & !(PTE_DIRTY | PTE_NR | PTE_NX)) | access_bits(readable, writable, executable);
        Ok(())
    }

    /// Remove an inactive mapping. The owner still owns the backing page.
    #[allow(dead_code)] // Used by the suite VM and the platform probe.
    pub fn unmap_user(&mut self, va: usize) -> Result<(), MapError> {
        #[cfg(all(feature = "la-suite", feature = "la-nx-refill"))]
        super::tlb::USER_TLB.changed();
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
        }
    }

    #[test]
    fn timer_return_checks_real_leaf_permissions_and_alignment() {
        let mut tables = [const { Table::EMPTY }; 3];
        let mut vm = space(&mut tables);
        let pa = NonNull::new(LOW_RAM_START as *mut u8).unwrap();
        let va = PAGE_SIZE;
        assert!(!vm.can_fetch(va));
        // Synthetic physical page, only page-table descriptors are inspected.
        unsafe { vm.map_user_access(va, pa, false, false, true) }.unwrap();
        assert!(vm.can_fetch(va));
        assert!(vm.can_fetch(va + PAGE_SIZE - 4));
        for invalid in [0, va + 1, va + PAGE_SIZE, USER_END + va, usize::MAX] {
            assert!(!vm.can_fetch(invalid));
        }
        vm.protect_user(va, true, true, false).unwrap();
        assert!(!vm.can_fetch(va));
        vm.protect_user(va, true, false, true).unwrap();
        assert!(vm.can_fetch(va));
        vm.unmap_user(va).unwrap();
        assert!(!vm.can_fetch(va));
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
    fn tracked_image_traps_first_write_without_changing_read_or_execute() {
        let mut tables = [const { Table::EMPTY }; 3];
        let mut vm = space(&mut tables);
        let pa = NonNull::new(LOW_RAM_START as *mut u8).unwrap();
        for prot in [2u8, 3, 6, 7] {
            vm.clear();
            // No hardware runs and only descriptor bits are inspected here.
            unsafe { vm.map_image_pages(PAGE_SIZE, pa, &[prot | ELF_CLEAN, prot]) }.unwrap();
            let tracked = *vm.user_leaf(PAGE_SIZE).unwrap();
            let ordinary = *vm.user_leaf(2 * PAGE_SIZE).unwrap() - PAGE_SIZE as u64;
            assert_eq!(ordinary ^ tracked, PTE_DIRTY);
            vm.protect_user(PAGE_SIZE, prot & 4 != 0, true, prot & 1 != 0)
                .unwrap();
            assert_eq!(*vm.user_leaf(PAGE_SIZE).unwrap(), ordinary);
        }
    }

    #[test]
    fn sparse_word_preserves_permissions_holes_and_existing_entries() {
        let mut tables = [const { Table::EMPTY }; 3];
        let mut vm = space(&mut tables);
        let pa = NonNull::new(LOW_RAM_START as *mut u8).unwrap();
        let start = USER_END - 64 * PAGE_SIZE;
        // Synthetic addresses are never installed on the host.
        let pages = |i| match i {
            0 => Some((pa, 5)),
            63 => Some((pa, 3)),
            _ => None,
        };
        let bits = 3 | (1 << 63);
        unsafe { vm.map_vm_word(start, bits, pages) }.unwrap();
        assert!(!vm.contains_user_page(start + PAGE_SIZE));
        for i in [0, 63] {
            assert_eq!(
                *vm.user_leaf(start + i * PAGE_SIZE).unwrap(),
                LOW_RAM_START as u64 | PTE_VALID_USER | access_bits(true, i == 63, i == 0)
            );
        }
        assert_eq!(
            unsafe { vm.map_vm_word(start, bits, pages) },
            Err(MapError::AlreadyMapped)
        );
        for bad in [0, start + PAGE_SIZE, USER_END] {
            assert_eq!(
                unsafe { vm.map_vm_word(bad, bits, pages) },
                Err(MapError::Address)
            );
        }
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
