// SPDX-License-Identifier: GPL-3.0-only
//! Clean, write-through file pages. A loop sector is backing storage, not a
//! page of the mounted file. Only successful file writes populate this cache.
use super::{BLOCK, Owner, PagePool, Ram, RamStorage};
use alloc::vec::Vec;

#[derive(Clone, Copy)]
pub(crate) struct LoopCache {
    pub(in super::super) ram: &'static RamStorage,
    pub(in super::super) index: usize,
    pub(in super::super) backing: u32,
}

// Keep only a contiguous valid span when writing part of an uncached page.
// Reads crossing a gap fall back to the filesystem, never to zero padding.
struct CleanPage {
    offset: u64,
    inode: u32,
    slot: u16,
    start: u16,
    end: u16,
}

pub(super) struct LoopPages {
    backing: u32,
    pages: Vec<CleanPage>,
}

impl LoopPages {
    pub(super) const EMPTY: Self = Self {
        backing: 0,
        pages: Vec::new(),
    };

    fn find(&self, inode: u32, offset: u64) -> Result<usize, usize> {
        self.pages
            .binary_search_by_key(&(inode, offset), |p| (p.inode, p.offset))
    }
}

impl PagePool {
    pub(super) fn clean_count(&self) -> usize {
        self.clean.iter().map(|c| c.pages.len()).sum()
    }

    pub(super) fn reclaim_one(&mut self) -> bool {
        if let Some(page) = self.clean.iter_mut().find_map(|c| c.pages.pop()) {
            self.free(page.slot);
            return true;
        }
        false
    }

    pub(super) fn discard_loop(&mut self, index: usize) {
        let cache = core::mem::replace(&mut self.clean[index], LoopPages::EMPTY);
        for page in cache.pages {
            self.free(page.slot);
        }
        self.clean_active = self.clean.iter().any(|c| c.backing != 0);
    }

    // Writes to the backing inode bypass file offsets. Invalidate all aliases
    // except the mounted writer, which updates its own file pages after I/O.
    #[cold]
    #[inline(never)]
    fn invalidate_backing_slow(&mut self, inode: u32, writer: Option<usize>) {
        for index in 0..self.clean.len() {
            if self.clean[index].backing == inode && Some(index) != writer {
                self.discard_loop(index);
            }
        }
    }

    #[inline]
    pub(super) fn invalidate_backing(&mut self, inode: u32, writer: Option<usize>) {
        if self.clean_active {
            self.invalidate_backing_slow(inode, writer);
        }
    }
}

impl Ram {
    pub(in super::super) fn invalidate_loop_aliases(&mut self, inode: u32, writer: Option<usize>) {
        self.pool.invalidate_backing(inode, writer);
    }
}

impl LoopCache {
    pub(in super::super) fn clear(self) {
        self.ram.borrow_mut().pool.discard_loop(self.index);
    }

    pub(in super::super) fn truncate(self, inode: u32, size: u64) {
        let pool = &mut self.ram.borrow_mut().pool;
        let mut pages = core::mem::take(&mut pool.clean[self.index].pages);
        let first = pages.partition_point(|p| (p.inode, p.offset) < (inode, size));
        let end = pages.partition_point(|p| p.inode <= inode);
        for page in pages.drain(first..end) {
            pool.free(page.slot);
        }
        if let Some(page) = first.checked_sub(1).and_then(|i| pages.get_mut(i))
            && page.inode == inode
            && size - page.offset < BLOCK as u64
        {
            page.end = page.end.min((size - page.offset) as u16);
            if page.start >= page.end {
                pool.free(pages.remove(first - 1).slot);
            }
        }
        pool.clean[self.index].pages = pages;
    }

    pub(in super::super) fn read(self, inode: u32, offset: u64, out: &mut [u8]) -> bool {
        let ram = self.ram.borrow();
        let cache = &ram.pool.clean[self.index];
        let start = offset as usize % BLOCK;
        let Ok(i) = cache.find(inode, offset - start as u64) else {
            return false;
        };
        let page = &cache.pages[i];
        let end = start + out.len();
        if start < usize::from(page.start) || end > usize::from(page.end) {
            return false;
        }
        ram.pool
            .edit(page.slot, |data| out.copy_from_slice(&data[start..end]));
        true
    }

    pub(in super::super) fn write(self, inode: u32, mut offset: u64, mut input: &[u8]) {
        let mut ram = self.ram.borrow_mut();
        // A writable mapping can change the image without a VFS call.
        if !ram.pool.cache_enabled && ram.pool.clean[self.index].pages.is_empty() {
            return;
        }
        if !ram
            .get(self.backing)
            .is_ok_and(|n| n.writable_mappings == 0)
        {
            return;
        }
        let pool = &mut ram.pool;
        while !input.is_empty() {
            let start = offset as usize % BLOCK;
            let base = offset - start as u64;
            let count = input.len().min(BLOCK - start);
            let end = start + count;
            // A miss can be skipped under pressure. Still update later
            // hits in this write, even if the writer is no longer charged.
            let (chunk, rest) = input.split_at(count);
            input = rest;
            offset += count as u64;
            let idx = match pool.clean[self.index].find(inode, base) {
                Ok(i) => i,
                Err(i) => {
                    if !pool.cache_enabled
                        || pool.current_memcg == 0
                        || pool.clean[self.index].pages.try_reserve(1).is_err()
                    {
                        continue;
                    }
                    // A cache miss must never fail a completed write or evict
                    // another page while the insertion index is live.
                    let Ok(slot) = pool.try_allocate(count != BLOCK, Owner::Disk) else {
                        continue;
                    };
                    if pool.slots[usize::from(slot)].memcg == 0 {
                        pool.free(slot);
                        continue;
                    }
                    let cache = &mut pool.clean[self.index];
                    cache.backing = self.backing;
                    pool.clean_active = true;
                    cache.pages.insert(
                        i,
                        CleanPage {
                            offset: base,
                            inode,
                            slot,
                            start: start as u16,
                            end: end as u16,
                        },
                    );
                    i
                }
            };
            let page = &mut pool.clean[self.index].pages[idx];
            if start > usize::from(page.end) || end < usize::from(page.start) {
                page.start = start as u16;
                page.end = end as u16;
            } else {
                page.start = page.start.min(start as u16);
                page.end = page.end.max(end as u16);
            }
            let slot = page.slot;
            pool.edit(slot, |data| data[start..end].copy_from_slice(chunk));
        }
    }
}
