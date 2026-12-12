// SPDX-License-Identifier: GPL-3.0-only
//! Linux OverlayFS mount, merged namespace, copy-up, whiteout and logical inode identity.
use super::{
    EBUSY, EINVAL, ENOENT, ENOMEM, ENOTDIR, EROFS, Ext4, FIRST_INODE as RAM_FIRST_INODE, FileState,
    MAX_PATH, Metadata, ReadAt, Result, User, ext4, fat, procfs, rtc,
};
use alloc::vec::Vec;

pub(super) const MAX_MOUNTS: usize = 8;
pub(super) const MAX_NODES: usize = 1024;
pub(super) const FIRST_INODE: u32 = super::inotify::FIRST_INODE - MAX_NODES as u32;
pub(super) const LAST_INODE: u32 = super::inotify::FIRST_INODE - 1;
const ENOSPC: isize = -28;

pub(super) const fn contains(inode: u32) -> bool {
    inode >= FIRST_INODE && inode <= LAST_INODE
}

pub(super) struct OverlayMount {
    pub(super) id: u32,
    pub(super) root: u32,
    pub(super) covered: u32,
    pub(super) lower_root: u32,
    pub(super) upper_root: u32,
    pub(super) work_root: u32,
    pub(super) work_sub: u32,
    pub(super) read_only: bool,
    pub(super) source: Vec<u8>,
    pub(super) lower_opt: Vec<u8>,
    pub(super) upper_opt: Vec<u8>,
    pub(super) work_opt: Vec<u8>,
}

#[allow(dead_code)]
pub(super) struct OverlayNode {
    pub(super) live: bool,
    pub(super) mount_id: u32,
    pub(super) parent: u32,
    pub(super) name: Vec<u8>,
    pub(super) upper: Option<u32>,
    pub(super) lower: Option<u32>,
    pub(super) is_dir: bool,
    pub(super) opaque: bool,
    pub(super) unlinked: bool,
    pub(super) pinned_dentry: bool,
}

impl OverlayNode {
    const EMPTY: Self = Self {
        live: false,
        mount_id: 0,
        parent: 0,
        name: Vec::new(),
        upper: None,
        lower: None,
        is_dir: false,
        opaque: false,
        unlinked: false,
        pinned_dentry: false,
    };
}

pub(super) struct OverlayState {
    pub(super) mounts: Vec<OverlayMount>,
    pub(super) nodes: Vec<OverlayNode>,
    next_mount_id: u32,
}

impl OverlayState {
    pub(super) const fn new() -> Self {
        Self {
            mounts: Vec::new(),
            nodes: Vec::new(),
            next_mount_id: 1,
        }
    }

    pub(super) fn reset(&mut self) {
        self.mounts.clear();
        self.nodes.clear();
        self.next_mount_id = 1;
    }

    pub(super) fn mount_by_id(&self, id: u32) -> Option<&OverlayMount> {
        self.mounts.iter().find(|mount| mount.id == id)
    }

    pub(super) fn mount_by_root(&self, root: u32) -> Option<&OverlayMount> {
        self.mounts.iter().find(|mount| mount.root == root)
    }

    pub(super) fn mount_by_covered(&self, covered: u32) -> Option<&OverlayMount> {
        self.mounts.iter().find(|mount| mount.covered == covered)
    }

    pub(super) fn node(&self, inode: u32) -> Result<&OverlayNode> {
        let index = inode
            .checked_sub(FIRST_INODE)
            .map(|i| i as usize)
            .ok_or(EINVAL)?;
        let node = self.nodes.get(index).ok_or(ENOENT)?;
        node.live.then_some(node).ok_or(ENOENT)
    }

    #[allow(dead_code)]
    pub(super) fn node_mut(&mut self, inode: u32) -> Result<&mut OverlayNode> {
        let index = inode
            .checked_sub(FIRST_INODE)
            .map(|i| i as usize)
            .ok_or(EINVAL)?;
        let node = self.nodes.get_mut(index).ok_or(ENOENT)?;
        node.live.then_some(node).ok_or(ENOENT)
    }

    pub(super) fn mount_for_inode(&self, inode: u32) -> Option<&OverlayMount> {
        let node = self.node(inode).ok()?;
        self.mount_by_id(node.mount_id)
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn alloc_node(
        &mut self,
        mount_id: u32,
        parent: u32,
        name: &[u8],
        upper: Option<u32>,
        lower: Option<u32>,
        is_dir: bool,
        opaque: bool,
    ) -> Result<u32> {
        let mut owned_name = Vec::new();
        owned_name
            .try_reserve_exact(name.len())
            .map_err(|_| ENOMEM)?;
        owned_name.extend_from_slice(name);
        let slot = if let Some(pos) = self.nodes.iter().position(|n| !n.live) {
            pos
        } else {
            if self.nodes.len() >= MAX_NODES {
                return Err(ENOSPC);
            }
            self.nodes.try_reserve(1).map_err(|_| ENOMEM)?;
            self.nodes.push(OverlayNode::EMPTY);
            self.nodes.len() - 1
        };
        self.nodes[slot] = OverlayNode {
            live: true,
            mount_id,
            parent,
            name: owned_name,
            upper,
            lower,
            is_dir,
            opaque,
            unlinked: false,
            pinned_dentry: true,
        };
        Ok(FIRST_INODE + slot as u32)
    }

    #[allow(dead_code)]
    pub(super) fn free_node(&mut self, inode: u32) {
        if let Some(index) = inode.checked_sub(FIRST_INODE).map(|i| i as usize)
            && let Some(slot) = self.nodes.get_mut(index)
        {
            *slot = OverlayNode::EMPTY;
        }
    }

    pub(super) fn remove_mount_nodes(&mut self, mount_id: u32) {
        for node in &mut self.nodes {
            if node.live && node.mount_id == mount_id {
                *node = OverlayNode::EMPTY;
            }
        }
        while self.nodes.last().is_some_and(|node| !node.live) {
            self.nodes.pop();
        }
    }
}

struct ParsedOptions<'a> {
    lower: &'a str,
    upper: &'a str,
    work: &'a str,
}

fn parse_overlay_options(options: &str) -> Result<ParsedOptions<'_>> {
    let mut lower = None;
    let mut upper = None;
    let mut work = None;
    for part in options.split(',').filter(|part| !part.is_empty()) {
        let (key, value) = part.split_once('=').ok_or(EINVAL)?;
        if value.is_empty() {
            return Err(EINVAL);
        }
        match key {
            "lowerdir" => {
                // Stage 32A supports a single lowerdir; reject ':' multi-lowerdir explicitly.
                if lower.is_some() || value.contains(':') {
                    return Err(EINVAL);
                }
                lower = Some(value);
            }
            "upperdir" => {
                if upper.is_some() {
                    return Err(EINVAL);
                }
                upper = Some(value);
            }
            "workdir" => {
                if work.is_some() {
                    return Err(EINVAL);
                }
                work = Some(value);
            }
            _ => return Err(EINVAL),
        }
    }
    Ok(ParsedOptions {
        lower: lower.ok_or(EINVAL)?,
        upper: upper.ok_or(EINVAL)?,
        work: work.ok_or(EINVAL)?,
    })
}

fn copy_bytes(input: &[u8]) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    out.try_reserve_exact(input.len()).map_err(|_| ENOMEM)?;
    out.extend_from_slice(input);
    Ok(out)
}

impl FileState {
    fn dir_is_same_or_ancestor<R: ReadAt>(
        &self,
        fs: &mut Ext4<'_, R>,
        ancestor: u32,
        mut node: u32,
    ) -> bool {
        if ancestor == node {
            return true;
        }
        if ancestor >= RAM_FIRST_INODE && node >= RAM_FIRST_INODE {
            return self.ram.borrow().is_ancestor(ancestor, node);
        }
        // Walk upward via general VFS parent traversal (bounded to avoid loops).
        for _ in 0..128 {
            if node == ancestor {
                return true;
            }
            if node == ext4::ROOT || node == 0 {
                return false;
            }
            let parent = if node >= RAM_FIRST_INODE {
                if let Some(mount) = self.tmpfs_root(node) {
                    mount.covered
                } else {
                    match self.ram.borrow().parent(node) {
                        Ok(p) => p,
                        Err(_) => return false,
                    }
                }
            } else if fat::contains(node) {
                match self.mounted_parent(fs, node) {
                    Ok(p) => p,
                    Err(_) => return false,
                }
            } else if contains(node) {
                match self.overlay_parent_inode(fs, node) {
                    Ok(p) => p,
                    Err(_) => return false,
                }
            } else {
                match self.lookup_underlying(fs, node, b"..") {
                    Ok(meta) => meta.inode,
                    Err(_) => return false,
                }
            };
            if parent == node {
                return false;
            }
            node = parent;
        }
        false
    }

    pub(super) fn overlay_parent_inode<R: ReadAt>(
        &self,
        fs: &mut Ext4<'_, R>,
        inode: u32,
    ) -> Result<u32> {
        let overlay = self.overlay.borrow();
        let node = overlay.node(inode)?;
        if node.parent != 0 {
            return Ok(node.parent);
        }
        let mount = overlay.mount_by_id(node.mount_id).ok_or(ENOENT)?;
        let covered = mount.covered;
        drop(overlay);
        if fat::contains(covered) {
            self.mounted_parent(fs, covered)
        } else if let Some(tmpfs) = self.tmpfs_root(covered) {
            self.tmpfs_parent(fs, tmpfs)
        } else if contains(covered) {
            self.overlay_parent_inode(fs, covered)
        } else {
            Ok(self.lookup_underlying(fs, covered, b"..")?.inode)
        }
    }

    pub(super) fn overlay_metadata<R: ReadAt>(
        &self,
        fs: &mut Ext4<'_, R>,
        inode: u32,
    ) -> Result<Metadata> {
        let (upper, lower) = {
            let overlay = self.overlay.borrow();
            let node = overlay.node(inode)?;
            (node.upper, node.lower)
        };
        let real = upper.or(lower).ok_or(ENOENT)?;
        let mut meta = self.metadata(fs, real)?;
        meta.inode = inode;
        Ok(meta)
    }

    pub(super) fn attach_overlay<U: User, R: ReadAt>(
        &mut self,
        fs: &mut Ext4<'_, R>,
        covered: u32,
        read_only: bool,
        options: &str,
        source: &[u8],
    ) -> Result<usize> {
        if self.overlay.borrow().mounts.len() >= MAX_MOUNTS {
            return Err(ENOSPC);
        }
        let parsed = parse_overlay_options(options)?;
        let cwd = self.processes[self.active].cwd;
        let lower_meta = self.resolve(fs, cwd, parsed.lower, true)?;
        let upper_meta = self.resolve(fs, cwd, parsed.upper, true)?;
        let work_meta = self.resolve(fs, cwd, parsed.work, true)?;
        if !lower_meta.is_directory() || !upper_meta.is_directory() || !work_meta.is_directory() {
            return Err(ENOTDIR);
        }
        // Reject synthetic/unsupported lowerdir and non-RAM/read-only upperdir/workdir.
        if procfs::is_proc(lower_meta.inode)
            || lower_meta.inode == rtc::DEV
            || contains(lower_meta.inode)
        {
            return Err(EINVAL);
        }
        if upper_meta.inode < RAM_FIRST_INODE || work_meta.inode < RAM_FIRST_INODE {
            return Err(EROFS);
        }
        self.check_tmpfs_writable(upper_meta.inode)?;
        self.check_tmpfs_writable(work_meta.inode)?;
        if self.filesystem_id(upper_meta.inode) != self.filesystem_id(work_meta.inode) {
            return Err(EINVAL);
        }
        // Reject identical or overlapping lowerdir/upperdir/workdir/mountpoint trees.
        let pairs = [
            (upper_meta.inode, work_meta.inode),
            (lower_meta.inode, upper_meta.inode),
            (lower_meta.inode, work_meta.inode),
            (covered, upper_meta.inode),
            (covered, work_meta.inode),
        ];
        for (a, b) in pairs {
            if self.dir_is_same_or_ancestor(fs, a, b) || self.dir_is_same_or_ancestor(fs, b, a) {
                return Err(EINVAL);
            }
        }
        // Reserve mount metadata buffers before mutating RAM or OverlayState.
        let source_bytes = copy_bytes(if source.is_empty() {
            b"overlay"
        } else {
            source
        })?;
        let lower_opt = copy_bytes(parsed.lower.as_bytes())?;
        let upper_opt = copy_bytes(parsed.upper.as_bytes())?;
        let work_opt = copy_bytes(parsed.work.as_bytes())?;
        self.overlay
            .borrow_mut()
            .mounts
            .try_reserve(1)
            .map_err(|_| ENOMEM)?;

        // Prepare internal staging subdirectory inside workdir (Linux creates "work").
        let now = U::realtime();
        let (work_sub, created_work_sub) = {
            let mut ram = self.ram.borrow_mut();
            if let Some(existing) = ram.child(work_meta.inode, b"work") {
                if !ram.metadata(existing)?.is_directory() {
                    return Err(EINVAL);
                }
                (existing, false)
            } else {
                let sub = ram.add(work_meta.inode, b"work", 0o040000, now)?;
                (sub, true)
            }
        };

        let mount_id = {
            let mut overlay = self.overlay.borrow_mut();
            let id = overlay.next_mount_id;
            overlay.next_mount_id = id.wrapping_add(1).max(1);
            id
        };

        let root = match self.overlay.borrow_mut().alloc_node(
            mount_id,
            0,
            b"",
            Some(upper_meta.inode),
            Some(lower_meta.inode),
            true,
            false,
        ) {
            Ok(root) => root,
            Err(error) => {
                if created_work_sub {
                    let mut ram = self.ram.borrow_mut();
                    if let Some(entry) = ram.entry(work_meta.inode, b"work") {
                        let _ = ram.detach(entry);
                    }
                    let _ = ram.collect(work_sub);
                }
                return Err(error);
            }
        };

        self.overlay.borrow_mut().mounts.push(OverlayMount {
            id: mount_id,
            root,
            covered,
            lower_root: lower_meta.inode,
            upper_root: upper_meta.inode,
            work_root: work_meta.inode,
            work_sub,
            read_only,
            source: source_bytes,
            lower_opt,
            upper_opt,
            work_opt,
        });
        Ok(0)
    }

    pub(super) fn unmount_overlay(&mut self, root: u32) -> Result<usize> {
        let (slot, mount_id, work_root, work_sub) = {
            let overlay = self.overlay.borrow();
            let Some(slot) = overlay.mounts.iter().position(|mount| mount.root == root) else {
                return Err(EINVAL);
            };
            let mount = &overlay.mounts[slot];
            (slot, mount.id, mount.work_root, mount.work_sub)
        };
        let inside = |inode: u32| {
            contains(inode)
                && self
                    .overlay
                    .borrow()
                    .node(inode)
                    .is_ok_and(|node| node.mount_id == mount_id)
        };
        let nested_overlay = self
            .overlay
            .borrow()
            .mounts
            .iter()
            .any(|mount| mount.id != mount_id && inside(mount.covered));
        if self.mount_busy(inside)
            || self.tmpfs.iter().any(|mount| inside(mount.covered))
            || inside(self.mount.borrow().covered)
            || nested_overlay
        {
            return Err(EBUSY);
        }
        self.notify_unmount_fs(root);
        {
            let mut overlay = self.overlay.borrow_mut();
            overlay.remove_mount_nodes(mount_id);
            overlay.mounts.remove(slot);
        }
        // Clean up the internal work/ staging directory if it is empty and still present.
        let mut ram = self.ram.borrow_mut();
        if ram.children(work_sub, 0).next().is_none()
            && let Some(entry) = ram.entry(work_root, b"work")
            && ram.child(work_root, b"work") == Some(work_sub)
        {
            let _ = ram.detach(entry);
            let _ = ram.collect(work_sub);
        }
        Ok(0)
    }

    pub(super) fn overlay_uses_ram_mount(&self, ram_root: u32) -> bool {
        let ram = self.ram.borrow();
        self.overlay.borrow().mounts.iter().any(|mount| {
            ram.mount_root(mount.upper_root) == ram_root
                || ram.mount_root(mount.work_root) == ram_root
                || (mount.lower_root >= RAM_FIRST_INODE
                    && ram.mount_root(mount.lower_root) == ram_root)
        })
    }

    pub(super) fn overlay_uses_inode(&self, inode: u32) -> bool {
        self.overlay.borrow().mounts.iter().any(|mount| {
            mount.covered == inode
                || mount.lower_root == inode
                || mount.upper_root == inode
                || mount.work_root == inode
                || mount.work_sub == inode
        })
    }

    pub(super) fn overlay_root_for_covered(&self, covered: u32) -> Option<u32> {
        self.overlay
            .borrow()
            .mount_by_covered(covered)
            .map(|mount| mount.root)
    }

    pub(super) fn overlay_is_mount_root(&self, inode: u32) -> bool {
        self.overlay.borrow().mount_by_root(inode).is_some()
    }

    pub(super) fn overlay_covered(&self, root: u32) -> Option<u32> {
        self.overlay
            .borrow()
            .mount_by_root(root)
            .map(|mount| mount.covered)
    }

    pub(super) fn overlay_filesystem_id(&self, inode: u32) -> u32 {
        self.overlay
            .borrow()
            .mount_for_inode(inode)
            .map_or(0, |mount| mount.root)
    }

    pub(super) fn overlay_stat_device(&self, inode: u32) -> u32 {
        self.overlay
            .borrow()
            .mount_for_inode(inode)
            .map_or(0, |mount| {
                // Keep OverlayFS anonymous st_dev minors disjoint from EXT4 (0) and tmpfs (1..=1024).
                super::ram::SLOTS as u32 + 1 + (mount.root - FIRST_INODE)
            })
    }

    pub(super) fn overlay_mount_id(&self, root: u32) -> u32 {
        4 + super::ram::SLOTS as u32 + (root - FIRST_INODE)
    }

    pub(super) fn overlay_mount_views(&self) -> Vec<OverlayMountSummary> {
        self.overlay
            .borrow()
            .mounts
            .iter()
            .map(|mount| OverlayMountSummary {
                root: mount.root,
                covered: mount.covered,
                read_only: mount.read_only,
                source: mount.source.clone(),
                lower_opt: mount.lower_opt.clone(),
                upper_opt: mount.upper_opt.clone(),
                work_opt: mount.work_opt.clone(),
            })
            .collect()
    }
}

pub(super) struct OverlayMountSummary {
    pub(super) root: u32,
    pub(super) covered: u32,
    pub(super) read_only: bool,
    pub(super) source: Vec<u8>,
    pub(super) lower_opt: Vec<u8>,
    pub(super) upper_opt: Vec<u8>,
    pub(super) work_opt: Vec<u8>,
}

const _: () = assert!(FIRST_INODE > 1 << 24);
const _: () = assert!(MAX_PATH >= 4096);
