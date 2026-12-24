// SPDX-License-Identifier: GPL-3.0-only
//! Stage 4C: Writable ext2 directory, link, symlink, rename, mknod, metadata,
//! and on-disk extended attribute (`i_file_acl`) operations.
use super::write::mode_to_ft;
use super::{
    EINVAL, EIO, ENOENT, ENOTDIR, FT_DIR, FT_SYMLINK, MAX_BLOCK_SIZE, Mount, ROOT_INO, ReadAt,
    Result, to_ext2_ino, to_vfs_inode,
};
use alloc::vec::Vec;

const EPERM: isize = -1;
const EEXIST: isize = -17;
const EISDIR: isize = -21;
const ENOSPC: isize = -28;
const ERANGE: isize = -34;
const ENOTEMPTY: isize = -39;
const ENODATA: isize = -61;
const EOPNOTSUPP: isize = -95;

const EXT2_INDEX_FL: u32 = 0x0000_1000;
const EXT2_IMMUTABLE_FL: u32 = 0x0000_0010;
const EXT2_APPEND_FL: u32 = 0x0000_0020;

const EXT2_XATTR_MAGIC: u32 = 0xea02_0000;
const EXT2_XATTR_INDEX_USER: u8 = 1;
const EXT2_XATTR_INDEX_TRUSTED: u8 = 4;
const EXT2_XATTR_INDEX_SECURITY: u8 = 6;

type XattrRecord = (u8, Vec<u8>, Vec<u8>);

fn split_xattr_prefix(name: &[u8]) -> Result<(u8, &[u8])> {
    if let Some(rest) = name.strip_prefix(b"user.") {
        Ok((EXT2_XATTR_INDEX_USER, rest))
    } else if let Some(rest) = name.strip_prefix(b"trusted.") {
        Ok((EXT2_XATTR_INDEX_TRUSTED, rest))
    } else if let Some(rest) = name.strip_prefix(b"security.") {
        Ok((EXT2_XATTR_INDEX_SECURITY, rest))
    } else {
        Err(EOPNOTSUPP)
    }
}

fn xattr_prefix_bytes(index: u8) -> Option<&'static [u8]> {
    match index {
        EXT2_XATTR_INDEX_USER => Some(b"user."),
        EXT2_XATTR_INDEX_TRUSTED => Some(b"trusted."),
        EXT2_XATTR_INDEX_SECURITY => Some(b"security."),
        _ => None,
    }
}

fn xattr_entry_hash(name: &[u8], value: &[u8]) -> u32 {
    let mut hash = 0u32;
    for &b in name {
        hash = (hash << 5) ^ (hash >> 27) ^ u32::from(b);
    }
    let words = value.len().div_ceil(4);
    for i in 0..words {
        let mut bytes = [0u8; 4];
        let start = i * 4;
        let end = (start + 4).min(value.len());
        bytes[..end - start].copy_from_slice(&value[start..end]);
        let word = u32::from_le_bytes(bytes);
        hash = (hash << 16) ^ (hash >> 16) ^ word;
    }
    hash
}

#[allow(dead_code)]
impl Mount {
    pub(super) fn remove_dir_entry(
        &mut self,
        disk: &mut impl ReadAt,
        dir_ino: u32,
        target_name: &[u8],
        now: i64,
    ) -> Result<u32> {
        self.require_writable(disk)?;
        let sb = self.sb.ok_or(EIO)?;
        let bsz = sb.block_size as usize;
        let mut dir = self.read_inode(disk, dir_ino)?;
        if dir.mode & 0o170000 != 0o040000 {
            return Err(ENOTDIR);
        }
        let blocks = dir.size.div_ceil(u64::from(sb.block_size)) as u32;
        let mut buf = [0u8; MAX_BLOCK_SIZE];
        for lbn in 0..blocks {
            let phys = self.map_block(disk, &dir, lbn)?;
            if phys == 0 {
                continue;
            }
            self.read_block(disk, phys, &mut buf)?;
            let mut pos = 0usize;
            let mut prev_pos: Option<usize> = None;
            while pos + 8 <= bsz {
                let entry_ino = u32::from_le_bytes(buf[pos..pos + 4].try_into().unwrap());
                let rec_len = usize::from(u16::from_le_bytes([buf[pos + 4], buf[pos + 5]]));
                let name_len = usize::from(buf[pos + 6]);
                if rec_len < 8 || rec_len % 4 != 0 || pos + rec_len > bsz {
                    return Err(EIO);
                }
                if entry_ino != 0
                    && 8 + name_len <= rec_len
                    && &buf[pos + 8..pos + 8 + name_len] == target_name
                {
                    if let Some(prev) = prev_pos {
                        let prev_len =
                            usize::from(u16::from_le_bytes([buf[prev + 4], buf[prev + 5]]));
                        let merged = (prev_len + rec_len) as u16;
                        buf[prev + 4..prev + 6].copy_from_slice(&merged.to_le_bytes());
                    } else {
                        buf[pos..pos + 4].fill(0);
                    }
                    self.write_block(disk, phys, &buf)?;
                    dir.flags &= !EXT2_INDEX_FL;
                    dir.mtime = now;
                    dir.ctime = now;
                    self.write_inode(disk, dir_ino, &dir, false)?;
                    return Ok(entry_ino);
                }
                prev_pos = Some(pos);
                pos += rec_len;
            }
        }
        Err(ENOENT)
    }

    fn update_dir_entry_ino(
        &mut self,
        disk: &mut impl ReadAt,
        dir_ino: u32,
        target_name: &[u8],
        new_ino: u32,
        new_ft: u8,
        now: i64,
    ) -> Result<()> {
        let sb = self.sb.ok_or(EIO)?;
        let bsz = sb.block_size as usize;
        let ft = if sb.has_filetype() { new_ft } else { 0 };
        let mut dir = self.read_inode(disk, dir_ino)?;
        let blocks = dir.size.div_ceil(u64::from(sb.block_size)) as u32;
        let mut buf = [0u8; MAX_BLOCK_SIZE];
        for lbn in 0..blocks {
            let phys = self.map_block(disk, &dir, lbn)?;
            if phys == 0 {
                continue;
            }
            self.read_block(disk, phys, &mut buf)?;
            let mut pos = 0usize;
            while pos + 8 <= bsz {
                let entry_ino = u32::from_le_bytes(buf[pos..pos + 4].try_into().unwrap());
                let rec_len = usize::from(u16::from_le_bytes([buf[pos + 4], buf[pos + 5]]));
                let name_len = usize::from(buf[pos + 6]);
                if rec_len < 8 || rec_len % 4 != 0 || pos + rec_len > bsz {
                    return Err(EIO);
                }
                if entry_ino != 0
                    && 8 + name_len <= rec_len
                    && &buf[pos + 8..pos + 8 + name_len] == target_name
                {
                    buf[pos..pos + 4].copy_from_slice(&new_ino.to_le_bytes());
                    buf[pos + 7] = ft;
                    self.write_block(disk, phys, &buf)?;
                    dir.mtime = now;
                    dir.ctime = now;
                    self.write_inode(disk, dir_ino, &dir, false)?;
                    return Ok(());
                }
                pos += rec_len;
            }
        }
        Err(ENOENT)
    }

    pub(super) fn is_dir_empty(&self, disk: &mut impl ReadAt, dir_ino: u32) -> Result<bool> {
        let sb = self.sb.ok_or(EIO)?;
        let bsz = sb.block_size as usize;
        let dir = self.read_inode(disk, dir_ino)?;
        if dir.mode & 0o170000 != 0o040000 {
            return Err(ENOTDIR);
        }
        let blocks = dir.size.div_ceil(u64::from(sb.block_size)) as u32;
        let mut buf = [0u8; MAX_BLOCK_SIZE];
        for lbn in 0..blocks {
            let phys = self.map_block(disk, &dir, lbn)?;
            if phys == 0 {
                continue;
            }
            self.read_block(disk, phys, &mut buf)?;
            let mut pos = 0usize;
            while pos + 8 <= bsz {
                let entry_ino = u32::from_le_bytes(buf[pos..pos + 4].try_into().unwrap());
                let rec_len = usize::from(u16::from_le_bytes([buf[pos + 4], buf[pos + 5]]));
                let name_len = usize::from(buf[pos + 6]);
                if rec_len < 8 || rec_len % 4 != 0 || pos + rec_len > bsz {
                    return Err(EIO);
                }
                if entry_ino != 0 && 8 + name_len <= rec_len {
                    let name = &buf[pos + 8..pos + 8 + name_len];
                    if name != b"." && name != b".." {
                        return Ok(false);
                    }
                }
                pos += rec_len;
            }
        }
        Ok(true)
    }

    fn is_ancestor(
        &self,
        disk: &mut impl ReadAt,
        ancestor_ino: u32,
        mut cur_ino: u32,
    ) -> Result<bool> {
        for _ in 0..256 {
            if cur_ino == ancestor_ino {
                return Ok(true);
            }
            if cur_ino == ROOT_INO {
                return Ok(false);
            }
            let parent_meta = self.lookup(disk, to_vfs_inode(cur_ino)?, b"..")?;
            let next_ino = to_ext2_ino(parent_meta.inode)?;
            if next_ino == cur_ino {
                return Ok(false);
            }
            cur_ino = next_ino;
        }
        Ok(false)
    }

    pub(in super::super) fn check_rename_parent(
        &self,
        disk: &mut impl ReadAt,
        src_vfs: u32,
        new_parent_vfs: u32,
    ) -> Result<()> {
        let src_ino = to_ext2_ino(src_vfs)?;
        let new_parent_ino = to_ext2_ino(new_parent_vfs)?;
        if self.is_ancestor(disk, src_ino, new_parent_ino)? {
            return Err(EINVAL);
        }
        Ok(())
    }

    // 创建目录要同时建立父目录中的名字和新目录自己的层次关系。
    // 检查重复名时先使用父目录的 VFS 标识，进行盘面写入时再换算 ext2 编号。
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn mkdir(
        &mut self,
        disk: &mut impl ReadAt,
        parent_vfs: u32,
        name: &[u8],
        mode: u16,
        uid: u32,
        gid: u32,
        now: i64,
    ) -> Result<u32> {
        self.require_writable(disk)?;
        if self.lookup(disk, parent_vfs, name).is_ok() {
            return Err(EEXIST);
        }
        let sb = self.sb.ok_or(EIO)?;
        let bsz = sb.block_size as usize;
        let parent_ino = to_ext2_ino(parent_vfs)?;
        let mut parent = self.read_inode(disk, parent_ino)?;
        if parent.mode & 0o170000 != 0o040000 {
            return Err(ENOTDIR);
        }
        if parent.links_count >= 32000 {
            return Err(-31); // EMLINK
        }
        let group = self.inode_group(parent_ino)?;
        let dir_mode = 0o040000 | (mode & 0o7777);
        let child_ino = self.alloc_inode(disk, group, true, dir_mode, uid, gid, 0, now)?;
        let mut child = self.read_inode(disk, child_ino)?;
        let blk = match self.ensure_block(disk, &mut child, group, 0) {
            Ok(b) => b,
            Err(e) => {
                let _ = self.free_inode(disk, child_ino, now);
                return Err(e);
            }
        };
        let ft = if sb.has_filetype() { FT_DIR } else { 0 };
        let mut buf = [0u8; MAX_BLOCK_SIZE];
        // "." entry (12 bytes)
        buf[0..4].copy_from_slice(&child_ino.to_le_bytes());
        buf[4..6].copy_from_slice(&12u16.to_le_bytes());
        buf[6] = 1;
        buf[7] = ft;
        buf[8] = b'.';
        // ".." entry (rest of block)
        let rem = (bsz - 12) as u16;
        buf[12..16].copy_from_slice(&parent_ino.to_le_bytes());
        buf[16..18].copy_from_slice(&rem.to_le_bytes());
        buf[18] = 2;
        buf[19] = ft;
        buf[20..22].copy_from_slice(b"..");
        if let Err(e) = self.write_block(disk, blk, &buf) {
            let _ = self.free_inode(disk, child_ino, now);
            return Err(e);
        }
        child.size = u64::from(sb.block_size);
        child.links_count = 2;
        self.write_inode(disk, child_ino, &child, false)?;

        if let Err(e) = self.insert_dir_entry(disk, parent_ino, child_ino, name, FT_DIR, now) {
            let _ = self.free_inode(disk, child_ino, now);
            return Err(e);
        }
        // Re-read parent because insert_dir_entry updated parent's mtime/size/blocks.
        parent = self.read_inode(disk, parent_ino)?;
        parent.links_count = parent.links_count.saturating_add(1);
        parent.mtime = now;
        parent.ctime = now;
        self.write_inode(disk, parent_ino, &parent, false)?;
        to_vfs_inode(child_ino)
    }

    pub(crate) fn rmdir(
        &mut self,
        disk: &mut impl ReadAt,
        parent_vfs: u32,
        name: &[u8],
        now: i64,
    ) -> Result<(u32, bool)> {
        self.require_writable(disk)?;
        if name == b"." || name == b".." {
            return Err(EINVAL);
        }
        let target = self.lookup(disk, parent_vfs, name)?;
        if !target.is_directory() {
            return Err(ENOTDIR);
        }
        let target_ino = to_ext2_ino(target.inode)?;
        if target_ino == ROOT_INO {
            return Err(-16); // EBUSY
        }
        if !self.is_dir_empty(disk, target_ino)? {
            return Err(ENOTEMPTY);
        }
        let parent_ino = to_ext2_ino(parent_vfs)?;
        self.remove_dir_entry(disk, parent_ino, name, now)?;
        let mut parent = self.read_inode(disk, parent_ino)?;
        parent.links_count = parent.links_count.saturating_sub(1);
        parent.mtime = now;
        parent.ctime = now;
        self.write_inode(disk, parent_ino, &parent, false)?;

        let mut child = self.read_inode(disk, target_ino)?;
        child.links_count = 0;
        child.ctime = now;
        self.write_inode(disk, target_ino, &child, false)?;
        Ok((target.inode, true))
    }

    pub(crate) fn unlink(
        &mut self,
        disk: &mut impl ReadAt,
        parent_vfs: u32,
        name: &[u8],
        now: i64,
    ) -> Result<(u32, bool)> {
        self.require_writable(disk)?;
        let target = self.lookup(disk, parent_vfs, name)?;
        if target.is_directory() {
            return Err(EISDIR);
        }
        let parent_ino = to_ext2_ino(parent_vfs)?;
        let target_ino = to_ext2_ino(target.inode)?;
        self.remove_dir_entry(disk, parent_ino, name, now)?;
        let mut child = self.read_inode(disk, target_ino)?;
        child.links_count = child.links_count.saturating_sub(1);
        child.ctime = now;
        let zero = child.links_count == 0;
        self.write_inode(disk, target_ino, &child, false)?;
        Ok((target.inode, zero))
    }

    pub(crate) fn reclaim_inode(
        &mut self,
        disk: &mut impl ReadAt,
        vfs_inode: u32,
        now: i64,
    ) -> Result<()> {
        if !self.writable || !disk.can_write() {
            return Ok(());
        }
        let ino = to_ext2_ino(vfs_inode)?;
        let raw = self.read_inode(disk, ino)?;
        if raw.links_count == 0 && raw.dtime == 0 {
            self.free_inode(disk, ino, now)?;
        }
        Ok(())
    }

    pub(crate) fn link(
        &mut self,
        disk: &mut impl ReadAt,
        target_vfs: u32,
        new_parent_vfs: u32,
        new_name: &[u8],
        now: i64,
    ) -> Result<()> {
        self.require_writable(disk)?;
        if self.lookup(disk, new_parent_vfs, new_name).is_ok() {
            return Err(EEXIST);
        }
        let target_ino = to_ext2_ino(target_vfs)?;
        let mut target = self.read_inode(disk, target_ino)?;
        if target.mode & 0o170000 == 0o040000 {
            return Err(EPERM);
        }
        if target.links_count >= 32000 {
            return Err(-31); // EMLINK
        }
        let new_parent_ino = to_ext2_ino(new_parent_vfs)?;
        let ft = mode_to_ft(target.mode);
        self.insert_dir_entry(disk, new_parent_ino, target_ino, new_name, ft, now)?;
        target.links_count = target.links_count.saturating_add(1);
        target.ctime = now;
        self.write_inode(disk, target_ino, &target, false)?;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn symlink(
        &mut self,
        disk: &mut impl ReadAt,
        parent_vfs: u32,
        name: &[u8],
        target: &[u8],
        uid: u32,
        gid: u32,
        now: i64,
    ) -> Result<u32> {
        self.require_writable(disk)?;
        if self.lookup(disk, parent_vfs, name).is_ok() {
            return Err(EEXIST);
        }
        let sb = self.sb.ok_or(EIO)?;
        let parent_ino = to_ext2_ino(parent_vfs)?;
        let group = self.inode_group(parent_ino)?;
        let child_ino = self.alloc_inode(disk, group, false, 0o120777, uid, gid, 0, now)?;
        let mut child = self.read_inode(disk, child_ino)?;
        child.links_count = 1;
        child.size = target.len() as u64;
        if target.len() <= 60 {
            let mut raw_inline = [0u8; 60];
            raw_inline[..target.len()].copy_from_slice(target);
            for (i, word) in child.block.iter_mut().enumerate() {
                *word = u32::from_le_bytes(raw_inline[i * 4..i * 4 + 4].try_into().unwrap());
            }
        } else {
            let bsz = sb.block_size as usize;
            let mut done = 0usize;
            while done < target.len() {
                let lbn = (done / bsz) as u32;
                let count = bsz.min(target.len() - done);
                let phys = match self.ensure_block(disk, &mut child, group, lbn) {
                    Ok(b) => b,
                    Err(e) => {
                        let _ = self.free_inode(disk, child_ino, now);
                        return Err(e);
                    }
                };
                let disk_off = u64::from(phys) * u64::from(sb.block_size);
                if let Err(e) = self.write_bytes(disk, disk_off, &target[done..done + count]) {
                    let _ = self.free_inode(disk, child_ino, now);
                    return Err(e);
                }
                done += count;
            }
        }
        self.write_inode(disk, child_ino, &child, false)?;
        if let Err(e) = self.insert_dir_entry(disk, parent_ino, child_ino, name, FT_SYMLINK, now) {
            let _ = self.free_inode(disk, child_ino, now);
            return Err(e);
        }
        to_vfs_inode(child_ino)
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn mknod(
        &mut self,
        disk: &mut impl ReadAt,
        parent_vfs: u32,
        name: &[u8],
        mode: u16,
        rdev: u32,
        uid: u32,
        gid: u32,
        now: i64,
    ) -> Result<u32> {
        self.require_writable(disk)?;
        if self.lookup(disk, parent_vfs, name).is_ok() {
            return Err(EEXIST);
        }
        let parent_ino = to_ext2_ino(parent_vfs)?;
        let group = self.inode_group(parent_ino)?;
        let child_ino = self.alloc_inode(disk, group, false, mode, uid, gid, rdev, now)?;
        let mut child = self.read_inode(disk, child_ino)?;
        child.links_count = 1;
        self.write_inode(disk, child_ino, &child, false)?;
        let ft = mode_to_ft(mode);
        if let Err(e) = self.insert_dir_entry(disk, parent_ino, child_ino, name, ft, now) {
            let _ = self.free_inode(disk, child_ino, now);
            return Err(e);
        }
        to_vfs_inode(child_ino)
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn rename(
        &mut self,
        disk: &mut impl ReadAt,
        old_parent_vfs: u32,
        old_name: &[u8],
        new_parent_vfs: u32,
        new_name: &[u8],
        noreplace: bool,
        now: i64,
    ) -> Result<Option<(u32, bool)>> {
        self.require_writable(disk)?;
        let src = self.lookup(disk, old_parent_vfs, old_name)?;
        let src_ino = to_ext2_ino(src.inode)?;
        let old_parent_ino = to_ext2_ino(old_parent_vfs)?;
        let new_parent_ino = to_ext2_ino(new_parent_vfs)?;
        let src_is_dir = src.is_directory();

        let existing = match self.lookup(disk, new_parent_vfs, new_name) {
            Ok(meta) => Some(meta),
            Err(ENOENT) => None,
            Err(e) => return Err(e),
        };
        if let Some(dst) = existing {
            if noreplace {
                return Err(EEXIST);
            }
            if dst.inode == src.inode {
                return Ok(None);
            }
            if src_is_dir && !dst.is_directory() {
                return Err(ENOTDIR);
            }
            if !src_is_dir && dst.is_directory() {
                return Err(EISDIR);
            }
            if dst.is_directory() && !self.is_dir_empty(disk, to_ext2_ino(dst.inode)?)? {
                return Err(ENOTEMPTY);
            }
        }
        if src_is_dir
            && old_parent_ino != new_parent_ino
            && self.is_ancestor(disk, src_ino, new_parent_ino)?
        {
            return Err(EINVAL);
        }

        let ft = mode_to_ft(src.mode);
        let replaced = if let Some(dst) = existing {
            let dst_ino = to_ext2_ino(dst.inode)?;
            self.update_dir_entry_ino(disk, new_parent_ino, new_name, src_ino, ft, now)?;
            let mut dst_raw = self.read_inode(disk, dst_ino)?;
            if dst.is_directory() {
                dst_raw.links_count = 0;
            } else {
                dst_raw.links_count = dst_raw.links_count.saturating_sub(1);
            }
            dst_raw.ctime = now;
            let zero = dst_raw.links_count == 0;
            self.write_inode(disk, dst_ino, &dst_raw, false)?;
            Some((dst.inode, zero, dst.is_directory()))
        } else {
            self.insert_dir_entry(disk, new_parent_ino, src_ino, new_name, ft, now)?;
            None
        };

        self.remove_dir_entry(disk, old_parent_ino, old_name, now)?;

        if src_is_dir {
            if old_parent_ino != new_parent_ino {
                self.update_dir_entry_ino(disk, src_ino, b"..", new_parent_ino, FT_DIR, now)?;
                let mut old_p = self.read_inode(disk, old_parent_ino)?;
                old_p.links_count = old_p.links_count.saturating_sub(1);
                old_p.mtime = now;
                old_p.ctime = now;
                self.write_inode(disk, old_parent_ino, &old_p, false)?;

                if replaced.is_none() {
                    let mut new_p = self.read_inode(disk, new_parent_ino)?;
                    new_p.links_count = new_p.links_count.saturating_add(1);
                    new_p.mtime = now;
                    new_p.ctime = now;
                    self.write_inode(disk, new_parent_ino, &new_p, false)?;
                }
            } else if let Some((_, _, true)) = replaced {
                // Same-directory rename replacing an empty subdir drops parent's link count by 1.
                let mut p = self.read_inode(disk, old_parent_ino)?;
                p.links_count = p.links_count.saturating_sub(1);
                p.mtime = now;
                p.ctime = now;
                self.write_inode(disk, old_parent_ino, &p, false)?;
            }
        }

        let mut src_raw = self.read_inode(disk, src_ino)?;
        src_raw.ctime = now;
        self.write_inode(disk, src_ino, &src_raw, false)?;
        Ok(replaced.map(|(ino, zero, _)| (ino, zero)))
    }

    pub(crate) fn chmod(
        &mut self,
        disk: &mut impl ReadAt,
        vfs_inode: u32,
        mode: u16,
        now: i64,
    ) -> Result<()> {
        self.require_writable(disk)?;
        let ino = to_ext2_ino(vfs_inode)?;
        let mut raw = self.read_inode(disk, ino)?;
        raw.mode = (raw.mode & 0o170000) | (mode & 0o7777);
        raw.ctime = now;
        self.write_inode(disk, ino, &raw, false)
    }

    pub(crate) fn chown(
        &mut self,
        disk: &mut impl ReadAt,
        vfs_inode: u32,
        uid: u32,
        gid: u32,
        now: i64,
    ) -> Result<()> {
        self.require_writable(disk)?;
        let ino = to_ext2_ino(vfs_inode)?;
        let mut raw = self.read_inode(disk, ino)?;
        let changed = (uid != u32::MAX && uid != raw.uid) || (gid != u32::MAX && gid != raw.gid);
        if uid != u32::MAX {
            raw.uid = uid;
        }
        if gid != u32::MAX {
            raw.gid = gid;
        }
        if changed && raw.mode & 0o170000 != 0o040000 && raw.mode & 0o111 != 0 {
            raw.mode &= !0o6000;
        }
        raw.ctime = now;
        self.write_inode(disk, ino, &raw, false)
    }

    pub(crate) fn set_times(
        &mut self,
        disk: &mut impl ReadAt,
        vfs_inode: u32,
        atime: Option<i64>,
        mtime: Option<i64>,
        ctime: i64,
    ) -> Result<()> {
        self.require_writable(disk)?;
        let ino = to_ext2_ino(vfs_inode)?;
        let mut raw = self.read_inode(disk, ino)?;
        if let Some(a) = atime {
            raw.atime = a;
        }
        if let Some(m) = mtime {
            raw.mtime = m;
        }
        raw.ctime = ctime;
        self.write_inode(disk, ino, &raw, false)
    }

    pub(crate) fn fs_flags(&self, disk: &mut impl ReadAt, vfs_inode: u32) -> Result<u32> {
        let ino = to_ext2_ino(vfs_inode)?;
        Ok(self.read_inode(disk, ino)?.flags)
    }

    pub(crate) fn set_fs_flags(
        &mut self,
        disk: &mut impl ReadAt,
        vfs_inode: u32,
        flags: u32,
        now: i64,
    ) -> Result<()> {
        self.require_writable(disk)?;
        let ino = to_ext2_ino(vfs_inode)?;
        let mut raw = self.read_inode(disk, ino)?;
        let allowed = EXT2_IMMUTABLE_FL | EXT2_APPEND_FL;
        raw.flags = (raw.flags & !allowed) | (flags & allowed);
        raw.ctime = now;
        self.write_inode(disk, ino, &raw, false)
    }

    fn read_xattr_entries(&self, disk: &mut impl ReadAt, acl_blk: u32) -> Result<Vec<XattrRecord>> {
        if acl_blk == 0 {
            return Ok(Vec::new());
        }
        let sb = self.sb.ok_or(EIO)?;
        let bsz = sb.block_size as usize;
        let mut buf = [0u8; MAX_BLOCK_SIZE];
        self.read_block(disk, acl_blk, &mut buf)?;
        let magic = u32::from_le_bytes(buf[0..4].try_into().unwrap());
        if magic != EXT2_XATTR_MAGIC {
            return Err(EIO);
        }
        let mut entries = Vec::new();
        let mut pos = 32usize;
        while pos + 4 <= bsz {
            let word = u32::from_le_bytes(buf[pos..pos + 4].try_into().unwrap());
            if word == 0 {
                break;
            }
            if pos + 16 > bsz {
                return Err(EIO);
            }
            let name_len = usize::from(buf[pos]);
            let name_index = buf[pos + 1];
            let val_offs = usize::from(u16::from_le_bytes([buf[pos + 2], buf[pos + 3]]));
            let val_size = usize::try_from(u32::from_le_bytes(
                buf[pos + 8..pos + 12].try_into().unwrap(),
            ))
            .map_err(|_| EIO)?;
            let entry_len = (16 + name_len + 3) & !3;
            if pos + entry_len > bsz || val_offs + val_size > bsz {
                return Err(EIO);
            }
            let mut name = Vec::new();
            name.try_reserve_exact(name_len).map_err(|_| -12isize)?;
            name.extend_from_slice(&buf[pos + 16..pos + 16 + name_len]);
            let mut value = Vec::new();
            value.try_reserve_exact(val_size).map_err(|_| -12isize)?;
            value.extend_from_slice(&buf[val_offs..val_offs + val_size]);
            entries.try_reserve(1).map_err(|_| -12isize)?;
            entries.push((name_index, name, value));
            pos += entry_len;
        }
        Ok(entries)
    }

    fn write_xattr_entries(
        &mut self,
        disk: &mut impl ReadAt,
        ino: u32,
        raw: &mut super::RawInode,
        entries: &[XattrRecord],
    ) -> Result<()> {
        let sb = self.sb.ok_or(EIO)?;
        let bsz = sb.block_size as usize;
        let spb = sb.block_size / 512;
        if entries.is_empty() {
            if raw.file_acl != 0 {
                let old = raw.file_acl;
                raw.file_acl = 0;
                raw.blocks = raw.blocks.saturating_sub(spb);
                self.free_block(disk, old)?;
            }
            return Ok(());
        }
        let mut buf = [0u8; MAX_BLOCK_SIZE];
        buf[0..4].copy_from_slice(&EXT2_XATTR_MAGIC.to_le_bytes());
        buf[4..8].copy_from_slice(&1u32.to_le_bytes()); // h_refcount
        buf[8..12].copy_from_slice(&1u32.to_le_bytes()); // h_blocks

        let mut hdr_pos = 32usize;
        let mut val_end = bsz;
        let mut block_hash = 0u32;
        for (name_index, name, value) in entries {
            let entry_len = (16 + name.len() + 3) & !3;
            let aligned_val = (value.len() + 3) & !3;
            if val_end < aligned_val || hdr_pos + entry_len + 4 > val_end - aligned_val {
                return Err(ENOSPC);
            }
            val_end -= aligned_val;
            let val_offs = if value.is_empty() { 0 } else { val_end };
            if !value.is_empty() {
                buf[val_offs..val_offs + value.len()].copy_from_slice(value);
            }
            let ehash = xattr_entry_hash(name, value);
            block_hash = (block_hash << 16) ^ (block_hash >> 16) ^ ehash;
            buf[hdr_pos] = name.len() as u8;
            buf[hdr_pos + 1] = *name_index;
            buf[hdr_pos + 2..hdr_pos + 4].copy_from_slice(&(val_offs as u16).to_le_bytes());
            buf[hdr_pos + 4..hdr_pos + 8].fill(0); // e_value_block = 0
            buf[hdr_pos + 8..hdr_pos + 12].copy_from_slice(&(value.len() as u32).to_le_bytes());
            buf[hdr_pos + 12..hdr_pos + 16].copy_from_slice(&ehash.to_le_bytes());
            buf[hdr_pos + 16..hdr_pos + 16 + name.len()].copy_from_slice(name);
            hdr_pos += entry_len;
        }
        buf[12..16].copy_from_slice(&block_hash.to_le_bytes());

        let blk = if raw.file_acl != 0 {
            raw.file_acl
        } else {
            let group = self.inode_group(ino)?;
            let b = self.alloc_block(disk, group)?;
            raw.file_acl = b;
            raw.blocks = raw.blocks.saturating_add(spb);
            b
        };
        self.write_block(disk, blk, &buf)
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn set_xattr(
        &mut self,
        disk: &mut impl ReadAt,
        vfs_inode: u32,
        name: &[u8],
        value: &[u8],
        create_only: bool,
        replace_only: bool,
        now: i64,
    ) -> Result<()> {
        self.require_writable(disk)?;
        let (idx, suffix) = split_xattr_prefix(name)?;
        let ino = to_ext2_ino(vfs_inode)?;
        let mut raw = self.read_inode(disk, ino)?;
        if raw.flags & (EXT2_IMMUTABLE_FL | EXT2_APPEND_FL) != 0 {
            return Err(EPERM);
        }
        let mut entries = self.read_xattr_entries(disk, raw.file_acl)?;
        let pos = entries
            .iter()
            .position(|(i, n, _)| *i == idx && n.as_slice() == suffix);
        match (pos, create_only, replace_only) {
            (Some(_), true, _) => return Err(EEXIST),
            (None, _, true) => return Err(ENODATA),
            (Some(p), false, _) => {
                let mut v = Vec::new();
                v.try_reserve_exact(value.len()).map_err(|_| ENOSPC)?;
                v.extend_from_slice(value);
                entries[p].2 = v;
            }
            (None, _, false) => {
                let mut n = Vec::new();
                n.try_reserve_exact(suffix.len()).map_err(|_| ENOSPC)?;
                n.extend_from_slice(suffix);
                let mut v = Vec::new();
                v.try_reserve_exact(value.len()).map_err(|_| ENOSPC)?;
                v.extend_from_slice(value);
                entries.try_reserve(1).map_err(|_| ENOSPC)?;
                entries.push((idx, n, v));
            }
        }
        entries.sort_by(|a, b| {
            (a.0, a.1.len(), a.1.as_slice()).cmp(&(b.0, b.1.len(), b.1.as_slice()))
        });
        self.write_xattr_entries(disk, ino, &mut raw, &entries)?;
        raw.ctime = now;
        self.write_inode(disk, ino, &raw, false)
    }

    pub(crate) fn get_xattr(
        &self,
        disk: &mut impl ReadAt,
        vfs_inode: u32,
        name: &[u8],
    ) -> Result<Vec<u8>> {
        let (idx, suffix) = split_xattr_prefix(name)?;
        let ino = to_ext2_ino(vfs_inode)?;
        let raw = self.read_inode(disk, ino)?;
        let entries = self.read_xattr_entries(disk, raw.file_acl)?;
        entries
            .into_iter()
            .find(|(i, n, _)| *i == idx && n.as_slice() == suffix)
            .map(|(_, _, v)| v)
            .ok_or(ENODATA)
    }

    pub(crate) fn list_xattr(
        &self,
        disk: &mut impl ReadAt,
        vfs_inode: u32,
        mut include: impl FnMut(&[u8]) -> bool,
        mut out: Option<&mut [u8]>,
    ) -> Result<usize> {
        let ino = to_ext2_ino(vfs_inode)?;
        let raw = self.read_inode(disk, ino)?;
        let entries = self.read_xattr_entries(disk, raw.file_acl)?;
        let mut total = 0usize;
        let mut full = [0u8; 264];
        for (idx, suffix, _) in &entries {
            let Some(prefix) = xattr_prefix_bytes(*idx) else {
                continue;
            };
            let len = prefix.len() + suffix.len();
            if len > full.len() {
                continue;
            }
            full[..prefix.len()].copy_from_slice(prefix);
            full[prefix.len()..len].copy_from_slice(suffix);
            let full_name = &full[..len];
            if !include(full_name) {
                continue;
            }
            let need = len + 1;
            if let Some(buf) = out.as_deref_mut() {
                if total + need > buf.len() {
                    return Err(ERANGE);
                }
                buf[total..total + len].copy_from_slice(full_name);
                buf[total + len] = 0;
            }
            total += need;
        }
        Ok(total)
    }

    pub(crate) fn remove_xattr(
        &mut self,
        disk: &mut impl ReadAt,
        vfs_inode: u32,
        name: &[u8],
        now: i64,
    ) -> Result<()> {
        self.require_writable(disk)?;
        let (idx, suffix) = split_xattr_prefix(name)?;
        let ino = to_ext2_ino(vfs_inode)?;
        let mut raw = self.read_inode(disk, ino)?;
        if raw.flags & (EXT2_IMMUTABLE_FL | EXT2_APPEND_FL) != 0 {
            return Err(EPERM);
        }
        let mut entries = self.read_xattr_entries(disk, raw.file_acl)?;
        let pos = entries
            .iter()
            .position(|(i, n, _)| *i == idx && n.as_slice() == suffix)
            .ok_or(ENODATA)?;
        entries.remove(pos);
        self.write_xattr_entries(disk, ino, &mut raw, &entries)?;
        raw.ctime = now;
        self.write_inode(disk, ino, &raw, false)
    }
}
