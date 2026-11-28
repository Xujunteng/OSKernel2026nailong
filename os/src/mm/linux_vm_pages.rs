// SPDX-License-Identifier: GPL-3.0-only
//! Physical backing for the disk suite's heap, anonymous VMAs and shared files.
use super::linux_vm::{ARENA_PAGES, FileMapping, MAP_SHARED, PAGE, VmLayout};
use super::{FrameTracker, PTEFlags, PageTable, PhysPageNum, VirtAddr, frame_alloc};
use crate::disk::PinnedFilePage;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::ops::Range;

const ENOMEM: isize = -12;

pub(super) struct GuestVm {
    layout: VmLayout,
    pages: UserPages,
}

#[derive(Clone)]
enum Backing {
    Anonymous(Arc<FrameTracker>),
    File(PinnedFilePage),
}

impl Backing {
    fn ppn(&self) -> PhysPageNum {
        match self {
            Self::Anonymous(frame) => frame.ppn,
            Self::File(page) => page.ppn(),
        }
    }
}

struct UserPage {
    addr: usize,
    backing: Backing,
    prot: u8,
}

impl UserPage {
    fn map(&self, table: &mut PageTable) {
        if self.prot != 0 {
            table.map(
                VirtAddr::from(self.addr).floor(),
                self.backing.ppn(),
                leaf_flags(self.prot),
            );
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
struct UserPages(Vec<UserPage>);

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
        self.0.retain(|page| {
            if range.contains(&page.addr) {
                page.unmap(table);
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
        file: Option<FileMapping>,
        shared: bool,
    ) -> Result<(), isize> {
        if prot == 0 && file.is_none() {
            self.remove(table, range);
            return Ok(());
        }

        // MAP_FIXED may replace populated pages. Obtain all frames and page
        // tables first so ENOMEM leaves the previous contents and rights intact.
        let count = range.len() / PAGE;
        let mut fresh = Vec::new();
        fresh.try_reserve_exact(count).map_err(|_| ENOMEM)?;
        self.0.try_reserve(count).map_err(|_| ENOMEM)?;
        if let Some(file) = file {
            PinnedFilePage::pin_range(file.fd, file.offset, count, prot & 2 != 0, |page| {
                fresh.push(Backing::File(page));
            })?;
        } else {
            for _ in 0..count {
                let frame = if shared {
                    super::frame_allocator::alloc_shared_anon()
                } else {
                    frame_alloc()
                };
                fresh.push(Backing::Anonymous(Arc::new(frame.ok_or(ENOMEM)?)));
            }
        }
        if prot != 0 {
            for addr in range.clone().step_by(PAGE) {
                table
                    .prepare_leaf(VirtAddr::from(addr).floor())
                    .ok_or(ENOMEM)?;
            }
        }
        self.remove(table, range.clone());
        for (addr, backing) in range.step_by(PAGE).zip(fresh) {
            let page = UserPage {
                addr,
                backing,
                prot,
            };
            page.map(table);
            self.0.push(page);
        }
        Ok(())
    }
}

impl GuestVm {
    pub(super) fn above_stack(top: usize) -> Result<Self, &'static str> {
        // All ELF segments lie below the already rounded stack top. Keep one
        // more guard page before starting the dynamic arena.
        let base = (top + PAGE).max(0x40_0000);
        if base + ARENA_PAGES * PAGE > super::SIGNAL_RETURN_ADDR {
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
            .filter(|page| !self.layout.page_shared(page.addr))
            .count()
    }

    pub(super) fn fork(&self, child: &mut PageTable) -> Self {
        let mut pages = Vec::with_capacity(self.pages.0.len());
        for parent in &self.pages.0 {
            let backing = if self.layout.page_shared(parent.addr) {
                parent.backing.clone()
            } else {
                let frame = frame_alloc().expect("fork frame budget checked");
                frame
                    .ppn
                    .get_bytes_array()
                    .copy_from_slice(parent.backing.ppn().get_bytes_array());
                Backing::Anonymous(Arc::new(frame))
            };
            let prot = self
                .layout
                .page_prot(parent.addr)
                .expect("reserved Linux VM page");
            let page = UserPage {
                addr: parent.addr,
                backing,
                prot,
            };
            page.map(child);
            pages.push(page);
        }
        Self {
            layout: self.layout,
            pages: UserPages(pages),
        }
    }

    pub(super) fn release(&self, table: &mut PageTable) {
        for page in &self.pages.0 {
            page.unmap(table);
        }
    }

    pub(super) fn syscall(&mut self, table: &mut PageTable, id: usize, args: [usize; 6]) -> isize {
        let pages = &mut self.pages;
        match id {
            214 => self.layout.brk(args[0], |range, prot| match prot {
                Some(prot) => pages.replace(table, range, prot, None, false),
                None => {
                    pages.remove(table, range);
                    Ok(())
                }
            }) as isize,
            215 => self
                .layout
                .munmap(args[0], args[1], |range| pages.remove(table, range)),
            222 => self.layout.mmap(args, |range, prot, file| {
                pages.replace(table, range, prot, file, args[3] & MAP_SHARED != 0)
            }),
            _ => -38,
        }
    }
}
