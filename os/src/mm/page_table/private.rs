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
        if !self.private_write_allowed()
            || !self
                .flags()
                .contains(PTEFlags::V | PTEFlags::U | PTEFlags::R)
            || self.writable()
        {
            return false;
        }
        let backing = (self.ppn() != zero_ppn()).then(|| self.ppn());
        let Some(ppn) = make_private_writable(backing) else {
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

    pub(in crate::mm) fn protect_private(&mut self, vpn: VirtPageNum, prot: u8) -> bool {
        if let Some(pte) = self.find_pte(vpn)
            && pte.bits & PRIVATE != 0
        {
            pte.private_flags(prot);
            return true;
        }
        false
    }

    pub(in crate::mm) fn unmap_private(&mut self, vpn: VirtPageNum) {
        if let Some(pte) = self.find_pte(vpn)
            && pte.bits & PRIVATE != 0
        {
            let frame = pte.ppn();
            *pte = PageTableEntry::empty();
            if frame != zero_ppn() {
                release_private(frame);
            }
        }
    }

    /// Page tables are inactive and the caller has budgeted the child's
    /// intermediate page tables. Both mappings become hardware read-only.
    pub(in crate::mm) fn fork_private(&self, vpn: VirtPageNum, child: &mut PageTable) {
        if let Some(parent) = self.find_pte(vpn)
            && parent.bits & PRIVATE != 0
        {
            let dest = child.find_pte_create(vpn).expect("fork page table budget");
            assert_eq!(dest.bits, 0);
            if parent.ppn() != zero_ppn() {
                retain_private(parent.ppn());
            }
            parent.bits &= !usize::from(PTEFlags::W.bits());
            *dest = *parent;
        }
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

    pub(in crate::mm) fn resolve_private_store(&self, vpn: VirtPageNum) -> bool {
        self.find_pte(vpn)
            .is_some_and(PageTableEntry::resolve_private_store)
    }
}
