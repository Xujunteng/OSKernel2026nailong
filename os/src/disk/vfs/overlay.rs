// SPDX-License-Identifier: GPL-3.0-only
//! Linux OverlayFS mount, merged namespace, copy-up, whiteout and logical inode identity.
//!
//! 一次路径查找返回合并视图中的节点。复制到上层改变的是承载数据的对象，
//! 已打开文件仍需按原逻辑节点识别。查找、复制和删除必须对同名下层项的
//! 可见性作出一致判断，否则删除之后再查找会让旧文件重新出现。
use super::{
    EBUSY, EINVAL, ENOENT, ENOMEM, ENOTDIR, EROFS, Ext4, FIRST_INODE as RAM_FIRST_INODE, FileState,
    IO_BYTES, MAX_PATH, Metadata, ReadAt, Result, User, errno, ext2, ext4, fat, procfs, ram, rtc,
};
use alloc::vec::Vec;
use core::fmt::Write as _;
use core::ops::Range;

pub(super) const MAX_MOUNTS: usize = 8;
pub(super) const MAX_NODES: usize = 1024;
pub(super) const FIRST_INODE: u32 = super::fanotify::FIRST_INODE - MAX_NODES as u32;
pub(super) const LAST_INODE: u32 = super::fanotify::FIRST_INODE - 1;
const ENOSPC: isize = -28;

type UpperEntry = (u32, u8, Vec<u8>, bool);

pub(super) const fn contains(inode: u32) -> bool {
    inode >= FIRST_INODE && inode <= LAST_INODE
}

pub(super) struct OverlayMount {
    pub(super) backing_mounts: [u32; 3],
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
    };
}

pub(super) struct OverlayState {
    pub(super) mounts: Vec<OverlayMount>,
    pub(super) nodes: Vec<OverlayNode>,
    next_mount_id: u32,
    next_work_seq: u64,
}

impl OverlayState {
    pub(super) const fn new() -> Self {
        Self {
            mounts: Vec::new(),
            nodes: Vec::new(),
            next_mount_id: 1,
            next_work_seq: 1,
        }
    }

    pub(super) fn reset(&mut self) {
        self.mounts.clear();
        self.nodes.clear();
        self.next_mount_id = 1;
        self.next_work_seq = 1;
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
        };
        Ok(FIRST_INODE + slot as u32)
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn iget_or_create(
        &mut self,
        mount_id: u32,
        parent: u32,
        name: &[u8],
        upper: Option<u32>,
        lower: Option<u32>,
        is_dir: bool,
        opaque: bool,
    ) -> Result<u32> {
        let existing = if let Some(u) = upper {
            self.nodes
                .iter()
                .position(|n| n.live && !n.unlinked && n.mount_id == mount_id && n.upper == Some(u))
        } else if let Some(l) = lower {
            self.nodes.iter().position(|n| {
                n.live
                    && !n.unlinked
                    && n.mount_id == mount_id
                    && n.upper.is_none()
                    && n.lower == Some(l)
            })
        } else {
            None
        };
        if let Some(index) = existing {
            let mut owned_name = Vec::new();
            owned_name
                .try_reserve_exact(name.len())
                .map_err(|_| ENOMEM)?;
            owned_name.extend_from_slice(name);
            let node = &mut self.nodes[index];
            node.parent = parent;
            node.name = owned_name;
            node.is_dir = is_dir;
            node.opaque = opaque;
            if is_dir {
                node.lower = if opaque { None } else { lower };
            }
            return Ok(FIRST_INODE + index as u32);
        }
        self.alloc_node(mount_id, parent, name, upper, lower, is_dir, opaque)
    }

    pub(super) fn free_node(&mut self, inode: u32) {
        if let Some(index) = inode.checked_sub(FIRST_INODE).map(|i| i as usize)
            && let Some(slot) = self.nodes.get_mut(index)
        {
            *slot = OverlayNode::EMPTY;
        }
    }

    pub(super) fn remove_mount_nodes(&mut self, mount_id: u32) -> Vec<u32> {
        let mut unlinked_uppers = Vec::new();
        for node in &mut self.nodes {
            if node.live && node.mount_id == mount_id {
                if node.unlinked
                    && let Some(u_ino) = node.upper
                {
                    let _ = unlinked_uppers.try_reserve(1);
                    if unlinked_uppers.len() < unlinked_uppers.capacity() {
                        unlinked_uppers.push(u_ino);
                    }
                }
                *node = OverlayNode::EMPTY;
            }
        }
        while self.nodes.last().is_some_and(|node| !node.live) {
            self.nodes.pop();
        }
        unlinked_uppers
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
    pub(super) fn dir_is_same_or_ancestor<R: ReadAt>(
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
            } else if fat::contains(node) || ext2::contains(node) {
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
        if fat::contains(covered) || ext2::contains(covered) {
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

    pub(super) fn overlay_unlinked(&self, inode: u32) -> bool {
        self.overlay
            .borrow()
            .node(inode)
            .is_ok_and(|node| node.unlinked)
    }

    pub(super) fn overlay_node_name(&self, inode: u32) -> Result<(u32, Vec<u8>, bool)> {
        let overlay = self.overlay.borrow();
        let node = overlay.node(inode)?;
        Ok((node.parent, copy_bytes(&node.name)?, node.unlinked))
    }

    pub(super) fn overlay_real_inode(&self, inode: u32) -> Result<u32> {
        let overlay = self.overlay.borrow();
        let node = overlay.node(inode)?;
        node.upper.or(node.lower).ok_or(ENOENT)
    }

    pub(super) fn overlay_check_writable(&self, inode: u32) -> Result<()> {
        let (read_only, upper_root) = {
            let overlay = self.overlay.borrow();
            let mount = overlay.mount_for_inode(inode).ok_or(ENOENT)?;
            (mount.read_only, mount.upper_root)
        };
        if read_only {
            return Err(EROFS);
        }
        if ext2::contains(upper_root) {
            if !self.ext2_mount.borrow().writable() {
                return Err(EROFS);
            }
            return Ok(());
        }
        self.check_tmpfs_writable(upper_root)
    }

    fn ovl_upper_child(&self, dir: u32, name: &[u8]) -> Option<u32> {
        if ext2::contains(dir) {
            self.ext2_media()
                .ok()
                .and_then(|mut disk| self.ext2_mount.borrow().lookup(&mut disk, dir, name).ok())
                .map(|m| m.inode)
        } else {
            self.ram.borrow().child(dir, name)
        }
    }

    // 白化项表示这里明确隐藏了一个下层名字。它与上层查找未命中的处理相反，
    // 即使下层存在同名文件也不能继续向下查找。
    fn ovl_upper_is_whiteout(&self, ino: u32) -> bool {
        if ext2::contains(ino) {
            self.ext2_media()
                .ok()
                .and_then(|mut disk| self.ext2_mount.borrow().metadata(&mut disk, ino).ok())
                .is_some_and(|m| m.mode & 0o170000 == 0o020000 && m.rdev == 0)
        } else {
            self.ram.borrow().is_whiteout(ino)
        }
    }

    fn ovl_upper_is_opaque(&self, ino: u32) -> bool {
        if ext2::contains(ino) {
            self.ext2_media()
                .ok()
                .and_then(|mut disk| {
                    self.ext2_mount
                        .borrow()
                        .get_xattr(&mut disk, ino, b"trusted.overlay.opaque")
                        .ok()
                })
                .as_deref()
                == Some(b"y")
        } else {
            self.ram
                .borrow()
                .get_raw_xattr(ino, b"trusted.overlay.opaque")
                == Some(b"y")
        }
    }

    fn ovl_upper_is_unlinked(&self, ino: u32) -> bool {
        if ext2::contains(ino) {
            self.ext2_media()
                .is_ok_and(|mut disk| self.ext2_mount.borrow().is_unlinked(&mut disk, ino))
        } else {
            self.ram.borrow().unlinked(ino)
        }
    }

    fn ovl_upper_set_opaque(&mut self, ino: u32, now: Option<(i64, u32)>) -> Result<()> {
        if ext2::contains(ino) {
            self.ext2_mount.borrow_mut().set_xattr(
                &mut self.ext2_media()?,
                ino,
                b"trusted.overlay.opaque",
                b"y",
                false,
                false,
                now.map_or(0, |t| t.0),
            )
        } else {
            self.ram
                .borrow_mut()
                .set_raw_xattr(ino, b"trusted.overlay.opaque", b"y")
        }
    }

    fn ovl_upper_add_whiteout(
        &mut self,
        dir: u32,
        name: &[u8],
        now: Option<(i64, u32)>,
    ) -> Result<u32> {
        if ext2::contains(dir) {
            self.ext2_mount.borrow_mut().mknod(
                &mut self.ext2_media()?,
                dir,
                name,
                0o020000,
                0,
                0,
                0,
                now.map_or(0, |t| t.0),
            )
        } else {
            self.ram.borrow_mut().add_whiteout(dir, name, now)
        }
    }

    fn ovl_upper_list(&self, dir: u32) -> Result<Vec<UpperEntry>> {
        let mut raw_upper: Vec<UpperEntry> = Vec::new();
        if ext2::contains(dir) {
            let mut disk = self.ext2_media()?;
            let ext2 = self.ext2_mount.borrow();
            let mut oom = false;
            ext2.directory(&mut disk, dir, 0, dir, |child_ino, kind, name, _| {
                if matches!(name, b"." | b"..") {
                    return true;
                }
                if raw_upper.try_reserve(1).is_err() {
                    oom = true;
                    return false;
                }
                match copy_bytes(name) {
                    Ok(copied) => {
                        raw_upper.push((child_ino, kind, copied, false));
                        true
                    }
                    Err(_) => {
                        oom = true;
                        false
                    }
                }
            })?;
            if oom {
                return Err(ENOMEM);
            }
            for item in &mut raw_upper {
                if item.1 == 2 {
                    item.3 = ext2
                        .metadata(&mut disk, item.0)
                        .is_ok_and(|m| m.mode & 0o170000 == 0o020000 && m.rdev == 0);
                }
            }
        } else {
            let ram = self.ram.borrow();
            for (_, child_ino, kind, name) in ram.children(dir, 0) {
                let wh = ram.is_whiteout(child_ino);
                raw_upper.try_reserve(1).map_err(|_| ENOMEM)?;
                raw_upper.push((child_ino, kind, copy_bytes(name)?, wh));
            }
        }
        Ok(raw_upper)
    }

    fn ovl_upper_copy_xattrs(
        &mut self,
        lower_ino: u32,
        upper_ino: u32,
        now: Option<(i64, u32)>,
    ) -> Result<()> {
        if lower_ino >= RAM_FIRST_INODE && upper_ino >= RAM_FIRST_INODE {
            return self.ram.borrow_mut().copy_xattrs(lower_ino, upper_ino);
        }
        let mut pairs: Vec<(Vec<u8>, Vec<u8>)> = Vec::new();
        if ext2::contains(lower_ino) {
            let mut disk = self.ext2_media()?;
            let ext2 = self.ext2_mount.borrow();
            let total = ext2.list_xattr(&mut disk, lower_ino, |_| true, None)?;
            if total != 0 {
                let mut names = Vec::new();
                names.try_reserve_exact(total).map_err(|_| ENOMEM)?;
                names.resize(total, 0);
                ext2.list_xattr(&mut disk, lower_ino, |_| true, Some(&mut names))?;
                for name in names.split(|&b| b == 0).filter(|n| !n.is_empty()) {
                    if name.starts_with(b"trusted.overlay.") {
                        continue;
                    }
                    if let Ok(val) = ext2.get_xattr(&mut disk, lower_ino, name) {
                        pairs.try_reserve(1).map_err(|_| ENOMEM)?;
                        pairs.push((copy_bytes(name)?, val));
                    }
                }
            }
        } else if lower_ino >= RAM_FIRST_INODE {
            let ram = self.ram.borrow();
            let total = ram.list_xattr(lower_ino, |_| true, None)?;
            if total != 0 {
                let mut names = Vec::new();
                names.try_reserve_exact(total).map_err(|_| ENOMEM)?;
                names.resize(total, 0);
                ram.list_xattr(lower_ino, |_| true, Some(&mut names))?;
                for name in names.split(|&b| b == 0).filter(|n| !n.is_empty()) {
                    if name.starts_with(b"trusted.overlay.") {
                        continue;
                    }
                    if let Ok(val) = ram.get_xattr(lower_ino, name) {
                        pairs.try_reserve(1).map_err(|_| ENOMEM)?;
                        pairs.push((copy_bytes(name)?, copy_bytes(val)?));
                    }
                }
            }
        }
        let sec = now.map_or(0, |t| t.0);
        for (name, val) in pairs {
            if ext2::contains(upper_ino) {
                self.ext2_mount.borrow_mut().set_xattr(
                    &mut self.ext2_media()?,
                    upper_ino,
                    &name,
                    &val,
                    false,
                    false,
                    sec,
                )?;
            } else {
                self.ram
                    .borrow_mut()
                    .set_raw_xattr(upper_ino, &name, &val)?;
            }
        }
        Ok(())
    }

    fn ovl_upper_cleanup_work_dir(&mut self, work_root: u32, work_sub: u32) {
        if ext2::contains(work_root) {
            if self.ext2_mount.borrow().writable()
                && let Ok(mut disk) = self.ext2_media()
                && self
                    .ext2_mount
                    .borrow()
                    .lookup(&mut disk, work_root, b"work")
                    .ok()
                    .map(|m| m.inode)
                    == Some(work_sub)
                && self
                    .ext2_mount
                    .borrow_mut()
                    .rmdir(&mut disk, work_root, b"work", 0)
                    .is_ok()
            {
                let _ = self
                    .ext2_mount
                    .borrow_mut()
                    .reclaim_inode(&mut disk, work_sub, 0);
            }
            return;
        }
        let mut ram = self.ram.borrow_mut();
        if ram.children(work_sub, 0).next().is_none()
            && let Some(entry) = ram.entry(work_root, b"work")
            && ram.child(work_root, b"work") == Some(work_sub)
        {
            let _ = ram.detach(entry);
            let _ = ram.collect(work_sub);
        }
    }

    // 要在上层创建子项，必须先有对应的上层父目录。逐级补目录时保留原来的
    // 下层关系，否则只写入一个文件就可能使同目录下其他下层文件不可见。
    pub(super) fn overlay_ensure_upper_dir<R: ReadAt>(
        &mut self,
        fs: &mut Ext4<'_, R>,
        dir_ino: u32,
        now: Option<(i64, u32)>,
    ) -> Result<u32> {
        let (parent, name, upper, lower, is_dir) = {
            let overlay = self.overlay.borrow();
            let node = overlay.node(dir_ino)?;
            (
                node.parent,
                copy_bytes(&node.name)?,
                node.upper,
                node.lower,
                node.is_dir,
            )
        };
        if !is_dir {
            return Err(ENOTDIR);
        }
        if let Some(u_dir) = upper {
            return Ok(u_dir);
        }
        self.overlay_check_writable(dir_ino)?;
        let lower_dir = lower.ok_or(ENOENT)?;
        if parent == 0 {
            return Err(EROFS);
        }
        let parent_upper = self.overlay_ensure_upper_dir(fs, parent, now)?;
        let lower_meta = self.metadata(fs, lower_dir)?;
        let u_dir = if ext2::contains(parent_upper) {
            let sec = now.map_or(0, |t| t.0);
            let _ = self.overlay_clear_whiteout(parent_upper, &name)?;
            let created = self.ext2_mount.borrow_mut().mkdir(
                &mut self.ext2_media()?,
                parent_upper,
                &name,
                lower_meta.mode & 0o7777,
                lower_meta.uid,
                lower_meta.gid,
                sec,
            )?;
            let setup: Result<()> = (|| {
                self.ext2_mount.borrow_mut().set_times(
                    &mut self.ext2_media()?,
                    created,
                    Some(lower_meta.atime.0),
                    Some(lower_meta.mtime.0),
                    sec,
                )?;
                self.ovl_upper_copy_xattrs(lower_dir, created, now)
            })();
            if let Err(error) = setup {
                if let Ok(mut disk) = self.ext2_media() {
                    let _ = self
                        .ext2_mount
                        .borrow_mut()
                        .rmdir(&mut disk, parent_upper, &name, sec);
                    let _ = self
                        .ext2_mount
                        .borrow_mut()
                        .reclaim_inode(&mut disk, created, sec);
                }
                return Err(error);
            }
            created
        } else {
            let mut ram = self.ram.borrow_mut();
            let replaced = ram.entry(parent_upper, &name);
            let existing_is_wh = replaced
                .and_then(|_| ram.child(parent_upper, &name))
                .is_some_and(|c| ram.is_whiteout(c));
            if replaced.is_some() && !existing_is_wh {
                return Err(super::EEXIST);
            }
            if let Some(wh_entry) = replaced {
                let wh_ino = ram.child(parent_upper, &name).expect("whiteout inode");
                ram.detach(wh_entry)?;
                let _ = ram.collect(wh_ino);
            }
            let created = ram.add(
                parent_upper,
                &name,
                0o040000 | (lower_meta.mode & 0o7777),
                now,
            )?;
            let setup = ram.copy_metadata(created, lower_meta);
            if let Err(error) = setup {
                let _ = ram.detach(ram::Entry::node(created));
                let _ = ram.collect(created);
                return Err(error);
            }
            drop(ram);
            if let Err(error) = self.ovl_upper_copy_xattrs(lower_dir, created, now) {
                let mut ram = self.ram.borrow_mut();
                let _ = ram.detach(ram::Entry::node(created));
                let _ = ram.collect(created);
                return Err(error);
            }
            created
        };
        let mut overlay = self.overlay.borrow_mut();
        let node = overlay.node_mut(dir_ino)?;
        node.upper = Some(u_dir);
        Ok(u_dir)
    }

    /// 写入前为下层普通文件建立上层副本。已有上层节点时直接复用，
    /// 避免第二次打开时以旧的下层内容覆盖已写数据。
    pub(super) fn overlay_copy_up_file<R: ReadAt>(
        &mut self,
        fs: &mut Ext4<'_, R>,
        inode: u32,
        skip_data: bool,
        now: Option<(i64, u32)>,
    ) -> Result<u32> {
        self.overlay_check_writable(inode)?;
        // 在递归处理父目录前取出所需字段，结束对 overlay 的借用。
        // 复制文件名使后续分配节点时不必继续持有原目录项的引用。
        let (parent, name, upper, lower, is_dir, work_sub) = {
            let overlay = self.overlay.borrow();
            let node = overlay.node(inode)?;
            let mount = overlay.mount_by_id(node.mount_id).ok_or(ENOENT)?;
            (
                node.parent,
                copy_bytes(&node.name)?,
                node.upper,
                node.lower,
                node.is_dir,
                mount.work_sub,
            )
        };
        if is_dir {
            return Err(super::EISDIR);
        }
        if let Some(u_ino) = upper {
            return Ok(u_ino);
        }
        let lower_ino = lower.ok_or(ENOENT)?;
        let parent_upper = self.overlay_ensure_upper_dir(fs, parent, now)?;
        let lower_meta = self.metadata(fs, lower_ino)?;
        let seq = {
            let mut overlay = self.overlay.borrow_mut();
            let seq = overlay.next_work_seq;
            overlay.next_work_seq = seq.wrapping_add(1).max(1);
            seq
        };
        // RAM 和 ext2 都先用工作目录里的临时名接收内容。数据、属性与目标名
        // 分开准备，避免复制中途空间耗尽时让读者看到只有前半段的新文件。
        let mut stage_name = alloc::string::String::new();
        let _ = write!(stage_name, "#cu{seq}");
        let staged = if ext2::contains(parent_upper) {
            let sec = now.map_or(0, |t| t.0);
            let staged = if lower_meta.is_symlink() {
                let mut target = [0u8; MAX_PATH];
                let len = if lower_ino >= RAM_FIRST_INODE {
                    self.ram.borrow().read(lower_ino, 0, &mut target)?
                } else if ext2::contains(lower_ino) {
                    self.ext2_mount.borrow().read_link(
                        &mut self.ext2_media()?,
                        lower_ino,
                        &mut target,
                    )?
                } else {
                    fs.read_link(lower_ino, &mut target).map_err(errno)?
                };
                self.ext2_mount.borrow_mut().symlink(
                    &mut self.ext2_media()?,
                    work_sub,
                    stage_name.as_bytes(),
                    &target[..len],
                    lower_meta.uid,
                    lower_meta.gid,
                    sec,
                )?
            } else if lower_meta.is_file() {
                self.ext2_mount.borrow_mut().create_file(
                    &mut self.ext2_media()?,
                    work_sub,
                    stage_name.as_bytes(),
                    lower_meta.mode & 0o7777,
                    lower_meta.uid,
                    lower_meta.gid,
                    sec,
                )?
            } else {
                self.ext2_mount.borrow_mut().mknod(
                    &mut self.ext2_media()?,
                    work_sub,
                    stage_name.as_bytes(),
                    lower_meta.mode,
                    lower_meta.rdev,
                    lower_meta.uid,
                    lower_meta.gid,
                    sec,
                )?
            };
            let copy_result: Result<()> = (|| {
                if !skip_data && lower_meta.is_file() && lower_meta.size > 0 {
                    let mut buf = [0u8; IO_BYTES];
                    let mut offset = 0u64;
                    while offset < lower_meta.size {
                        let want = (lower_meta.size - offset).min(buf.len() as u64) as usize;
                        let read = self.read_node(fs, lower_ino, offset, &mut buf[..want])?;
                        if read == 0 {
                            break;
                        }
                        let written = self.ext2_mount.borrow_mut().write_file(
                            &mut self.ext2_media()?,
                            staged,
                            offset,
                            &buf[..read],
                            sec,
                        )?;
                        if written != read {
                            return Err(ENOSPC);
                        }
                        offset += read as u64;
                    }
                }
                self.ext2_mount.borrow_mut().set_times(
                    &mut self.ext2_media()?,
                    staged,
                    Some(lower_meta.atime.0),
                    Some(lower_meta.mtime.0),
                    sec,
                )?;
                self.ovl_upper_copy_xattrs(lower_ino, staged, now)?;
                if let Some(existing) = self.ovl_upper_child(parent_upper, &name)
                    && !self.ovl_upper_is_whiteout(existing)
                {
                    return Err(super::EEXIST);
                }
                let replaced = self.ext2_mount.borrow_mut().rename(
                    &mut self.ext2_media()?,
                    work_sub,
                    stage_name.as_bytes(),
                    parent_upper,
                    &name,
                    false,
                    sec,
                )?;
                if let Some((wh_ino, true)) = replaced {
                    let _ = self.ext2_mount.borrow_mut().reclaim_inode(
                        &mut self.ext2_media()?,
                        wh_ino,
                        sec,
                    );
                }
                Ok(())
            })();
            // 失败时临时目录项和其引用的 inode 是两层资源。清理暂存对象后仍需
            // 返回原始复制错误，便于调用方区分写入不足与路径查找失败。
            if let Err(error) = copy_result {
                if let Ok(mut disk) = self.ext2_media() {
                    let _ = self.ext2_mount.borrow_mut().unlink(
                        &mut disk,
                        work_sub,
                        stage_name.as_bytes(),
                        sec,
                    );
                    let _ = self
                        .ext2_mount
                        .borrow_mut()
                        .reclaim_inode(&mut disk, staged, sec);
                }
                return Err(error);
            }
            staged
        } else {
            let staged =
                self.ram
                    .borrow_mut()
                    .add(work_sub, stage_name.as_bytes(), lower_meta.mode, now)?;

            let copy_result: Result<()> = (|| {
                if !skip_data && lower_meta.is_file() && lower_meta.size > 0 {
                    let mut buf = [0u8; IO_BYTES];
                    let mut offset = 0u64;
                    while offset < lower_meta.size {
                        let want = (lower_meta.size - offset).min(buf.len() as u64) as usize;
                        let read = self.read_node(fs, lower_ino, offset, &mut buf[..want])?;
                        if read == 0 {
                            break;
                        }
                        let written = self.ram.borrow_mut().write(staged, offset, &buf[..read])?;
                        if written != read {
                            return Err(ENOSPC);
                        }
                        offset += read as u64;
                    }
                } else if lower_meta.is_symlink() && lower_meta.size > 0 {
                    let mut target = [0u8; MAX_PATH];
                    let len = if lower_ino >= RAM_FIRST_INODE {
                        self.ram.borrow().read(lower_ino, 0, &mut target)?
                    } else if ext2::contains(lower_ino) {
                        self.ext2_mount.borrow().read_link(
                            &mut self.ext2_media()?,
                            lower_ino,
                            &mut target,
                        )?
                    } else {
                        fs.read_link(lower_ino, &mut target).map_err(errno)?
                    };
                    self.ram.borrow_mut().write(staged, 0, &target[..len])?;
                }
                self.ovl_upper_copy_xattrs(lower_ino, staged, now)?;
                let mut ram = self.ram.borrow_mut();
                ram.copy_metadata(staged, lower_meta)?;
                let replaced = ram.entry(parent_upper, &name);
                let replaced_wh_ino = replaced.and_then(|_| {
                    let child = ram.child(parent_upper, &name)?;
                    ram.is_whiteout(child).then_some(child)
                });
                if replaced.is_some() && replaced_wh_ino.is_none() {
                    return Err(super::EEXIST);
                }
                ram.rename(
                    ram::Entry::node(staged),
                    parent_upper,
                    &name,
                    replaced_wh_ino.and(replaced),
                )?;
                if let Some(wh_ino) = replaced_wh_ino {
                    let _ = ram.collect(wh_ino);
                }
                ram.touch_times(parent_upper, true, true, now);
                Ok(())
            })();

            if let Err(error) = copy_result {
                let mut ram = self.ram.borrow_mut();
                let _ = ram.detach(ram::Entry::node(staged));
                let _ = ram.collect(staged);
                return Err(error);
            }
            staged
        };

        let mut overlay = self.overlay.borrow_mut();
        let node = overlay.node_mut(inode)?;
        node.upper = Some(staged);
        Ok(staged)
    }

    pub(super) fn overlay_truncate<R: ReadAt>(
        &mut self,
        fs: &mut Ext4<'_, R>,
        inode: u32,
        size: u64,
        now: Option<(i64, u32)>,
    ) -> Result<Option<(u64, usize)>> {
        let upper = self.overlay_copy_up_file(fs, inode, size == 0, now)?;
        if ext2::contains(upper) {
            self.ext2_mount.borrow_mut().truncate(
                &mut self.ext2_media()?,
                upper,
                size,
                now.map_or(0, |t| t.0),
            )?;
            return Ok(None);
        }
        let mut ram = self.ram.borrow_mut();
        let invalidation = ram.truncate(upper, size)?;
        ram.touch_times(upper, true, true, now);
        Ok(invalidation)
    }

    pub(super) fn overlay_fallocate<R: ReadAt>(
        &mut self,
        fs: &mut Ext4<'_, R>,
        inode: u32,
        range: Range<u64>,
        mode: ram::FallocateMode,
        now: Option<(i64, u32)>,
    ) -> Result<Option<(u64, usize)>> {
        let upper = self.overlay_copy_up_file(fs, inode, false, now)?;
        if ext2::contains(upper) {
            return Err(-95); // EOPNOTSUPP
        }
        let budget = self.logical_fallocate_budget();
        self.ram
            .borrow_mut()
            .fallocate(upper, range, mode, now, budget)
    }

    fn overlay_clear_whiteout(&mut self, parent_upper: u32, name: &[u8]) -> Result<bool> {
        if ext2::contains(parent_upper) {
            let Some(child) = self.ovl_upper_child(parent_upper, name) else {
                return Ok(false);
            };
            if !self.ovl_upper_is_whiteout(child) {
                return Err(super::EEXIST);
            }
            let mut disk = self.ext2_media()?;
            let mut ext2 = self.ext2_mount.borrow_mut();
            let (unlinked_ino, zero) = ext2.unlink(&mut disk, parent_upper, name, 0)?;
            if zero {
                let _ = ext2.reclaim_inode(&mut disk, unlinked_ino, 0);
            }
            return Ok(true);
        }
        let mut ram = self.ram.borrow_mut();
        let Some(child) = ram.child(parent_upper, name) else {
            return Ok(false);
        };
        if !ram.is_whiteout(child) {
            return Err(super::EEXIST);
        }
        let entry = ram.entry(parent_upper, name).expect("whiteout entry");
        ram.detach(entry)?;
        let _ = ram.collect(child);
        Ok(true)
    }

    pub(super) fn overlay_tmpfile(&mut self, dir: u32, upper: u32) -> Result<u32> {
        let overlay = self.overlay.get_mut();
        let id = overlay.node(dir)?.mount_id;
        match overlay.alloc_node(id, dir, b"#tmpfile", Some(upper), None, false, false) {
            Ok(inode) => {
                overlay.node_mut(inode)?.unlinked = true;
                Ok(inode)
            }
            Err(err) => {
                if ext2::contains(upper) {
                    if let Ok(mut disk) = self.ext2_media() {
                        let _ = self
                            .ext2_mount
                            .borrow_mut()
                            .reclaim_inode(&mut disk, upper, 0);
                    }
                } else {
                    self.ram.borrow_mut().collect(upper);
                }
                Err(err)
            }
        }
    }

    pub(super) fn overlay_link<R: ReadAt>(
        &mut self,
        fs: &mut Ext4<'_, R>,
        source: u32,
        parent: u32,
        name: &[u8],
        now: Option<(i64, u32)>,
    ) -> Result<()> {
        let anonymous = {
            let overlay = self.overlay.borrow();
            let node = overlay.node(source)?;
            if node.unlinked && node.upper.is_none() {
                return Err(ENOENT);
            }
            node.unlinked.then(|| copy_bytes(name)).transpose()?
        };
        let upper = self.overlay_copy_up_file(fs, source, false, now)?;
        let dest = self.overlay_ensure_upper_dir(fs, parent, now)?;
        if ext2::contains(dest) {
            let had_wh = self.overlay_clear_whiteout(dest, name)?;
            let link_res = self.ext2_mount.borrow_mut().link(
                &mut self.ext2_media()?,
                upper,
                dest,
                name,
                now.map_or(0, |t| t.0),
            );
            if let Err(err) = link_res {
                if had_wh {
                    let _ = self.ovl_upper_add_whiteout(dest, name, now);
                }
                return Err(err);
            }
        } else {
            let mut ram = self.ram.borrow_mut();
            let whiteout = if let Some(child) = ram.child(dest, name) {
                if !ram.is_whiteout(child) {
                    return Err(super::EEXIST);
                }
                Some((ram.entry(dest, name).ok_or(ENOENT)?, child))
            } else {
                None
            };
            // Allocate the alias before retiring the whiteout. Both operations
            // run under the same exclusive RAM borrow, so ENOSPC leaves it intact.
            ram.link(upper, dest, name, now)?;
            if let Some((entry, inode)) = whiteout {
                ram.detach(entry)?;
                ram.collect(inode);
            }
            ram.touch_times(dest, true, true, now);
        }
        if let Some(name) = anonymous {
            let node = self.overlay.get_mut().node_mut(source)?;
            node.name = name;
            node.parent = parent;
            node.unlinked = false;
        }
        Ok(())
    }

    pub(super) fn overlay_create_file<R: ReadAt>(
        &mut self,
        fs: &mut Ext4<'_, R>,
        parent: u32,
        name: &[u8],
        mode: u16,
        now: Option<(i64, u32)>,
    ) -> Result<u32> {
        self.overlay_check_writable(parent)?;
        let mount_id = self.overlay.borrow().node(parent)?.mount_id;
        let parent_upper = self.overlay_ensure_upper_dir(fs, parent, now)?;
        // 为新文件腾出名字之前先记下白化项。创建上层对象和分配合并节点
        // 都可能失败，两条失败路径都要尝试恢复遮挡，避免下层同名项重新可见。
        let had_wh = self.overlay_clear_whiteout(parent_upper, name)?;
        let created = if ext2::contains(parent_upper) {
            let create_res = self.ext2_mount.borrow_mut().create_file(
                &mut self.ext2_media()?,
                parent_upper,
                name,
                mode & 0o7777,
                self.credentials.uid.fs,
                self.credentials.gid.fs,
                now.map_or(0, |t| t.0),
            );
            match create_res {
                Ok(ino) => ino,
                Err(error) => {
                    if had_wh {
                        let _ = self.ovl_upper_add_whiteout(parent_upper, name, now);
                    }
                    return Err(error);
                }
            }
        } else {
            let create_res = self.ram.borrow_mut().add(parent_upper, name, mode, now);
            match create_res {
                Ok(ino) => ino,
                Err(error) => {
                    if had_wh {
                        let _ = self.ram.borrow_mut().add_whiteout(parent_upper, name, now);
                    }
                    return Err(error);
                }
            }
        };
        let alloc_res = self.overlay.borrow_mut().alloc_node(
            mount_id,
            parent,
            name,
            Some(created),
            None,
            false,
            false,
        );
        match alloc_res {
            Ok(ovl_ino) => Ok(ovl_ino),
            Err(error) => {
                if ext2::contains(parent_upper) {
                    if let Ok(mut disk) = self.ext2_media() {
                        let _ =
                            self.ext2_mount
                                .borrow_mut()
                                .unlink(&mut disk, parent_upper, name, 0);
                        let _ = self
                            .ext2_mount
                            .borrow_mut()
                            .reclaim_inode(&mut disk, created, 0);
                    }
                    if had_wh {
                        let _ = self.ovl_upper_add_whiteout(parent_upper, name, now);
                    }
                } else {
                    let mut ram = self.ram.borrow_mut();
                    let _ = ram.detach(ram::Entry::node(created));
                    let _ = ram.collect(created);
                    if had_wh {
                        let _ = ram.add_whiteout(parent_upper, name, now);
                    }
                }
                Err(error)
            }
        }
    }

    pub(super) fn overlay_mkdir<R: ReadAt>(
        &mut self,
        fs: &mut Ext4<'_, R>,
        parent: u32,
        name: &[u8],
        mode: u16,
        now: Option<(i64, u32)>,
    ) -> Result<u32> {
        self.overlay_check_writable(parent)?;
        let (mount_id, parent_lower, parent_opaque) = {
            let overlay = self.overlay.borrow();
            let node = overlay.node(parent)?;
            (node.mount_id, node.lower, node.opaque)
        };
        let parent_upper = self.overlay_ensure_upper_dir(fs, parent, now)?;
        let lower_had_entry = !parent_opaque
            && parent_lower.is_some_and(|l_dir| self.overlay_lookup_lower(fs, l_dir, name).is_ok());
        let had_wh = self.overlay_clear_whiteout(parent_upper, name)?;
        let opaque = had_wh || lower_had_entry;
        let created = if ext2::contains(parent_upper) {
            let mkdir_res = self.ext2_mount.borrow_mut().mkdir(
                &mut self.ext2_media()?,
                parent_upper,
                name,
                mode & 0o7777,
                self.credentials.uid.fs,
                self.credentials.gid.fs,
                now.map_or(0, |t| t.0),
            );
            match mkdir_res {
                Ok(ino) => ino,
                Err(error) => {
                    if had_wh {
                        let _ = self.ovl_upper_add_whiteout(parent_upper, name, now);
                    }
                    return Err(error);
                }
            }
        } else {
            let mkdir_res = self.ram.borrow_mut().add(parent_upper, name, mode, now);
            match mkdir_res {
                Ok(ino) => ino,
                Err(error) => {
                    if had_wh {
                        let _ = self.ram.borrow_mut().add_whiteout(parent_upper, name, now);
                    }
                    return Err(error);
                }
            }
        };
        let setup: Result<u32> = (|| {
            if opaque {
                self.ovl_upper_set_opaque(created, now)?;
            }
            self.overlay.borrow_mut().alloc_node(
                mount_id,
                parent,
                name,
                Some(created),
                None,
                true,
                opaque,
            )
        })();
        match setup {
            Ok(ovl_ino) => Ok(ovl_ino),
            Err(error) => {
                if ext2::contains(parent_upper) {
                    if let Ok(mut disk) = self.ext2_media() {
                        let _ =
                            self.ext2_mount
                                .borrow_mut()
                                .rmdir(&mut disk, parent_upper, name, 0);
                        let _ = self
                            .ext2_mount
                            .borrow_mut()
                            .reclaim_inode(&mut disk, created, 0);
                    }
                    if had_wh {
                        let _ = self.ovl_upper_add_whiteout(parent_upper, name, now);
                    }
                } else {
                    let mut ram = self.ram.borrow_mut();
                    let _ = ram.detach(ram::Entry::node(created));
                    let _ = ram.collect(created);
                    if had_wh {
                        let _ = ram.add_whiteout(parent_upper, name, now);
                    }
                }
                Err(error)
            }
        }
    }

    pub(super) fn overlay_symlink<R: ReadAt>(
        &mut self,
        fs: &mut Ext4<'_, R>,
        parent: u32,
        name: &[u8],
        target: &str,
        now: Option<(i64, u32)>,
    ) -> Result<u32> {
        self.overlay_check_writable(parent)?;
        let mount_id = self.overlay.borrow().node(parent)?.mount_id;
        let parent_upper = self.overlay_ensure_upper_dir(fs, parent, now)?;
        let had_wh = self.overlay_clear_whiteout(parent_upper, name)?;
        if ext2::contains(parent_upper) {
            let sym_res = self.ext2_mount.borrow_mut().symlink(
                &mut self.ext2_media()?,
                parent_upper,
                name,
                target.as_bytes(),
                self.credentials.uid.fs,
                self.credentials.gid.fs,
                now.map_or(0, |t| t.0),
            );
            let created = match sym_res {
                Ok(ino) => ino,
                Err(error) => {
                    if had_wh {
                        let _ = self.ovl_upper_add_whiteout(parent_upper, name, now);
                    }
                    return Err(error);
                }
            };
            let alloc_res = self.overlay.borrow_mut().alloc_node(
                mount_id,
                parent,
                name,
                Some(created),
                None,
                false,
                false,
            );
            return match alloc_res {
                Ok(ovl_ino) => Ok(ovl_ino),
                Err(error) => {
                    if let Ok(mut disk) = self.ext2_media() {
                        let _ =
                            self.ext2_mount
                                .borrow_mut()
                                .unlink(&mut disk, parent_upper, name, 0);
                        let _ = self
                            .ext2_mount
                            .borrow_mut()
                            .reclaim_inode(&mut disk, created, 0);
                    }
                    if had_wh {
                        let _ = self.ovl_upper_add_whiteout(parent_upper, name, now);
                    }
                    Err(error)
                }
            };
        }
        let created = match self.ram.borrow_mut().add(parent_upper, name, 0o120777, now) {
            Ok(ino) => ino,
            Err(error) => {
                if had_wh {
                    let _ = self.ram.borrow_mut().add_whiteout(parent_upper, name, now);
                }
                return Err(error);
            }
        };
        let setup: Result<u32> = (|| {
            self.ram.borrow_mut().write(created, 0, target.as_bytes())?;
            self.overlay.borrow_mut().alloc_node(
                mount_id,
                parent,
                name,
                Some(created),
                None,
                false,
                false,
            )
        })();
        match setup {
            Ok(ovl_ino) => Ok(ovl_ino),
            Err(error) => {
                let mut ram = self.ram.borrow_mut();
                let _ = ram.detach(ram::Entry::node(created));
                let _ = ram.collect(created);
                if had_wh {
                    let _ = ram.add_whiteout(parent_upper, name, now);
                }
                Err(error)
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn overlay_mknod<R: ReadAt>(
        &mut self,
        fs: &mut Ext4<'_, R>,
        parent: u32,
        name: &[u8],
        mode: u16,
        rdev: u32,
        now: Option<(i64, u32)>,
    ) -> Result<u32> {
        self.overlay_check_writable(parent)?;
        // Never allow userspace mknod to forge an OverlayFS whiteout (char 0:0) directly.
        if mode & 0o170000 == 0o020000 && rdev == 0 {
            return Err(super::EINVAL);
        }
        let mount_id = self.overlay.borrow().node(parent)?.mount_id;
        let parent_upper = self.overlay_ensure_upper_dir(fs, parent, now)?;
        let had_wh = self.overlay_clear_whiteout(parent_upper, name)?;
        let created = if ext2::contains(parent_upper) {
            let mknod_res = self.ext2_mount.borrow_mut().mknod(
                &mut self.ext2_media()?,
                parent_upper,
                name,
                mode,
                rdev,
                self.credentials.uid.fs,
                self.credentials.gid.fs,
                now.map_or(0, |t| t.0),
            );
            match mknod_res {
                Ok(ino) => ino,
                Err(error) => {
                    if had_wh {
                        let _ = self.ovl_upper_add_whiteout(parent_upper, name, now);
                    }
                    return Err(error);
                }
            }
        } else {
            let mknod_res = self
                .ram
                .borrow_mut()
                .add_device(parent_upper, name, mode, rdev, now);
            match mknod_res {
                Ok(ino) => ino,
                Err(error) => {
                    if had_wh {
                        let _ = self.ram.borrow_mut().add_whiteout(parent_upper, name, now);
                    }
                    return Err(error);
                }
            }
        };
        let alloc_res = self.overlay.borrow_mut().alloc_node(
            mount_id,
            parent,
            name,
            Some(created),
            None,
            false,
            false,
        );
        match alloc_res {
            Ok(ovl_ino) => Ok(ovl_ino),
            Err(error) => {
                if ext2::contains(parent_upper) {
                    if let Ok(mut disk) = self.ext2_media() {
                        let _ =
                            self.ext2_mount
                                .borrow_mut()
                                .unlink(&mut disk, parent_upper, name, 0);
                        let _ = self
                            .ext2_mount
                            .borrow_mut()
                            .reclaim_inode(&mut disk, created, 0);
                    }
                    if had_wh {
                        let _ = self.ovl_upper_add_whiteout(parent_upper, name, now);
                    }
                } else {
                    let mut ram = self.ram.borrow_mut();
                    let _ = ram.detach(ram::Entry::node(created));
                    let _ = ram.collect(created);
                    if had_wh {
                        let _ = ram.add_whiteout(parent_upper, name, now);
                    }
                }
                Err(error)
            }
        }
    }

    pub(super) fn overlay_read<R: ReadAt>(
        &self,
        fs: &mut Ext4<'_, R>,
        inode: u32,
        offset: u64,
        output: &mut [u8],
    ) -> Result<usize> {
        let real = self.overlay_real_inode(inode)?;
        self.read_node(fs, real, offset, output)
    }

    pub(super) fn overlay_link_target<R: ReadAt>(
        &self,
        fs: &mut Ext4<'_, R>,
        inode: u32,
        output: &mut [u8],
    ) -> Result<usize> {
        let real = self.overlay_real_inode(inode)?;
        if real >= RAM_FIRST_INODE {
            self.ram.borrow().read(real, 0, output)
        } else if ext2::contains(real) {
            self.ext2_mount
                .borrow()
                .read_link(&mut self.ext2_media()?, real, output)
        } else {
            fs.read_link(real, output).map_err(errno)
        }
    }

    pub(super) fn overlay_lookup_lower<R: ReadAt>(
        &self,
        fs: &mut Ext4<'_, R>,
        lower_dir: u32,
        name: &[u8],
    ) -> Result<Metadata> {
        if lower_dir >= RAM_FIRST_INODE {
            let child = self.ram.borrow().child(lower_dir, name).ok_or(ENOENT)?;
            self.ram.borrow().metadata(child)
        } else if fat::contains(lower_dir) {
            self.mount
                .borrow_mut()
                .lookup(&mut self.fat_media()?, lower_dir, name)
        } else if ext2::contains(lower_dir) {
            self.ext2_mount
                .borrow()
                .lookup(&mut self.ext2_media()?, lower_dir, name)
        } else {
            self.directory_index.borrow_mut().child(fs, lower_dir, name)
        }
    }

    // 先判断父目录是否允许合并下层，再区分上层真实对象、白化项与缺项。
    // 上层目录可与下层目录共同贡献子项，普通文件则只选择一个数据来源。
    pub(super) fn overlay_lookup<R: ReadAt>(
        &self,
        fs: &mut Ext4<'_, R>,
        parent: u32,
        name: &[u8],
    ) -> Result<Metadata> {
        let (mount_id, parent_upper, parent_lower, parent_is_dir, parent_opaque) = {
            let overlay = self.overlay.borrow();
            let node = overlay.node(parent)?;
            (
                node.mount_id,
                node.upper,
                node.lower,
                node.is_dir,
                node.opaque,
            )
        };
        if !parent_is_dir {
            return Err(ENOTDIR);
        }
        if name == b"." {
            return self.overlay_metadata(fs, parent);
        }
        if name == b".." {
            let up = self.overlay_parent_inode(fs, parent)?;
            return self.metadata(fs, up);
        }
        if let Some(u_dir) = parent_upper
            && let Some(u_child) = self.ovl_upper_child(u_dir, name)
        {
            if self.ovl_upper_is_whiteout(u_child) {
                return Err(ENOENT);
            }
            let u_meta = self.metadata(fs, u_child)?;
            if u_meta.is_directory() {
                let explicit_opaque = self.ovl_upper_is_opaque(u_child);
                let mut opaque = explicit_opaque || parent_opaque;
                let mut lower_child = None;
                if !opaque
                    && let Some(l_dir) = parent_lower
                    && let Ok(l_meta) = self.overlay_lookup_lower(fs, l_dir, name)
                {
                    if l_meta.is_directory() {
                        lower_child = Some(l_meta.inode);
                    } else {
                        opaque = true;
                    }
                }
                let ovl_ino = self.overlay.borrow_mut().iget_or_create(
                    mount_id,
                    parent,
                    name,
                    Some(u_child),
                    lower_child,
                    true,
                    opaque,
                )?;
                return self.overlay_metadata(fs, ovl_ino);
            }
            let ovl_ino = self.overlay.borrow_mut().iget_or_create(
                mount_id,
                parent,
                name,
                Some(u_child),
                None,
                false,
                false,
            )?;
            return self.overlay_metadata(fs, ovl_ino);
        }
        if parent_opaque {
            return Err(ENOENT);
        }
        if let Some(l_dir) = parent_lower
            && let Ok(l_meta) = self.overlay_lookup_lower(fs, l_dir, name)
        {
            let ovl_ino = self.overlay.borrow_mut().iget_or_create(
                mount_id,
                parent,
                name,
                None,
                Some(l_meta.inode),
                l_meta.is_directory(),
                false,
            )?;
            return self.overlay_metadata(fs, ovl_ino);
        }
        Err(ENOENT)
    }

    pub(super) fn overlay_getdents<R: ReadAt>(
        &self,
        fs: &mut Ext4<'_, R>,
        dir: u32,
        mut next: u64,
        mut emit: impl FnMut(u32, u8, &[u8], u64) -> bool,
    ) -> Result<u64> {
        let (upper, lower, is_dir, opaque, unlinked) = {
            let overlay = self.overlay.borrow();
            let node = overlay.node(dir)?;
            (
                node.upper,
                node.lower,
                node.is_dir,
                node.opaque,
                node.unlinked,
            )
        };
        if !is_dir {
            return Err(ENOTDIR);
        }
        if unlinked {
            return Err(ENOENT);
        }
        let parent_ino = self.overlay_parent_inode(fs, dir)?;
        let mut entries: Vec<(u32, u8, Vec<u8>)> = Vec::new();
        entries.try_reserve(2).map_err(|_| ENOMEM)?;
        entries.push((dir, 4, copy_bytes(b".")?));
        entries.push((parent_ino, 4, copy_bytes(b"..")?));

        let mut upper_names: Vec<Vec<u8>> = Vec::new();
        if let Some(u_dir) = upper {
            let raw_upper = self.ovl_upper_list(u_dir)?;
            for (_, kind, name, wh) in raw_upper {
                upper_names.try_reserve(1).map_err(|_| ENOMEM)?;
                upper_names.push(copy_bytes(&name)?);
                if wh {
                    continue;
                }
                if let Ok(meta) = self.overlay_lookup(fs, dir, &name) {
                    entries.try_reserve(1).map_err(|_| ENOMEM)?;
                    entries.push((meta.inode, kind, name));
                }
            }
        }

        if !opaque && let Some(l_dir) = lower {
            let mut raw_lower: Vec<(u8, Vec<u8>)> = Vec::new();
            if l_dir >= RAM_FIRST_INODE {
                let ram = self.ram.borrow();
                for (_, _, kind, name) in ram.children(l_dir, 0) {
                    if matches!(name, b"." | b"..") {
                        continue;
                    }
                    raw_lower.try_reserve(1).map_err(|_| ENOMEM)?;
                    raw_lower.push((kind, copy_bytes(name)?));
                }
            } else if fat::contains(l_dir) {
                let fat_parent = self.mounted_parent(fs, l_dir)?;
                let mut oom = false;
                self.mount.borrow_mut().directory(
                    &mut self.fat_media()?,
                    l_dir,
                    0,
                    fat_parent,
                    |_, kind, name, _| {
                        if matches!(name, b"." | b"..") {
                            return true;
                        }
                        if raw_lower.try_reserve(1).is_err() {
                            oom = true;
                            return false;
                        }
                        match copy_bytes(name) {
                            Ok(copied) => {
                                raw_lower.push((kind, copied));
                                true
                            }
                            Err(_) => {
                                oom = true;
                                false
                            }
                        }
                    },
                )?;
                if oom {
                    return Err(ENOMEM);
                }
            } else if ext2::contains(l_dir) {
                let ext2_parent = self.mounted_parent(fs, l_dir)?;
                let mut oom = false;
                self.ext2_mount.borrow().directory(
                    &mut self.ext2_media()?,
                    l_dir,
                    0,
                    ext2_parent,
                    |_, kind, name, _| {
                        if matches!(name, b"." | b"..") {
                            return true;
                        }
                        if raw_lower.try_reserve(1).is_err() {
                            oom = true;
                            return false;
                        }
                        match copy_bytes(name) {
                            Ok(copied) => {
                                raw_lower.push((kind, copied));
                                true
                            }
                            Err(_) => {
                                oom = true;
                                false
                            }
                        }
                    },
                )?;
                if oom {
                    return Err(ENOMEM);
                }
            } else {
                let mut oom = false;
                fs.read_directory(l_dir, 0, |entry| {
                    if matches!(entry.name, b"." | b"..") {
                        return true;
                    }
                    if raw_lower.try_reserve(1).is_err() {
                        oom = true;
                        return false;
                    }
                    match copy_bytes(entry.name) {
                        Ok(copied) => {
                            raw_lower.push((entry.kind, copied));
                            true
                        }
                        Err(_) => {
                            oom = true;
                            false
                        }
                    }
                })
                .map_err(errno)?;
                if oom {
                    return Err(ENOMEM);
                }
            }
            for (kind, name) in raw_lower {
                if upper_names.iter().any(|seen| seen == &name) {
                    continue;
                }
                if let Ok(meta) = self.overlay_lookup(fs, dir, &name) {
                    entries.try_reserve(1).map_err(|_| ENOMEM)?;
                    entries.push((meta.inode, kind, name));
                }
            }
        }

        let start = next as usize;
        for (idx, (child_ino, kind, name)) in entries.iter().enumerate().skip(start) {
            let cookie = (idx + 1) as u64;
            if !emit(*child_ino, *kind, name, cookie) {
                return Ok(next);
            }
            next = cookie;
        }
        Ok(next)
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
        let cwd = self.paths[self.fs_index].cwd;
        let lower_meta = self.resolve(fs, cwd, parsed.lower, true)?;
        let upper_meta = self.resolve(fs, cwd, parsed.upper, true)?;
        let work_meta = self.resolve(fs, cwd, parsed.work, true)?;
        if !lower_meta.is_directory() || !upper_meta.is_directory() || !work_meta.is_directory() {
            return Err(ENOTDIR);
        }
        // Reject synthetic/unsupported lowerdir and non-RAM/read-only upperdir/workdir.
        if self.is_cgroup(lower_meta.inode)
            || self.is_cgroup(upper_meta.inode)
            || self.is_cgroup(work_meta.inode)
            || procfs::is_proc(lower_meta.inode)
            || lower_meta.inode == rtc::DEV
            || contains(lower_meta.inode)
        {
            return Err(EINVAL);
        }
        let upper_supported =
            upper_meta.inode >= RAM_FIRST_INODE || ext2::contains(upper_meta.inode);
        let work_supported = work_meta.inode >= RAM_FIRST_INODE || ext2::contains(work_meta.inode);
        if !upper_supported || !work_supported {
            return Err(EROFS);
        }
        self.check_mount_write(upper_meta.mount)?;
        self.check_mount_write(work_meta.mount)?;
        if ext2::contains(upper_meta.inode) && !self.ext2_mount.borrow().writable() {
            return Err(EROFS);
        }
        if ext2::contains(work_meta.inode) && !self.ext2_mount.borrow().writable() {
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
        let (work_sub, created_work_sub) = if ext2::contains(work_meta.inode) {
            let sec = now.map_or(0, |t| t.0);
            if let Some(existing) = self.ovl_upper_child(work_meta.inode, b"work") {
                if !self.metadata(fs, existing)?.is_directory() {
                    return Err(EINVAL);
                }
                (existing, false)
            } else {
                let sub = self.ext2_mount.borrow_mut().mkdir(
                    &mut self.ext2_media()?,
                    work_meta.inode,
                    b"work",
                    0o0000,
                    0,
                    0,
                    sec,
                )?;
                (sub, true)
            }
        } else {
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

        let root_res = self.overlay.borrow_mut().alloc_node(
            mount_id,
            0,
            b"",
            Some(upper_meta.inode),
            Some(lower_meta.inode),
            true,
            false,
        );
        let root = match root_res {
            Ok(root) => root,
            Err(error) => {
                if created_work_sub {
                    self.ovl_upper_cleanup_work_dir(work_meta.inode, work_sub);
                }
                return Err(error);
            }
        };

        self.overlay.borrow_mut().mounts.push(OverlayMount {
            backing_mounts: [lower_meta.mount, upper_meta.mount, work_meta.mount],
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
        let (slot, mount_id, work_root, work_sub, backing_mounts) = {
            let overlay = self.overlay.borrow();
            let Some(slot) = overlay.mounts.iter().position(|mount| mount.root == root) else {
                return Err(EINVAL);
            };
            let mount = &overlay.mounts[slot];
            (
                slot,
                mount.id,
                mount.work_root,
                mount.work_sub,
                mount.backing_mounts,
            )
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
            || inside(self.ext2_mount.borrow().covered)
            || nested_overlay
        {
            return Err(EBUSY);
        }
        self.notify_unmount_fs(root);
        let unlinked_uppers = {
            let mut overlay = self.overlay.borrow_mut();
            let uppers = overlay.remove_mount_nodes(mount_id);
            overlay.mounts.remove(slot);
            uppers
        };
        for u_ino in unlinked_uppers {
            self.collect(u_ino);
        }
        // Clean up the internal work/ staging directory if it is empty and still present.
        self.ovl_upper_cleanup_work_dir(work_root, work_sub);
        for id in backing_mounts {
            self.release_detached(id);
        }
        Ok(0)
    }

    pub(super) fn remount_overlay(&mut self, root: u32, read_only: bool) -> Result<usize> {
        let (mount_id, current_ro, upper_root) = {
            let overlay = self.overlay.borrow();
            let mount = overlay.mount_by_root(root).ok_or(EINVAL)?;
            (mount.id, mount.read_only, mount.upper_root)
        };
        if read_only && !current_ro {
            let overlay = self.overlay.borrow();
            let busy_write = self.files.iter().flatten().any(|file| {
                file.flags & 3 != 0
                    && file.object.inode().is_some_and(|ino| {
                        contains(ino)
                            && overlay
                                .node(ino)
                                .is_ok_and(|node| node.mount_id == mount_id)
                    })
            });
            if busy_write
                || self.mapping_refs.iter().any(|r| {
                    r.writable
                        && overlay
                            .node(r.path.inode)
                            .is_ok_and(|n| n.mount_id == mount_id)
                })
            {
                return Err(EBUSY);
            }
        } else if !read_only {
            if ext2::contains(upper_root) {
                if !self.ext2_mount.borrow().writable() {
                    return Err(EROFS);
                }
            } else {
                self.check_tmpfs_writable(upper_root)?;
            }
        }
        let mut overlay = self.overlay.borrow_mut();
        let mount = overlay
            .mounts
            .iter_mut()
            .find(|mount| mount.id == mount_id)
            .ok_or(EINVAL)?;
        mount.read_only = read_only;
        Ok(0)
    }

    pub(super) fn overlay_cleanup_work_dirs(&mut self) {
        let work_dirs: Vec<(u32, u32)> = self
            .overlay
            .borrow()
            .mounts
            .iter()
            .map(|mount| (mount.work_root, mount.work_sub))
            .collect();
        for (work_root, work_sub) in work_dirs {
            self.ovl_upper_cleanup_work_dir(work_root, work_sub);
        }
    }

    // 删除名字不等于立即释放视图节点。回收时仍需核对打开引用以及上下层
    // 对象的使用情况，保留已经打开的文件所需的身份。
    pub(super) fn collect_overlay(&mut self, inode: u32) {
        if !contains(inode) {
            return;
        }
        let (unlinked, upper, lower) = {
            let overlay = self.overlay.borrow();
            let Ok(node) = overlay.node(inode) else {
                return;
            };
            (node.unlinked, node.upper, node.lower)
        };
        if !unlinked {
            return;
        }
        let still_held = self
            .mapping_refs
            .iter()
            .any(|r| r.path.inode == inode || r.name.parent == inode)
            || self.proc.keeps_image(|image| image == inode)
            || self.inotifies.watches_inode(inode)
            || self
                .paths
                .iter()
                .any(|p| p.users != 0 && (p.cwd.inode == inode || p.root.inode == inode))
            || self
                .files
                .iter()
                .flatten()
                .any(|file| file.object.inode() == Some(inode))
            || self.pipes.has_fifo(|owner| owner == inode);
        if still_held {
            return;
        }
        self.overlay.borrow_mut().free_node(inode);
        if let Some(real) = upper.or(lower)
            && (real >= RAM_FIRST_INODE || ext2::contains(real))
        {
            self.collect(real);
        }
    }

    /// Reclaim unreferenced OverlayFS dentry/inode cache entries on
    /// `/proc/sys/vm/drop_caches` command 2 while preserving active references
    /// and inotify-watched logical inodes so subsequent lookups re-associate.
    pub(super) fn overlay_drop_caches(&mut self) {
        let count = self.overlay.borrow().nodes.len();
        if count == 0 {
            return;
        }
        let mut hard_pinned = alloc::vec![false; count];
        let mut watch_pinned = alloc::vec![false; count];
        {
            let overlay = self.overlay.borrow();
            for (idx, node) in overlay.nodes.iter().enumerate() {
                if !node.live {
                    continue;
                }
                let ino = FIRST_INODE + idx as u32;
                let is_mount_root = overlay.mount_by_root(ino).is_some();
                let is_hard = is_mount_root
                    || self
                        .mapping_refs
                        .iter()
                        .any(|r| r.path.inode == ino || r.name.parent == ino)
                    || self
                        .instances
                        .iter()
                        .any(|m| m.root == ino || m.covered.inode == ino)
                    || self.proc.keeps_image(|image| image == ino)
                    || self
                        .paths
                        .iter()
                        .any(|p| p.users != 0 && (p.cwd.inode == ino || p.root.inode == ino))
                    || self
                        .files
                        .iter()
                        .flatten()
                        .any(|file| file.object.inode() == Some(ino))
                    || self.pipes.has_fifo(|owner| owner == ino);
                if is_hard {
                    hard_pinned[idx] = true;
                }
                if self.inotifies.watches_inode(ino) {
                    watch_pinned[idx] = true;
                }
            }
            // Pin ancestor chains of hard-pinned nodes so open fds, cwd, and root
            // keep valid path resolution and copy-up parents.
            for idx in 0..count {
                if !hard_pinned[idx] {
                    continue;
                }
                let mut cur = overlay.nodes[idx].parent;
                for _ in 0..count {
                    let Some(p_idx) = cur.checked_sub(FIRST_INODE).map(|i| i as usize) else {
                        break;
                    };
                    if p_idx >= count || !overlay.nodes[p_idx].live || hard_pinned[p_idx] {
                        break;
                    }
                    hard_pinned[p_idx] = true;
                    cur = overlay.nodes[p_idx].parent;
                }
            }
        }

        let mut overlay = self.overlay.borrow_mut();
        for idx in 0..count {
            if !overlay.nodes[idx].live {
                continue;
            }
            if !hard_pinned[idx] && !watch_pinned[idx] {
                overlay.nodes[idx] = OverlayNode::EMPTY;
            }
        }
        // Detach parent pointers of watch-only nodes whose parent dentry was evicted;
        // the next path lookup will re-attach the live parent via iget_or_create.
        for idx in 0..count {
            if !overlay.nodes[idx].live {
                continue;
            }
            let parent = overlay.nodes[idx].parent;
            if let Some(p_idx) = parent.checked_sub(FIRST_INODE).map(|i| i as usize)
                && (p_idx >= count || !overlay.nodes[p_idx].live)
            {
                overlay.nodes[idx].parent = 0;
            }
        }
        while overlay.nodes.last().is_some_and(|node| !node.live) {
            overlay.nodes.pop();
        }
    }

    #[cfg(test)]
    pub(crate) fn overlay_cached_nodes(&self) -> usize {
        self.overlay
            .borrow()
            .nodes
            .iter()
            .filter(|node| node.live)
            .count()
    }

    #[cfg(test)]
    pub(crate) fn overlay_mount_count(&self) -> usize {
        self.overlay.borrow().mounts.len()
    }

    pub(super) fn overlay_dir_is_empty<R: ReadAt>(
        &self,
        fs: &mut Ext4<'_, R>,
        dir: u32,
    ) -> Result<bool> {
        let (upper, lower, is_dir, opaque) = {
            let overlay = self.overlay.borrow();
            let node = overlay.node(dir)?;
            (node.upper, node.lower, node.is_dir, node.opaque)
        };
        if !is_dir {
            return Err(ENOTDIR);
        }
        let mut whiteouts: Vec<Vec<u8>> = Vec::new();
        if let Some(u_dir) = upper {
            for (_, _, name, wh) in self.ovl_upper_list(u_dir)? {
                if !wh {
                    return Ok(false);
                }
                whiteouts.try_reserve(1).map_err(|_| ENOMEM)?;
                whiteouts.push(name);
            }
        }
        if opaque {
            return Ok(true);
        }
        let Some(l_dir) = lower else {
            return Ok(true);
        };
        if l_dir >= RAM_FIRST_INODE {
            let ram = self.ram.borrow();
            for (_, _, _, name) in ram.children(l_dir, 0) {
                if matches!(name, b"." | b"..") {
                    continue;
                }
                if !whiteouts.iter().any(|wh| wh.as_slice() == name) {
                    return Ok(false);
                }
            }
        } else if fat::contains(l_dir) {
            let fat_parent = self.mounted_parent(fs, l_dir)?;
            let mut non_empty = false;
            self.mount.borrow_mut().directory(
                &mut self.fat_media()?,
                l_dir,
                0,
                fat_parent,
                |_, _, name, _| {
                    if matches!(name, b"." | b"..") {
                        return true;
                    }
                    if !whiteouts.iter().any(|wh| wh.as_slice() == name) {
                        non_empty = true;
                        return false;
                    }
                    true
                },
            )?;
            if non_empty {
                return Ok(false);
            }
        } else if ext2::contains(l_dir) {
            let ext2_parent = self.mounted_parent(fs, l_dir)?;
            let mut non_empty = false;
            self.ext2_mount.borrow().directory(
                &mut self.ext2_media()?,
                l_dir,
                0,
                ext2_parent,
                |_, _, name, _| {
                    if matches!(name, b"." | b"..") {
                        return true;
                    }
                    if !whiteouts.iter().any(|wh| wh.as_slice() == name) {
                        non_empty = true;
                        return false;
                    }
                    true
                },
            )?;
            if non_empty {
                return Ok(false);
            }
        } else {
            let mut non_empty = false;
            fs.read_directory(l_dir, 0, |entry| {
                if matches!(entry.name, b"." | b"..") {
                    return true;
                }
                if !whiteouts.iter().any(|wh| wh.as_slice() == entry.name) {
                    non_empty = true;
                    return false;
                }
                true
            })
            .map_err(errno)?;
            if non_empty {
                return Ok(false);
            }
        }
        Ok(true)
    }

    pub(super) fn overlay_purge_upper_whiteouts(&mut self, u_dir: u32) -> Result<()> {
        let mut wh_list: Vec<(Vec<u8>, u32)> = Vec::new();
        for (child_ino, _, name, wh) in self.ovl_upper_list(u_dir)? {
            if !wh {
                return Err(super::ENOTEMPTY);
            }
            wh_list.try_reserve(1).map_err(|_| ENOMEM)?;
            wh_list.push((name, child_ino));
        }
        if ext2::contains(u_dir) {
            let mut disk = self.ext2_media()?;
            let mut ext2 = self.ext2_mount.borrow_mut();
            for (name, child_ino) in wh_list {
                if let Ok((_, true)) = ext2.unlink(&mut disk, u_dir, &name, 0) {
                    let _ = ext2.reclaim_inode(&mut disk, child_ino, 0);
                }
            }
            return Ok(());
        }
        let mut ram = self.ram.borrow_mut();
        for (name, child_ino) in wh_list {
            if let Some(entry) = ram.entry(u_dir, &name) {
                ram.detach(entry)?;
                let _ = ram.collect(child_ino);
            }
        }
        Ok(())
    }

    // 若旧名在下层仍存在，单独删除上层副本会让下层名字再次可见。
    // 因此要分别考虑是否删除上层实体，以及原位置是否需要白化项。
    pub(super) fn overlay_unlink<R: ReadAt>(
        &mut self,
        fs: &mut Ext4<'_, R>,
        parent: u32,
        name: &[u8],
        directory: bool,
        now: Option<(i64, u32)>,
    ) -> Result<()> {
        self.overlay_check_writable(parent)?;
        let meta = self.overlay_lookup(fs, parent, name)?;
        if meta.is_directory() != directory {
            return Err(if directory { ENOTDIR } else { super::EISDIR });
        }
        self.check_unmounted(meta.inode)?;
        if directory && !self.overlay_dir_is_empty(fs, meta.inode)? {
            return Err(super::ENOTEMPTY);
        }
        let (parent_lower, parent_opaque, work_sub) = {
            let overlay = self.overlay.borrow();
            let pnode = overlay.node(parent)?;
            let mount = overlay.mount_by_id(pnode.mount_id).ok_or(ENOENT)?;
            (pnode.lower, pnode.opaque, mount.work_sub)
        };
        let target_upper = self.overlay.borrow().node(meta.inode)?.upper;
        let lower_exists = !parent_opaque
            && parent_lower.is_some_and(|l_dir| self.overlay_lookup_lower(fs, l_dir, name).is_ok());

        let parent_upper = self.overlay_ensure_upper_dir(fs, parent, now)?;
        let mut wh_name = alloc::string::String::new();
        let staged_wh = if lower_exists {
            let seq = {
                let mut overlay = self.overlay.borrow_mut();
                let seq = overlay.next_work_seq;
                overlay.next_work_seq = seq.wrapping_add(1).max(1);
                seq
            };
            let _ = write!(wh_name, "#wh{seq}");
            Some(self.ovl_upper_add_whiteout(work_sub, wh_name.as_bytes(), now)?)
        } else {
            None
        };

        let apply: Result<()> = if ext2::contains(parent_upper) {
            let sec = now.map_or(0, |t| t.0);
            (|| {
                if let Some(u_ino) = target_upper {
                    if directory {
                        self.overlay_purge_upper_whiteouts(u_ino)?;
                    }
                    if staged_wh.is_some() {
                        if directory {
                            self.ext2_mount.borrow_mut().rmdir(
                                &mut self.ext2_media()?,
                                parent_upper,
                                name,
                                sec,
                            )?;
                            self.ext2_mount.borrow_mut().rename(
                                &mut self.ext2_media()?,
                                work_sub,
                                wh_name.as_bytes(),
                                parent_upper,
                                name,
                                false,
                                sec,
                            )?;
                        } else {
                            self.ext2_mount.borrow_mut().rename(
                                &mut self.ext2_media()?,
                                work_sub,
                                wh_name.as_bytes(),
                                parent_upper,
                                name,
                                false,
                                sec,
                            )?;
                        }
                    } else if directory {
                        self.ext2_mount.borrow_mut().rmdir(
                            &mut self.ext2_media()?,
                            parent_upper,
                            name,
                            sec,
                        )?;
                    } else {
                        self.ext2_mount.borrow_mut().unlink(
                            &mut self.ext2_media()?,
                            parent_upper,
                            name,
                            sec,
                        )?;
                    }
                } else if staged_wh.is_some() {
                    self.ext2_mount.borrow_mut().rename(
                        &mut self.ext2_media()?,
                        work_sub,
                        wh_name.as_bytes(),
                        parent_upper,
                        name,
                        false,
                        sec,
                    )?;
                }
                Ok(())
            })()
        } else {
            (|| {
                if let Some(u_ino) = target_upper {
                    if directory {
                        self.overlay_purge_upper_whiteouts(u_ino)?;
                    }
                    let mut ram = self.ram.borrow_mut();
                    let entry = ram.entry(parent_upper, name).ok_or(ENOENT)?;
                    if let Some(wh) = staged_wh {
                        ram.rename(ram::Entry::node(wh), parent_upper, name, Some(entry))?;
                    } else {
                        ram.detach(entry)?;
                    }
                    if !self.proc.keeps_dentry(entry) {
                        ram.collect_alias(entry);
                    }
                    ram.touch_times(u_ino, false, true, now);
                    ram.touch_times(parent_upper, true, true, now);
                } else if let Some(wh) = staged_wh {
                    let mut ram = self.ram.borrow_mut();
                    ram.rename(ram::Entry::node(wh), parent_upper, name, None)?;
                    ram.touch_times(parent_upper, true, true, now);
                }
                Ok(())
            })()
        };

        if let Err(error) = apply {
            if let Some(wh) = staged_wh {
                if ext2::contains(parent_upper) {
                    if let Ok(mut disk) = self.ext2_media() {
                        let _ = self.ext2_mount.borrow_mut().unlink(
                            &mut disk,
                            work_sub,
                            wh_name.as_bytes(),
                            0,
                        );
                        let _ = self.ext2_mount.borrow_mut().reclaim_inode(&mut disk, wh, 0);
                    }
                } else {
                    let mut ram = self.ram.borrow_mut();
                    let _ = ram.detach(ram::Entry::node(wh));
                    let _ = ram.collect(wh);
                }
            }
            return Err(error);
        }

        let removed = super::OpenName::from_parts(parent, name);
        for r in &mut self.mapping_refs {
            if r.path.inode == meta.inode && r.name == removed {
                r.deleted = true;
            }
        }
        let last = target_upper.is_none_or(|u| self.ovl_upper_is_unlinked(u));
        if last {
            self.overlay.get_mut().node_mut(meta.inode)?.unlinked = true;
        }
        self.notify_node_event(
            meta.inode,
            parent,
            Some(name),
            super::inotify::IN_DELETE,
            0,
            directory,
            false,
        );
        if !directory {
            self.notify_node_event(
                meta.inode,
                0,
                None,
                super::inotify::IN_ATTRIB,
                0,
                false,
                false,
            );
        }
        if last {
            self.notify_delete_self(meta.inode, directory);
            self.collect_overlay(meta.inode);
        }
        Ok(())
    }

    // 移动操作同时改变两个位置。源位置要继续遮住旧的下层项，目标位置要
    // 处理被替换的对象。源和目标各自是否存在下层副本不能混为一个条件。
    #[allow(clippy::too_many_arguments)]
    pub(super) fn overlay_rename<R: ReadAt>(
        &mut self,
        fs: &mut Ext4<'_, R>,
        old_parent: u32,
        old_name: &[u8],
        old_trailing_slash: bool,
        new_parent: u32,
        new_name: &[u8],
        new_trailing_slash: bool,
        flags: usize,
        now: Option<(i64, u32)>,
    ) -> Result<()> {
        const RENAME_NOREPLACE: usize = 1;
        const RENAME_EXCHANGE: usize = 2;
        if flags == RENAME_EXCHANGE {
            return Err(-95); // EOPNOTSUPP
        }
        if !matches!(flags, 0 | RENAME_NOREPLACE) {
            return Err(EINVAL);
        }
        if !contains(old_parent)
            || !contains(new_parent)
            || self.filesystem_id(old_parent) != self.filesystem_id(new_parent)
        {
            return Err(super::EXDEV);
        }
        self.overlay_check_writable(old_parent)?;
        self.overlay_check_writable(new_parent)?;

        let source = self.overlay_lookup(fs, old_parent, old_name)?;
        let directory = source.is_directory();
        if !directory && old_trailing_slash {
            return Err(ENOTDIR);
        }
        self.check_unmounted(source.inode)?;

        let (src_upper_opt, src_lower_opt, src_opaque, work_sub) = {
            let overlay = self.overlay.borrow();
            let node = overlay.node(source.inode)?;
            let mount = overlay.mount_by_id(node.mount_id).ok_or(ENOENT)?;
            (node.upper, node.lower, node.opaque, mount.work_sub)
        };
        let (old_parent_lower, old_parent_opaque) = {
            let overlay = self.overlay.borrow();
            let node = overlay.node(old_parent)?;
            (node.lower, node.opaque)
        };
        let old_has_lower = !old_parent_opaque
            && old_parent_lower
                .is_some_and(|l_dir| self.overlay_lookup_lower(fs, l_dir, old_name).is_ok());

        // Without redirect_dir, renaming a lower or merged directory is rejected with EXDEV.
        if directory && (src_lower_opt.is_some() || (!src_opaque && old_has_lower)) {
            return Err(super::EXDEV);
        }

        let target = match self.overlay_lookup(fs, new_parent, new_name) {
            Ok(meta) => Some(meta),
            Err(ENOENT) => None,
            Err(error) => return Err(error),
        };
        if let Some(target) = target {
            if flags == RENAME_NOREPLACE {
                return Err(super::EEXIST);
            }
            if !target.is_directory() && new_trailing_slash {
                return Err(ENOTDIR);
            }
            if target.inode == source.inode {
                return Ok(());
            }
            if target.is_directory() != directory {
                return Err(if directory { ENOTDIR } else { super::EISDIR });
            }
            self.check_unmounted(target.inode)?;
            if directory && !self.overlay_dir_is_empty(fs, target.inode)? {
                return Err(super::ENOTEMPTY);
            }
        } else if !directory && new_trailing_slash {
            return Err(ENOTDIR);
        }

        let (new_parent_lower, new_parent_opaque) = {
            let overlay = self.overlay.borrow();
            let node = overlay.node(new_parent)?;
            (node.lower, node.opaque)
        };
        let new_has_lower = !new_parent_opaque
            && new_parent_lower
                .is_some_and(|l_dir| self.overlay_lookup_lower(fs, l_dir, new_name).is_ok());

        // Ensure source is in upper (regular files copy-up; pure upper dirs are already in upper).
        let src_upper = if directory {
            src_upper_opt.ok_or(super::EXDEV)?
        } else {
            self.overlay_copy_up_file(fs, source.inode, false, now)?
        };
        let old_parent_upper = self.overlay_ensure_upper_dir(fs, old_parent, now)?;
        let new_parent_upper = self.overlay_ensure_upper_dir(fs, new_parent, now)?;

        if directory {
            if ext2::contains(old_parent_upper) {
                self.ext2_mount.borrow().check_rename_parent(
                    &mut self.ext2_media()?,
                    src_upper,
                    new_parent_upper,
                )?;
            } else {
                self.ram
                    .borrow()
                    .check_rename_parent(src_upper, new_parent_upper)?;
            }
        }

        let need_src_wh = old_has_lower && !(old_parent == new_parent && old_name == new_name);
        let new_name_owned = copy_bytes(new_name)?;
        let mut wh_name = alloc::string::String::new();
        let staged_wh = if need_src_wh {
            let seq = {
                let mut overlay = self.overlay.borrow_mut();
                let seq = overlay.next_work_seq;
                overlay.next_work_seq = seq.wrapping_add(1).max(1);
                seq
            };
            let _ = write!(wh_name, "#wh{seq}");
            Some(self.ovl_upper_add_whiteout(work_sub, wh_name.as_bytes(), now)?)
        } else {
            None
        };

        let target_upper = target.and_then(|t| self.overlay.borrow().node(t.inode).ok()?.upper);
        let mark_opaque = directory && new_has_lower && !src_opaque;

        let apply: Result<()> = if ext2::contains(old_parent_upper) {
            let sec = now.map_or(0, |t| t.0);
            (|| {
                if directory && let Some(t_upper) = target_upper {
                    self.overlay_purge_upper_whiteouts(t_upper)?;
                }
                if mark_opaque {
                    self.ovl_upper_set_opaque(src_upper, now)?;
                }
                if directory && target_upper.is_none() {
                    let _ = self.overlay_clear_whiteout(new_parent_upper, new_name)?;
                }
                let replaced = self.ext2_mount.borrow_mut().rename(
                    &mut self.ext2_media()?,
                    old_parent_upper,
                    old_name,
                    new_parent_upper,
                    new_name,
                    false,
                    sec,
                )?;
                if let Some((child, true)) = replaced
                    && target_upper != Some(child)
                {
                    let _ = self.ext2_mount.borrow_mut().reclaim_inode(
                        &mut self.ext2_media()?,
                        child,
                        sec,
                    );
                }
                if staged_wh.is_some() {
                    self.ext2_mount.borrow_mut().rename(
                        &mut self.ext2_media()?,
                        work_sub,
                        wh_name.as_bytes(),
                        old_parent_upper,
                        old_name,
                        false,
                        sec,
                    )?;
                }
                Ok(())
            })()
        } else {
            (|| {
                if directory && let Some(t_upper) = target_upper {
                    self.overlay_purge_upper_whiteouts(t_upper)?;
                }
                if mark_opaque {
                    self.ram.borrow_mut().set_raw_xattr(
                        src_upper,
                        b"trusted.overlay.opaque",
                        b"y",
                    )?;
                }
                let mut ram = self.ram.borrow_mut();
                let src_entry = ram.entry(old_parent_upper, old_name).ok_or(ENOENT)?;
                let existing_dst_entry = ram.entry(new_parent_upper, new_name);
                let existing_dst_child = ram.child(new_parent_upper, new_name);
                ram.rename(src_entry, new_parent_upper, new_name, existing_dst_entry)?;
                if let Some(entry) = existing_dst_entry
                    && !self.proc.keeps_dentry(entry)
                {
                    ram.collect_alias(entry);
                }
                if let Some(child) = existing_dst_child
                    && target_upper != Some(child)
                {
                    // Reclaim a replaced whiteout immediately.
                    let _ = ram.collect(child);
                }
                if let Some(wh) = staged_wh {
                    ram.rename(ram::Entry::node(wh), old_parent_upper, old_name, None)?;
                }
                ram.touch_times(src_upper, false, true, now);
                ram.touch_times(old_parent_upper, true, true, now);
                if new_parent_upper != old_parent_upper {
                    ram.touch_times(new_parent_upper, true, true, now);
                }
                Ok(())
            })()
        };

        if let Err(error) = apply {
            if let Some(wh) = staged_wh {
                if ext2::contains(old_parent_upper) {
                    if let Ok(mut disk) = self.ext2_media() {
                        let _ = self.ext2_mount.borrow_mut().unlink(
                            &mut disk,
                            work_sub,
                            wh_name.as_bytes(),
                            0,
                        );
                        let _ = self.ext2_mount.borrow_mut().reclaim_inode(&mut disk, wh, 0);
                    }
                } else {
                    let mut ram = self.ram.borrow_mut();
                    let _ = ram.detach(ram::Entry::node(wh));
                    let _ = ram.collect(wh);
                }
            }
            return Err(error);
        }

        let target_last = target_upper.is_none_or(|u| self.ovl_upper_is_unlinked(u));
        {
            let mut overlay = self.overlay.borrow_mut();
            if let Ok(node) = overlay.node_mut(source.inode) {
                node.parent = new_parent;
                node.name = new_name_owned;
                if mark_opaque {
                    node.opaque = true;
                    node.lower = None;
                }
            }
            if let Some(target) = target
                && let Ok(tnode) = overlay.node_mut(target.inode)
            {
                tnode.unlinked = target_last;
            }
        }

        let old_entry = super::OpenName::from_parts(old_parent, old_name);
        let new_entry = super::OpenName::from_parts(new_parent, new_name);
        for r in self.mapping_refs.iter_mut().filter(|r| !r.deleted) {
            if r.path.inode == source.inode && r.name == old_entry {
                r.name = new_entry;
            } else if target.is_some_and(|t| r.path.inode == t.inode) && r.name == new_entry {
                r.deleted = true;
            }
        }
        for (slot, file) in self.files.iter().enumerate() {
            if file.is_some_and(|f| f.object.inode() == Some(source.inode))
                && self.open_names[slot] == old_entry
            {
                self.open_names[slot] = super::OpenName::from_parts(new_parent, new_name);
            }
        }
        let cookie = self.inotifies.next_cookie();
        self.notify_node_event(
            source.inode,
            old_parent,
            Some(old_name),
            super::inotify::IN_MOVED_FROM,
            cookie,
            directory,
            false,
        );
        self.notify_node_event(
            source.inode,
            new_parent,
            Some(new_name),
            super::inotify::IN_MOVED_TO,
            cookie,
            directory,
            false,
        );
        self.notify_node_event(
            source.inode,
            0,
            None,
            super::inotify::IN_MOVE_SELF,
            0,
            directory,
            false,
        );
        self.dnotify_rename(old_parent, new_parent);
        if let Some(target) = target
            && target_last
        {
            self.notify_delete_self(target.inode, directory);
            self.collect_overlay(target.inode);
        }
        Ok(())
    }

    pub(super) fn overlay_uses_ram_mount(&self, ram_root: u32) -> bool {
        let ram = self.ram.borrow();
        self.overlay.borrow().mounts.iter().any(|mount| {
            (mount.upper_root >= RAM_FIRST_INODE && ram.mount_root(mount.upper_root) == ram_root)
                || (mount.work_root >= RAM_FIRST_INODE
                    && ram.mount_root(mount.work_root) == ram_root)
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

    pub(super) fn overlay_mount_views(&self) -> Vec<OverlayMountSummary> {
        self.overlay
            .borrow()
            .mounts
            .iter()
            .map(|mount| OverlayMountSummary {
                root: mount.root,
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
    pub(super) read_only: bool,
    pub(super) source: Vec<u8>,
    pub(super) lower_opt: Vec<u8>,
    pub(super) upper_opt: Vec<u8>,
    pub(super) work_opt: Vec<u8>,
}

const _: () = assert!(FIRST_INODE > 1 << 24);
const _: () = assert!(MAX_PATH >= 4096);
