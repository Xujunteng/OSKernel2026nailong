// SPDX-License-Identifier: GPL-3.0-only
//! Bounded, volatile workspace for newly created files and directories.
use super::Metadata;
use super::{EINVAL, ENOENT, Result};

const BLOCK: usize = 4096;
const PAGE_COUNT: usize = 2048;
const MAX_FILE_PAGES: usize = 1024;
pub(super) const SLOTS: usize = 32;
pub(super) const FIRST_INODE: u32 = u32::MAX - SLOTS as u32 + 1;
const ENOSPC: isize = -28;
const EFBIG: isize = -27;

struct Node {
    live: bool,
    linked: bool,
    parent: u32,
    mode: u16,
    name_len: u8,
    name: [u8; 255],
    size: usize,
    times: [(i64, u32); 3],
    // Zero is a hole. Nonzero entries are pool indices plus one.
    pages: [u16; MAX_FILE_PAGES],
}

impl Node {
    const EMPTY: Self = Self {
        live: false,
        linked: false,
        parent: 0,
        mode: 0,
        name_len: 0,
        name: [0; 255],
        size: 0,
        times: [(0, 0); 3],
        pages: [0; MAX_FILE_PAGES],
    };

    fn name(&self) -> &[u8] {
        &self.name[..usize::from(self.name_len)]
    }
}

pub(super) struct Ram {
    nodes: [Node; SLOTS],
    allocated: [bool; PAGE_COUNT],
    data: [[u8; BLOCK]; PAGE_COUNT],
}

impl Ram {
    pub(super) const fn new() -> Self {
        Self {
            nodes: [const { Node::EMPTY }; SLOTS],
            allocated: [false; PAGE_COUNT],
            data: [[0; BLOCK]; PAGE_COUNT],
        }
    }

    pub(super) fn reset(&mut self) {
        self.allocated.fill(false);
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

    pub(super) fn child(&self, parent: u32, name: &[u8]) -> Option<u32> {
        self.nodes
            .iter()
            .position(|node| node.linked && node.parent == parent && node.name() == name)
            .map(Self::inode)
    }

    pub(super) fn children(
        &self,
        parent: u32,
        start: usize,
    ) -> impl Iterator<Item = (usize, u32, u8, &[u8])> {
        self.nodes
            .iter()
            .enumerate()
            .skip(start)
            .filter(move |(_, node)| node.linked && node.parent == parent)
            .map(|(index, node)| {
                let kind = if node.mode & 0xf000 == 0x4000 { 4 } else { 8 };
                (index, Self::inode(index), kind, node.name())
            })
    }

    pub(super) fn add(&mut self, parent: u32, name: &[u8], mode: u16) -> Result<u32> {
        self.check_parent(parent)?;
        let name_len = u8::try_from(name.len()).map_err(|_| EINVAL)?;
        let index = self
            .nodes
            .iter()
            .position(|node| !node.live)
            .ok_or(ENOSPC)?;
        let node = &mut self.nodes[index];
        node.live = true;
        node.linked = true;
        node.parent = parent;
        node.mode = mode;
        node.name_len = name_len;
        node.name[..name.len()].copy_from_slice(name);
        Ok(Self::inode(index))
    }

    pub(super) fn parent(&self, inode: u32) -> Result<u32> {
        Ok(self.get(inode)?.parent)
    }

    fn check_parent(&self, inode: u32) -> Result<()> {
        if inode >= FIRST_INODE && !self.get(inode)?.linked {
            return Err(ENOENT);
        }
        Ok(())
    }

    pub(super) fn rename(
        &mut self,
        inode: u32,
        parent: u32,
        name: &[u8],
        replaced: Option<u32>,
    ) -> Result<()> {
        self.check_parent(parent)?;
        self.get(inode)?;
        let source = Self::index(inode)?;
        let name_len = u8::try_from(name.len()).map_err(|_| EINVAL)?;
        if let Some(target) = replaced {
            self.detach(target)?;
        }
        let node = &mut self.nodes[source];
        node.parent = parent;
        node.name_len = name_len;
        node.name[..name.len()].copy_from_slice(name);
        Ok(())
    }

    pub(super) fn linked_name(&self, inode: u32) -> Result<&[u8]> {
        let node = self.get(inode)?;
        node.linked.then_some(node.name()).ok_or(ENOENT)
    }

    pub(super) fn detach(&mut self, inode: u32) -> Result<()> {
        self.get(inode)?;
        self.nodes[Self::index(inode)?].linked = false;
        Ok(())
    }

    pub(super) fn collect(&mut self, inode: u32) -> Option<u32> {
        let index = Self::index(inode).ok()?;
        if self
            .nodes
            .iter()
            .any(|node| node.live && node.parent == inode)
        {
            return None;
        }
        let node = &mut self.nodes[index];
        if node.live && !node.linked {
            let parent = node.parent;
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
        let links = if !node.linked {
            0
        } else if is_dir {
            2 + self.children(inode, 0).filter(|entry| entry.2 == 4).count() as u16
        } else {
            1
        };
        Ok(Metadata {
            inode,
            mode: node.mode,
            size: node.size as u64,
            uid: 0,
            gid: 0,
            links,
            blocks: node.pages.iter().filter(|&&page| page != 0).count() as u64 * 8,
            atime: node.times[0],
            mtime: node.times[1],
            ctime: node.times[2],
        })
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
                bytes.copy_from_slice(&self.data[usize::from(page - 1)][within..within + count]);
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
        let needed = node.pages[offset / BLOCK..=(end - 1) / BLOCK]
            .iter()
            .filter(|&&page| page == 0)
            .count();
        if self.allocated.iter().filter(|&&used| !used).count() < needed {
            return Err(ENOSPC);
        }
        let mut done = 0;
        while done < input.len() {
            let position = offset + done;
            let within = position % BLOCK;
            let count = (BLOCK - within).min(input.len() - done);
            let page = &mut node.pages[position / BLOCK];
            if *page == 0 {
                let index = self.allocated.iter().position(|&used| !used).unwrap();
                self.allocated[index] = true;
                self.data[index].fill(0);
                *page = index as u16 + 1;
            }
            self.data[usize::from(*page - 1)][within..within + count]
                .copy_from_slice(&input[done..done + count]);
            done += count;
        }
        node.size = node.size.max(end);
        Ok(input.len())
    }

    pub(super) fn truncate(&mut self, inode: u32, size: u64) -> Result<()> {
        self.get(inode)?;
        if size > (MAX_FILE_PAGES * BLOCK) as u64 {
            return Err(EFBIG);
        }
        let size = size as usize;
        let node = &mut self.nodes[Self::index(inode)?];
        if size < node.size {
            for page in &mut node.pages[size.div_ceil(BLOCK)..] {
                if *page != 0 {
                    self.allocated[usize::from(*page - 1)] = false;
                    *page = 0;
                }
            }
            if !size.is_multiple_of(BLOCK) {
                let page = node.pages[size / BLOCK];
                if page != 0 {
                    self.data[usize::from(page - 1)][size % BLOCK..].fill(0);
                }
            }
        }
        node.size = size;
        Ok(())
    }
}
