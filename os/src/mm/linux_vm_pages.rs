// SPDX-License-Identifier: GPL-3.0-only
//! Physical backing for the disk suite's per-process Linux heap and anonymous VMAs.
use super::linux_vm::{ARENA_PAGES, PAGE, VmLayout};
use super::{FrameTracker, PTEFlags, PageTable, VirtAddr, frame_alloc};
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::ops::Range;

const ENOMEM: isize = -12;
const SV39_USER_END: usize = 1 << 38;

pub(super) struct GuestVm {
    layout: VmLayout,
    pages: UserPages,
}

// Only accessible pages own a frame. PROT_NONE reservations are kept in the
// layout without installing an Sv39 PTE.
#[derive(Default)]
struct UserPages(Vec<(usize, Arc<FrameTracker>)>);

fn leaf_flags(prot: u8) -> PTEFlags {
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
    fn remove(&mut self, table: &mut PageTable, range: Range<usize>) {
        self.0.retain(|(addr, _)| {
            if range.contains(addr) {
                table.unmap(VirtAddr::from(*addr).floor());
                false
            } else {
                true
            }
        });
    }

    fn replace(
        &mut self,
        table: &mut PageTable,
        range: Range<usize>,
        prot: u8,
    ) -> Result<(), isize> {
        if prot == 0 {
            self.remove(table, range);
            return Ok(());
        }

        // MAP_FIXED may replace populated pages. Obtain all frames and page
        // tables first so ENOMEM leaves the previous contents and rights intact.
        let count = range.len() / PAGE;
        let mut fresh = Vec::new();
        fresh.try_reserve_exact(count).map_err(|_| ENOMEM)?;
        self.0.try_reserve(count).map_err(|_| ENOMEM)?;
        for addr in range.clone().step_by(PAGE) {
            let frame = frame_alloc().ok_or(ENOMEM)?;
            table
                .prepare_leaf(VirtAddr::from(addr).floor())
                .ok_or(ENOMEM)?;
            fresh.push((addr, Arc::new(frame)));
        }
        self.remove(table, range);
        let flags = leaf_flags(prot);
        for (addr, frame) in fresh {
            table.map(VirtAddr::from(addr).floor(), frame.ppn, flags);
            self.0.push((addr, frame));
        }
        Ok(())
    }
}

impl GuestVm {
    pub(super) fn above_stack(top: usize) -> Result<Self, &'static str> {
        // All ELF segments lie below the already rounded stack top. Keep one
        // more guard page before starting the dynamic arena.
        let base = (top + PAGE).max(0x40_0000);
        if base + ARENA_PAGES * PAGE > SV39_USER_END {
            return Err("Linux VM arena exceeds Sv39 user space");
        }
        Ok(Self {
            layout: VmLayout::new(base),
            pages: UserPages::default(),
        })
    }

    pub(super) fn private_pages(&self) -> usize {
        self.pages
            .0
            .iter()
            .filter(|(addr, _)| !self.layout.page_shared(*addr))
            .count()
    }

    pub(super) fn fork(&self, child: &mut PageTable) -> Self {
        let mut pages = Vec::with_capacity(self.pages.0.len());
        for (addr, parent_frame) in &self.pages.0 {
            let frame = if self.layout.page_shared(*addr) {
                Arc::clone(parent_frame)
            } else {
                let frame = frame_alloc().expect("fork frame budget checked");
                frame
                    .ppn
                    .get_bytes_array()
                    .copy_from_slice(parent_frame.ppn.get_bytes_array());
                Arc::new(frame)
            };
            let prot = self.layout.page_prot(*addr).expect("backed Linux VM page");
            child.map(VirtAddr::from(*addr).floor(), frame.ppn, leaf_flags(prot));
            pages.push((*addr, frame));
        }
        Self {
            layout: self.layout,
            pages: UserPages(pages),
        }
    }

    pub(super) fn release(&self, table: &mut PageTable) {
        for (addr, _) in &self.pages.0 {
            table.unmap(VirtAddr::from(*addr).floor());
        }
    }

    pub(super) fn syscall(&mut self, table: &mut PageTable, id: usize, args: [usize; 6]) -> isize {
        let pages = &mut self.pages;
        match id {
            214 => self.layout.brk(args[0], |range, prot| match prot {
                Some(prot) => pages.replace(table, range, prot),
                None => {
                    pages.remove(table, range);
                    Ok(())
                }
            }) as isize,
            215 => self
                .layout
                .munmap(args[0], args[1], |range| pages.remove(table, range)),
            222 => self.layout.mmap(args, |range, prot, _shared| {
                pages.replace(table, range, prot)
            }),
            _ => -38,
        }
    }
}
