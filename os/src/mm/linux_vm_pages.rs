// SPDX-License-Identifier: GPL-3.0-only
//! Physical backing for the disk suite's heap, anonymous VMAs and mapped files.
use super::linux_vm::{ARENA_PAGES, FileMapping, PAGE, VmLayout, protect_range};
use super::{FrameTracker, PTEFlags, PageTable, PhysPageNum, VirtAddr, frame_alloc};
use crate::disk::{PinnedFilePage, private_file_pages};
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::ops::Range;

const ENOMEM: isize = -12;
use super::SIGNAL_RETURN_ADDR;

pub(super) struct GuestVm {
    layout: VmLayout,
    pages: UserPages,
}

#[derive(Clone)]
enum Backing {
    Anonymous(Arc<FrameTracker>),
    File(PinnedFilePage),
    PastEof,
}

impl Backing {
    fn ppn(&self) -> Option<PhysPageNum> {
        match self {
            Self::Anonymous(frame) => Some(frame.ppn),
            Self::File(page) => Some(page.ppn()),
            Self::PastEof => None,
        }
    }
}

impl PartialEq for Backing {
    fn eq(&self, other: &Self) -> bool {
        self.ppn() == other.ppn()
    }
}

#[derive(Clone, PartialEq)]
enum FutexMapping {
    AddressSpace { token: usize, private: bool },
    SharedPage(Backing),
}

/// For shared mappings the key pins the backing page and uses a byte offset.
/// An unrelated mapping cannot acquire a blocked waiter's key by recycling a page.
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
                .0
                .iter()
                .find(|page| page.addr == address - offset)
                .ok_or(-14isize)?;
            return Ok(Self {
                mapping: FutexMapping::SharedPage(page.backing.clone()),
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
    fn map(&self, table: &mut PageTable) {
        if self.prot != 0
            && let Some(ppn) = self.backing.ppn()
        {
            table.map(
                VirtAddr::from(self.addr).floor(),
                ppn,
                leaf_flags(self.prot),
            );
        }
    }

    fn unmap(&self, table: &mut PageTable) {
        if self.prot != 0 && self.backing.ppn().is_some() {
            table.unmap(VirtAddr::from(self.addr).floor());
        }
    }
}

// PROT_NONE files retain their inode/page pin without installing a leaf.
#[derive(Default)]
struct UserPages(Vec<UserPage>);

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

    fn protect(
        &mut self,
        table: &mut PageTable,
        range: Range<usize>,
        prot: u8,
    ) -> Result<(), isize> {
        let existing = self.0.iter().filter(|p| range.contains(&p.addr));
        if prot & 2 != 0
            && existing
                .clone()
                .any(|p| matches!(&p.backing, Backing::File(f) if !f.may_write()))
        {
            return Err(-13); // EACCES
        }

        // Only previously untouched private PROT_NONE pages lack backing.
        // Acquire *all* needed resources before changing any existing leaf.
        if prot != 0 {
            let missing = range.len() / PAGE - existing.count();
            self.0.try_reserve(missing).map_err(|_| ENOMEM)?;
            let mut fresh = Vec::new();
            fresh.try_reserve_exact(missing).map_err(|_| ENOMEM)?;
            for addr in range.clone().step_by(PAGE) {
                table
                    .prepare_leaf(VirtAddr::from(addr).floor())
                    .ok_or(ENOMEM)?;
                if missing != 0 && !self.0.iter().any(|p| p.addr == addr) {
                    fresh.push(UserPage {
                        addr,
                        backing: Backing::Anonymous(Arc::new(frame_alloc().ok_or(ENOMEM)?)),
                        prot: 0,
                    });
                }
            }
            self.0.append(&mut fresh);
        }
        for page in self
            .0
            .iter_mut()
            .filter(|p| range.contains(&p.addr) && p.prot != prot)
        {
            page.unmap(table);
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
        shared: bool,
    ) -> Result<(), isize> {
        // An untouched private reservation can acquire zeroed frames on demand.
        // A shared anonymous mapping needs the same backing on both sides of fork.
        if prot == 0 && file.is_none() && !shared {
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
            if shared {
                PinnedFilePage::pin_range(file.fd, file.offset, count, prot & 2 != 0, |page| {
                    fresh.push(Backing::File(page));
                })?;
            } else {
                private_file_pages(file.fd, file.offset, count, |page| {
                    fresh.push(page.map_or(Backing::PastEof, |frame| {
                        Backing::Anonymous(Arc::new(frame))
                    }));
                })?;
            }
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
        let base = top
            .checked_add(PAGE)
            .ok_or("Linux stack exceeds Sv39 user space")?
            .max(0x40_0000);
        if base > SIGNAL_RETURN_ADDR - ARENA_PAGES * PAGE {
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
            .filter(|page| !self.layout.page_shared(page.addr) && page.backing.ppn().is_some())
            .count()
    }

    pub(super) fn fork(&self, child: &mut PageTable) -> Self {
        let mut pages = Vec::with_capacity(self.pages.0.len());
        for parent in &self.pages.0 {
            let backing = if self.layout.page_shared(parent.addr) {
                parent.backing.clone()
            } else if let Some(ppn) = parent.backing.ppn() {
                let frame = frame_alloc().expect("fork frame budget checked");
                frame
                    .ppn
                    .get_bytes_array()
                    .copy_from_slice(ppn.get_bytes_array());
                Backing::Anonymous(Arc::new(frame))
            } else {
                Backing::PastEof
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
                pages.replace(table, range, prot, file, args[3] & 3 == 1)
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
                    pages.protect(table, range, prot)
                }),
            _ => -38,
        }
    }
}
