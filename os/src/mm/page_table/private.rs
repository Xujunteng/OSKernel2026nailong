// SPDX-License-Identifier: GPL-3.0-only
//! Private anonymous and ELF mappings. Sv39's two RSW bits distinguish
//! these leaves (including PROT_NONE) and remember their logical write right.
//! Shared writable leaves stay read-only until a store obtains an exclusive frame.
use super::*;
use crate::mm::frame_allocator::{make_private_writable, release_private, retain_private};

const PRIVATE: usize = 1 << 8;
const MAY_WRITE: usize = 1 << 9;
const PRIVATE_WRITABLE: usize = PRIVATE | MAY_WRITE;

#[repr(align(4096))]
struct ZeroPage([u8; PAGE_SIZE]);
static ZERO: ZeroPage = ZeroPage([0; PAGE_SIZE]);

fn zero_ppn() -> PhysPageNum {
    PhysAddr::from(ZERO.0.as_ptr() as usize).floor()
}

impl PageTableEntry {
    fn private_flags(&mut self, prot: u8) {
        let mut flags = super::super::linux_vm_pages::leaf_flags(prot);
        flags.remove(PTEFlags::W);
        if prot != 0 {
            flags.insert(PTEFlags::V);
        }
        *self = Self::new(self.ppn(), flags);
        self.bits |= PRIVATE;
        if prot & 2 != 0 {
            self.bits |= MAY_WRITE;
        }
    }

    pub(in crate::mm) fn private_write_allowed(&self) -> bool {
        self.bits & PRIVATE_WRITABLE == PRIVATE_WRITABLE
    }

    pub(super) fn resolve_private_store(&mut self) -> bool {
        self.promote_private(true)
    }

    fn promote_private(&mut self, reclaim: bool) -> bool {
        if !self.private_write_allowed()
            || !self
                .flags()
                .contains(PTEFlags::V | PTEFlags::U | PTEFlags::R)
            || self.writable()
        {
            return false;
        }
        let backing = (self.ppn() != zero_ppn()).then(|| self.ppn());
        let Some(ppn) = make_private_writable(backing, reclaim) else {
            return false;
        };
        let flags = self.flags() | PTEFlags::W;
        *self = Self::new(ppn, flags);
        self.bits |= PRIVATE_WRITABLE;
        true
    }
}

impl PageTable {
    /// A freshly loaded ELF page is exclusive until fork. Keep the initial
    /// access bits, including X, and let the private leaf own the frame.
    pub(in crate::mm) fn map_private_image(
        &mut self,
        vpn: VirtPageNum,
        flags: PTEFlags,
        offset: usize,
        bytes: &[u8],
        text_index: Option<usize>,
    ) {
        let pte = self
            .find_pte_create(vpn)
            .expect("preflighted image page table");
        assert_eq!(pte.bits, 0, "overlapping image");
        let frame = crate::mm::frame_allocator::image_frame(offset, bytes, text_index)
            .expect("preflighted ELF frame");
        *pte = PageTableEntry::new(frame, flags | PTEFlags::V);
        pte.bits |= if flags.contains(PTEFlags::W) {
            PRIVATE_WRITABLE
        } else {
            PRIVATE
        };
    }

    /// The caller has prepared the full range and removed any old mappings.
    pub(in crate::mm) fn map_private_zero(&mut self, vpn: VirtPageNum, prot: u8) {
        let pte = self.find_pte(vpn).expect("prepared private leaf");
        assert_eq!(pte.bits, 0, "private mapping replaces a live PTE");
        *pte = PageTableEntry::new(zero_ppn(), PTEFlags::empty());
        pte.private_flags(prot);
    }

    /// Populate a prepared range one leaf table at a time. Preflight
    /// guarantees the tables exist even for inaccessible private leaves.
    pub(in crate::mm) fn map_private_zeros(
        &mut self,
        mut first: VirtPageNum,
        end: VirtPageNum,
        prot: u8,
        mut prefault: bool,
    ) {
        let mut zero = PageTableEntry::new(zero_ppn(), PTEFlags::empty());
        zero.private_flags(prot);
        while first < end {
            let frame = self.leaf_frame(first).expect("prepared private range");
            let index = first.indexes()[2];
            let count = (512 - index).min(end.0 - first.0);
            for pte in &mut frame.get_pte_array()[index..index + count] {
                assert_eq!(pte.bits, 0, "private mapping replaces a live PTE");
                *pte = zero;
                if prefault {
                    prefault = pte.resolve_private_store();
                }
            }
            first.0 += count;
        }
    }

    pub(in crate::mm) fn protect_private(&mut self, vpn: VirtPageNum, prot: u8) -> bool {
        if let Some(pte) = self.find_pte(vpn)
            && pte.bits & PRIVATE != 0
        {
            pte.private_flags(prot);
            return true;
        }
        false
    }

    /// Preserve the actual PTE permissions, including an inaccessible leaf.
    pub(in crate::mm) fn clone_framed(
        &mut self,
        vpn: VirtPageNum,
        src: PageTableEntry,
    ) -> Option<FrameTracker> {
        let dest = self.find_pte_create(vpn)?;
        assert_eq!(dest.bits, 0);
        // The register frame may contain struct padding. A raw copy
        // preserves uninitialized bytes without reading them as u64.
        let frame = frame_alloc()?;
        let src_pa = PhysAddr::from(src.ppn()).0;
        let dst_pa = PhysAddr::from(frame.ppn).0;
        // SAFETY: both frames are pinned, distinct and identity mapped.
        unsafe {
            core::ptr::copy_nonoverlapping(
                core::ptr::with_exposed_provenance::<u8>(src_pa),
                core::ptr::with_exposed_provenance_mut::<u8>(dst_pa),
                PAGE_SIZE,
            );
        }
        *dest = PageTableEntry::new(frame.ppn, src.flags());
        Some(frame)
    }

    // Whole stack and ELF extents have stable, non-overlapping user
    // ranges. Walk each Sv39 leaf table once, still testing ownership per
    // entry so holes, PROT_NONE and mprotect changes survive fork.
    fn leaf_frame(&self, vpn: VirtPageNum) -> Option<PhysPageNum> {
        let mut ppn = self.root_ppn;
        for &index in &vpn.indexes()[..2] {
            let entry = ppn.get_pte_array()[index];
            if !entry.is_valid()
                || entry
                    .flags()
                    .intersects(PTEFlags::R | PTEFlags::W | PTEFlags::X)
            {
                return None;
            }
            ppn = entry.ppn();
        }
        Some(ppn)
    }

    fn private_chunks(
        &self,
        mut first: VirtPageNum,
        end: VirtPageNum,
        mut visit: impl FnMut(VirtPageNum, &mut [PageTableEntry]),
    ) {
        while first < end {
            let index = first.indexes()[2];
            let count = (512 - index).min(end.0 - first.0);
            if let Some(frame) = self.leaf_frame(first) {
                visit(first, &mut frame.get_pte_array()[index..index + count]);
            }
            first.0 += count;
        }
    }

    pub(in crate::mm) fn unmap_private(&mut self, vpn: VirtPageNum) {
        self.release_private_range(vpn, VirtPageNum(vpn.0 + 1));
    }

    /// Discard private contents without changing the logical protection.
    /// Walk each leaf table once, including a non-present PROT_NONE leaf
    /// that still owns a frame. The next write must go through COW again.
    pub(in crate::mm) fn discard_private_range(&mut self, first: VirtPageNum, end: VirtPageNum) {
        self.private_chunks(first, end, |_, leaves| {
            for pte in leaves {
                if pte.bits & PRIVATE == 0 || pte.ppn() == zero_ppn() {
                    continue;
                }
                let frame = pte.ppn();
                let mut flags = pte.flags();
                flags.remove(PTEFlags::W | PTEFlags::A | PTEFlags::D);
                let rights = pte.bits & PRIVATE_WRITABLE;
                *pte = PageTableEntry::new(zero_ppn(), flags);
                pte.bits |= rights;
                release_private(frame);
            }
        });
    }

    pub(in crate::mm) fn release_private_range(&mut self, first: VirtPageNum, end: VirtPageNum) {
        self.private_chunks(first, end, |_, leaves| {
            for pte in leaves {
                if pte.bits & PRIVATE != 0 {
                    let frame = pte.ppn();
                    *pte = PageTableEntry::empty();
                    if frame != zero_ppn() {
                        release_private(frame);
                    }
                }
            }
        });
    }

    /// The two page tables are distinct and inactive. Retain physical
    /// ownership before exposing a child leaf, never propagate hardware W.
    pub(in crate::mm) fn fork_private_range(
        &self,
        first: VirtPageNum,
        end: VirtPageNum,
        child: &mut PageTable,
    ) {
        self.private_chunks(first, end, |vpn, parents| {
            let frame = child.leaf_frame(vpn).expect("prepared fork table");
            let index = vpn.indexes()[2];
            for (parent, dest) in parents.iter_mut().zip(&mut frame.get_pte_array()[index..]) {
                if parent.bits & PRIVATE == 0 {
                    continue;
                }
                assert_eq!(dest.bits, 0);
                if parent.ppn() != zero_ppn() {
                    retain_private(parent.ppn());
                }
                parent.bits &= !usize::from(PTEFlags::W.bits());
                *dest = *parent;
            }
        });
    }

    pub(in crate::mm) fn fork_private(&self, vpn: VirtPageNum, child: &mut PageTable) {
        self.fork_private_range(vpn, VirtPageNum(vpn.0 + 1), child);
    }

    /// PROT_NONE can still hold a frame. The global zero frame is free.
    pub(in crate::mm) fn private_resident(&self, vpn: VirtPageNum) -> bool {
        self.find_pte(vpn)
            .is_some_and(|pte| pte.bits & PRIVATE != 0 && pte.ppn() != zero_ppn())
    }

    /// Materialize private writable reservations without writing a byte or
    /// changing read-only permissions. An existing exclusive PTE needs no work.
    pub(in crate::mm) fn prefault_private_write(&self, vpn: VirtPageNum) -> bool {
        self.find_pte(vpn).is_some_and(|pte| {
            pte.bits & PRIVATE_WRITABLE != PRIVATE_WRITABLE
                || pte.writable()
                || pte.resolve_private_store()
        })
    }

    // Only a present, originally writable private zero leaf can be
    // materialized under the temporary supervisor root. Actual COW copies,
    // executable pages, file faults and permission failures take a full trap.
    pub(in crate::mm) fn resolve_zero_store(&self, vpn: VirtPageNum) -> bool {
        self.find_pte(vpn).is_some_and(|pte| {
            pte.ppn() == zero_ppn() && !pte.executable() && pte.promote_private(false)
        })
    }

    pub(in crate::mm) fn resolve_private_store(&self, vpn: VirtPageNum) -> bool {
        self.find_pte(vpn)
            .is_some_and(PageTableEntry::resolve_private_store)
    }
}
