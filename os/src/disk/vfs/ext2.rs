// SPDX-License-Identifier: GPL-3.0-only
//! Real ext2 filesystem implementation (on-disk format per Linux ext2 specification).
//!
//! Stage 4A: Superblock recognition, feature validation, block group descriptors,
//! inode table reading, direct/indirect block addressing, directory parsing,
//! regular file and symlink reads, and statfs metadata.
use super::{EINVAL, EIO, ENOENT, ENOTDIR, EROFS, Metadata, ReadAt, Result, ext4::Partition};
use alloc::vec::Vec;

#[path = "ext2/ops.rs"]
mod ops;
#[path = "ext2/write.rs"]
mod write;

pub(super) const MAX_INODES: u32 = 262_144;
pub(super) const END: u32 = super::overlay::FIRST_INODE - super::MAX_OPEN_FILES as u32 - 64;
pub(super) const FIRST: u32 = END - MAX_INODES;
pub(crate) const ROOT: u32 = FIRST + 1; // ext2 inode 2

pub(super) const SUPER_MAGIC: u16 = 0xef53;
const ROOT_INO: u32 = 2;
const MAX_BLOCK_SIZE: usize = 4096;

// Ext2 feature bitmasks (Linux fs/ext2/ext2.h)
const COMPAT_HAS_JOURNAL: u32 = 0x0004;
const INCOMPAT_FILETYPE: u32 = 0x0002;
const RO_COMPAT_SPARSE_SUPER: u32 = 0x0001;
const RO_COMPAT_LARGE_FILE: u32 = 0x0002;
const ALLOWED_RO_COMPAT_RW: u32 = RO_COMPAT_SPARSE_SUPER | RO_COMPAT_LARGE_FILE;

// Ext2 directory file types
pub(super) const FT_UNKNOWN: u8 = 0;
pub(super) const FT_REG_FILE: u8 = 1;
pub(super) const FT_DIR: u8 = 2;
pub(super) const FT_CHRDEV: u8 = 3;
pub(super) const FT_BLKDEV: u8 = 4;
pub(super) const FT_FIFO: u8 = 5;
pub(super) const FT_SOCK: u8 = 6;
pub(super) const FT_SYMLINK: u8 = 7;

#[allow(dead_code)]
pub(super) fn contains(inode: u32) -> bool {
    (FIRST..END).contains(&inode)
}

#[allow(dead_code)]
pub(super) fn to_vfs_inode(ext2_ino: u32) -> Result<u32> {
    if ext2_ino == 0 || ext2_ino > MAX_INODES {
        return Err(EIO);
    }
    Ok(FIRST + (ext2_ino - 1))
}

#[allow(dead_code)]
pub(super) fn to_ext2_ino(vfs_inode: u32) -> Result<u32> {
    if !contains(vfs_inode) {
        return Err(ENOENT);
    }
    Ok((vfs_inode - FIRST) + 1)
}

fn le16(bytes: &[u8], offset: usize) -> u16 {
    u16::from_le_bytes([bytes[offset], bytes[offset + 1]])
}

fn le32(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap())
}

pub(super) fn mode_to_dtype(mode: u16) -> u8 {
    match mode & 0o170000 {
        0o010000 => 1,  // DT_FIFO
        0o020000 => 2,  // DT_CHR
        0o040000 => 4,  // DT_DIR
        0o060000 => 6,  // DT_BLK
        0o100000 => 8,  // DT_REG
        0o120000 => 10, // DT_LNK
        0o140000 => 12, // DT_SOCK
        _ => 0,
    }
}

fn ft_to_dtype(ft: u8) -> u8 {
    match ft {
        FT_REG_FILE => 8,
        FT_DIR => 4,
        FT_CHRDEV => 2,
        FT_BLKDEV => 6,
        FT_FIFO => 1,
        FT_SOCK => 12,
        FT_SYMLINK => 10,
        _ => 0,
    }
}

#[derive(Clone, Copy, Debug)]
#[allow(dead_code)]
pub(crate) struct Superblock {
    pub(crate) inodes_count: u32,
    pub(crate) blocks_count: u32,
    pub(crate) r_blocks_count: u32,
    pub(crate) free_blocks_count: u32,
    pub(crate) free_inodes_count: u32,
    pub(crate) first_data_block: u32,
    pub(crate) block_size: u32,
    pub(crate) blocks_per_group: u32,
    pub(crate) inodes_per_group: u32,
    pub(crate) rev_level: u32,
    pub(crate) first_ino: u32,
    pub(crate) inode_size: u16,
    pub(crate) feature_compat: u32,
    pub(crate) feature_incompat: u32,
    pub(crate) feature_ro_compat: u32,
    pub(crate) uuid: [u8; 16],
    pub(crate) group_count: u32,
}

impl Superblock {
    fn parse(raw: &[u8; 1024], total_bytes: u64, writable: bool) -> Result<Self> {
        let magic = le16(raw, 0x38);
        if magic != SUPER_MAGIC {
            return Err(EINVAL);
        }
        let log_block_size = le32(raw, 0x18);
        if log_block_size > 2 {
            return Err(EINVAL);
        }
        let block_size = 1024u32 << log_block_size;
        let first_data_block = le32(raw, 0x14);
        let expected_first = u32::from(block_size == 1024);
        if first_data_block != expected_first {
            return Err(EINVAL);
        }
        let inodes_count = le32(raw, 0x00);
        let blocks_count = le32(raw, 0x04);
        let r_blocks_count = le32(raw, 0x08);
        let free_blocks_count = le32(raw, 0x0c);
        let free_inodes_count = le32(raw, 0x10);
        let blocks_per_group = le32(raw, 0x20);
        let inodes_per_group = le32(raw, 0x28);
        let rev_level = le32(raw, 0x4c);
        if rev_level > 1
            || !(ROOT_INO..=MAX_INODES).contains(&inodes_count)
            || blocks_count <= first_data_block + 2
            || blocks_per_group == 0
            || inodes_per_group == 0
            || blocks_per_group > block_size * 8
            || inodes_per_group > block_size * 8
            || u64::from(blocks_count) * u64::from(block_size) > total_bytes
        {
            return Err(EINVAL);
        }
        let (first_ino, inode_size, feature_compat, feature_incompat, feature_ro_compat) =
            if rev_level == 0 {
                (11u32, 128u16, 0u32, 0u32, 0u32)
            } else {
                let first_ino = le32(raw, 0x54).max(11);
                let inode_size = le16(raw, 0x58);
                if inode_size < 128
                    || !inode_size.is_power_of_two()
                    || u32::from(inode_size) > block_size
                {
                    return Err(EINVAL);
                }
                (
                    first_ino,
                    inode_size,
                    le32(raw, 0x5c),
                    le32(raw, 0x60),
                    le32(raw, 0x64),
                )
            };

        // Reject unsupported incompatible features (e.g. EXT4 extents, 64-bit, journal recovery,
        // meta_bg, flex_bg, compression). Only INCOMPAT_FILETYPE is allowed.
        if feature_incompat & !INCOMPAT_FILETYPE != 0 {
            return Err(EINVAL);
        }
        // Reject journaled or unknown ro_compat features when mounting read-write.
        if writable {
            if feature_compat & COMPAT_HAS_JOURNAL != 0 {
                return Err(EINVAL);
            }
            if feature_ro_compat & !ALLOWED_RO_COMPAT_RW != 0 {
                return Err(EINVAL);
            }
        }

        let data_blocks = blocks_count - first_data_block;
        let group_count = data_blocks.div_ceil(blocks_per_group);
        if group_count == 0
            || group_count
                .checked_mul(inodes_per_group)
                .is_none_or(|n| n != inodes_count)
        {
            return Err(EINVAL);
        }

        let mut uuid = [0u8; 16];
        uuid.copy_from_slice(&raw[0x68..0x78]);
        Ok(Self {
            inodes_count,
            blocks_count,
            r_blocks_count,
            free_blocks_count,
            free_inodes_count,
            first_data_block,
            block_size,
            blocks_per_group,
            inodes_per_group,
            rev_level,
            first_ino,
            inode_size,
            feature_compat,
            feature_incompat,
            feature_ro_compat,
            uuid,
            group_count,
        })
    }

    pub(super) fn has_filetype(&self) -> bool {
        self.feature_incompat & INCOMPAT_FILETYPE != 0
    }

    pub(super) fn ptrs_per_block(&self) -> u32 {
        self.block_size / 4
    }

    pub(super) fn gdt_offset(&self) -> u64 {
        u64::from(self.first_data_block + 1) * u64::from(self.block_size)
    }

    pub(super) fn inode_table_blocks(&self) -> u32 {
        (u64::from(self.inodes_per_group) * u64::from(self.inode_size))
            .div_ceil(u64::from(self.block_size)) as u32
    }
}

#[derive(Clone, Copy, Debug)]
#[allow(dead_code)]
pub(super) struct GroupDesc {
    pub(super) block_bitmap: u32,
    pub(super) inode_bitmap: u32,
    pub(super) inode_table: u32,
    pub(super) free_blocks_count: u16,
    pub(super) free_inodes_count: u16,
    pub(super) used_dirs_count: u16,
}

impl GroupDesc {
    fn parse(raw: &[u8]) -> Self {
        Self {
            block_bitmap: le32(raw, 0),
            inode_bitmap: le32(raw, 4),
            inode_table: le32(raw, 8),
            free_blocks_count: le16(raw, 12),
            free_inodes_count: le16(raw, 14),
            used_dirs_count: le16(raw, 16),
        }
    }
}

#[derive(Clone, Copy, Debug)]
#[allow(dead_code)]
pub(super) struct RawInode {
    pub(super) mode: u16,
    pub(super) uid: u32,
    pub(super) size: u64,
    pub(super) atime: i64,
    pub(super) ctime: i64,
    pub(super) mtime: i64,
    pub(super) dtime: u32,
    pub(super) gid: u32,
    pub(super) links_count: u16,
    pub(super) blocks: u32,
    pub(super) flags: u32,
    pub(super) block: [u32; 15],
    pub(super) generation: u32,
    pub(super) file_acl: u32,
}

impl RawInode {
    fn parse(raw: &[u8], rev_level: u32) -> Self {
        let mode = le16(raw, 0x00);
        let uid_lo = u32::from(le16(raw, 0x02));
        let size_lo = u64::from(le32(raw, 0x04));
        let atime = i64::from(le32(raw, 0x08) as i32);
        let ctime = i64::from(le32(raw, 0x0c) as i32);
        let mtime = i64::from(le32(raw, 0x10) as i32);
        let dtime = le32(raw, 0x14);
        let gid_lo = u32::from(le16(raw, 0x18));
        let links_count = le16(raw, 0x1a);
        let blocks = le32(raw, 0x1c);
        let flags = le32(raw, 0x20);
        let mut block = [0u32; 15];
        for (i, slot) in block.iter_mut().enumerate() {
            *slot = le32(raw, 0x28 + i * 4);
        }
        let generation = le32(raw, 0x64);
        let file_acl = le32(raw, 0x68);
        let size_hi = if rev_level >= 1 && (mode & 0o170000 == 0o100000) {
            u64::from(le32(raw, 0x6c))
        } else {
            0
        };
        let uid_hi = u32::from(le16(raw, 0x78));
        let gid_hi = u32::from(le16(raw, 0x7a));
        Self {
            mode,
            uid: uid_lo | (uid_hi << 16),
            size: size_lo | (size_hi << 32),
            atime,
            ctime,
            mtime,
            dtime,
            gid: gid_lo | (gid_hi << 16),
            links_count,
            blocks,
            flags,
            block,
            generation,
            file_acl,
        }
    }

    pub(super) fn rdev(&self) -> u32 {
        if !matches!(self.mode & 0o170000, 0o020000 | 0o060000) {
            return 0;
        }
        if self.block[0] != 0 {
            self.block[0]
        } else {
            self.block[1]
        }
    }

    pub(super) fn inline_symlink_bytes(&self) -> [u8; 60] {
        let mut bytes = [0u8; 60];
        for (i, word) in self.block.iter().enumerate() {
            bytes[i * 4..i * 4 + 4].copy_from_slice(&word.to_le_bytes());
        }
        bytes
    }

    pub(super) fn to_metadata(self, vfs_inode: u32) -> Metadata {
        Metadata {
            inode: vfs_inode,
            mode: self.mode,
            size: self.size,
            uid: self.uid,
            gid: self.gid,
            rdev: self.rdev(),
            links: self.links_count,
            blocks: u64::from(self.blocks),
            atime: (self.atime, 0),
            mtime: (self.mtime, 0),
            ctime: (self.ctime, 0),
        }
    }
}

#[derive(Clone, Copy, Debug)]
#[allow(dead_code)]
pub(crate) struct StatFsInfo {
    pub(crate) block_size: u64,
    pub(crate) blocks: u64,
    pub(crate) free_blocks: u64,
    pub(crate) avail_blocks: u64,
    pub(crate) inodes: u64,
    pub(crate) free_inodes: u64,
    pub(crate) fsid: u64,
}

pub(crate) struct Mount {
    partition: Partition,
    sb: Option<Superblock>,
    groups: Vec<GroupDesc>,
    writable: bool,
    pub(super) covered: u32,
    cache: Option<super::ram::LoopCache>,
    user_xattr: bool,
}

#[allow(dead_code)]
impl Mount {
    pub(crate) const EMPTY: Self = Self {
        partition: Partition::whole(0),
        sb: None,
        groups: Vec::new(),
        writable: false,
        covered: 0,
        cache: None,
        user_xattr: true,
    };

    pub(super) fn is_mounted(&self) -> bool {
        self.sb.is_some()
    }

    pub(super) fn writable(&self) -> bool {
        self.sb.is_some() && self.writable
    }

    pub(super) fn user_xattr(&self) -> bool {
        self.user_xattr
    }

    pub(super) fn set_user_xattr(&mut self, enabled: bool) {
        self.user_xattr = enabled;
    }

    pub(super) fn set_writable(&mut self, writable: bool) -> Result<()> {
        let sb = self.sb.ok_or(EINVAL)?;
        if writable
            && (sb.feature_compat & COMPAT_HAS_JOURNAL != 0
                || sb.feature_ro_compat & !ALLOWED_RO_COMPAT_RW != 0)
        {
            return Err(EINVAL);
        }
        self.writable = writable;
        Ok(())
    }

    pub(crate) fn reset(&mut self) {
        if let Some(cache) = self.cache.take() {
            cache.clear();
        }
        self.sb = None;
        self.groups.clear();
        self.writable = false;
        self.covered = 0;
        self.user_xattr = true;
    }

    pub(crate) fn open(
        &mut self,
        partition: Partition,
        disk: &mut impl super::blocks::FileMedia,
        writable: bool,
    ) -> Result<()> {
        if partition.bytes < 2048 {
            return Err(EINVAL);
        }
        let mut raw_sb = [0u8; 1024];
        partition
            .read_at(disk, 1024, &mut raw_sb)
            .map_err(|_| EIO)?;
        let sb = Superblock::parse(&raw_sb, partition.bytes, writable)?;
        let gdt_bytes = usize::try_from(sb.group_count)
            .map_err(|_| EINVAL)?
            .checked_mul(32)
            .ok_or(EINVAL)?;
        let mut raw_gdt = Vec::new();
        raw_gdt.try_reserve_exact(gdt_bytes).map_err(|_| -12isize)?;
        raw_gdt.resize(gdt_bytes, 0);
        partition
            .read_at(disk, sb.gdt_offset(), &mut raw_gdt)
            .map_err(|_| EIO)?;

        let mut groups = Vec::new();
        groups
            .try_reserve_exact(sb.group_count as usize)
            .map_err(|_| -12isize)?;
        let table_blocks = sb.inode_table_blocks();
        for i in 0..sb.group_count as usize {
            let gd = GroupDesc::parse(&raw_gdt[i * 32..i * 32 + 32]);
            if gd.block_bitmap >= sb.blocks_count
                || gd.inode_bitmap >= sb.blocks_count
                || gd.inode_table >= sb.blocks_count
                || gd.inode_table.saturating_add(table_blocks) > sb.blocks_count
            {
                return Err(EINVAL);
            }
            groups.push(gd);
        }

        self.cache = disk.file_cache();
        self.partition = partition;
        self.sb = Some(sb);
        self.groups = groups;
        self.writable = writable;

        // Verify root inode (inode 2) is a valid directory.
        let root = self.read_inode(disk, ROOT_INO)?;
        if root.mode & 0o170000 != 0o040000 {
            self.reset();
            return Err(EINVAL);
        }
        Ok(())
    }

    pub(crate) fn superblock(&self) -> Result<Superblock> {
        self.sb.ok_or(EIO)
    }

    pub(super) fn fsid(&self) -> u64 {
        self.sb.map_or(0, |sb| {
            u64::from_le_bytes(sb.uuid[0..8].try_into().unwrap())
                ^ u64::from_le_bytes(sb.uuid[8..16].try_into().unwrap())
        })
    }

    pub(crate) fn statfs(&self) -> Result<StatFsInfo> {
        let sb = self.sb.ok_or(EIO)?;
        let fsid = self.fsid();
        Ok(StatFsInfo {
            block_size: u64::from(sb.block_size),
            blocks: u64::from(sb.blocks_count),
            free_blocks: u64::from(sb.free_blocks_count),
            avail_blocks: u64::from(sb.free_blocks_count.saturating_sub(sb.r_blocks_count)),
            inodes: u64::from(sb.inodes_count),
            free_inodes: u64::from(sb.free_inodes_count),
            fsid,
        })
    }

    pub(super) fn is_dir(&self, disk: &mut impl ReadAt, vfs_inode: u32) -> bool {
        to_ext2_ino(vfs_inode)
            .and_then(|ino| self.read_inode(disk, ino))
            .is_ok_and(|raw| raw.mode & 0o170000 == 0o040000)
    }

    pub(super) fn is_unlinked(&self, disk: &mut impl ReadAt, vfs_inode: u32) -> bool {
        to_ext2_ino(vfs_inode)
            .and_then(|ino| self.read_inode(disk, ino))
            .is_ok_and(|raw| raw.links_count == 0)
    }

    pub(super) fn generation(&self, disk: &mut impl ReadAt, vfs_inode: u32) -> Result<u32> {
        let ino = to_ext2_ino(vfs_inode)?;
        Ok(self.read_inode(disk, ino)?.generation)
    }

    pub(super) fn parent(&self, disk: &mut impl ReadAt, dir_vfs: u32) -> Result<u32> {
        let meta = self.lookup(disk, dir_vfs, b"..")?;
        Ok(meta.inode)
    }

    pub(super) fn directory_name(
        &self,
        disk: &mut impl ReadAt,
        dir_vfs: u32,
        out: &mut [u8; 255],
    ) -> Result<(usize, u32)> {
        if dir_vfs == ROOT {
            return Err(ENOENT);
        }
        let parent_vfs = self.parent(disk, dir_vfs)?;
        let sb = self.sb.ok_or(EIO)?;
        let target_ino = to_ext2_ino(dir_vfs)?;
        let parent_ino = to_ext2_ino(parent_vfs)?;
        let parent = self.read_inode(disk, parent_ino)?;
        if parent.mode & 0o170000 != 0o040000 {
            return Err(ENOTDIR);
        }
        let bsz = sb.block_size as usize;
        let blocks = parent.size.div_ceil(u64::from(sb.block_size));
        let mut buf = [0u8; MAX_BLOCK_SIZE];
        for lbn in 0..blocks {
            let phys = self.map_block(disk, &parent, lbn as u32)?;
            if phys == 0 {
                continue;
            }
            self.read_block(disk, phys, &mut buf)?;
            let mut pos = 0usize;
            while pos + 8 <= bsz {
                let entry_ino = le32(&buf, pos);
                let rec_len = usize::from(le16(&buf, pos + 4));
                let name_len = usize::from(buf[pos + 6]);
                if rec_len < 8 || rec_len % 4 != 0 || pos + rec_len > bsz {
                    return Err(EIO);
                }
                if entry_ino == target_ino && 8 + name_len <= rec_len {
                    let name = &buf[pos + 8..pos + 8 + name_len];
                    if !matches!(name, b"." | b"..") {
                        out[..name_len].copy_from_slice(name);
                        return Ok((name_len, parent_vfs));
                    }
                }
                pos += rec_len;
            }
        }
        Err(ENOENT)
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn create_tmpfile(
        &mut self,
        disk: &mut impl ReadAt,
        parent_vfs: u32,
        mode: u16,
        uid: u32,
        gid: u32,
        now: i64,
    ) -> Result<u32> {
        self.require_writable(disk)?;
        let parent_ino = to_ext2_ino(parent_vfs)?;
        let group = self.inode_group(parent_ino)?;
        let file_mode = 0o100000 | (mode & 0o7777);
        let child_ino = self.alloc_inode(disk, group, false, file_mode, uid, gid, 0, now)?;
        let mut child = self.read_inode(disk, child_ino)?;
        child.links_count = 0;
        self.write_inode(disk, child_ino, &child, false)?;
        to_vfs_inode(child_ino)
    }

    fn read_block(&self, disk: &mut impl ReadAt, block: u32, buf: &mut [u8]) -> Result<()> {
        let sb = self.sb.ok_or(EIO)?;
        if block == 0 || block >= sb.blocks_count {
            return Err(EIO);
        }
        let bsz = sb.block_size as usize;
        let offset = u64::from(block) * u64::from(sb.block_size);
        self.partition
            .read_at(disk, offset, &mut buf[..bsz])
            .map_err(|_| EIO)
    }

    fn inode_offset(&self, ino: u32) -> Result<u64> {
        let sb = self.sb.ok_or(EIO)?;
        if ino == 0 || ino > sb.inodes_count {
            return Err(ENOENT);
        }
        let group = ((ino - 1) / sb.inodes_per_group) as usize;
        let local = (ino - 1) % sb.inodes_per_group;
        let gd = self.groups.get(group).ok_or(EIO)?;
        Ok(u64::from(gd.inode_table) * u64::from(sb.block_size)
            + u64::from(local) * u64::from(sb.inode_size))
    }

    pub(super) fn read_inode(&self, disk: &mut impl ReadAt, ino: u32) -> Result<RawInode> {
        let sb = self.sb.ok_or(EIO)?;
        let offset = self.inode_offset(ino)?;
        let mut raw = [0u8; 128];
        self.partition
            .read_at(disk, offset, &mut raw)
            .map_err(|_| EIO)?;
        Ok(RawInode::parse(&raw, sb.rev_level))
    }

    pub(crate) fn metadata(&self, disk: &mut impl ReadAt, vfs_inode: u32) -> Result<Metadata> {
        let ino = to_ext2_ino(vfs_inode)?;
        let raw = self.read_inode(disk, ino)?;
        Ok(raw.to_metadata(vfs_inode))
    }

    fn read_indirect_ptr(&self, disk: &mut impl ReadAt, block: u32, idx: u32) -> Result<u32> {
        let sb = self.sb.ok_or(EIO)?;
        if block == 0 || block >= sb.blocks_count || idx >= sb.ptrs_per_block() {
            return Err(EIO);
        }
        let offset = u64::from(block) * u64::from(sb.block_size) + u64::from(idx) * 4;
        let mut raw = [0u8; 4];
        self.partition
            .read_at(disk, offset, &mut raw)
            .map_err(|_| EIO)?;
        let target = u32::from_le_bytes(raw);
        if target != 0 && target >= sb.blocks_count {
            return Err(EIO);
        }
        Ok(target)
    }

    /// Map a logical block number `lbn` of `inode` to its physical block number (0 = hole).
    pub(super) fn map_block(
        &self,
        disk: &mut impl ReadAt,
        inode: &RawInode,
        lbn: u32,
    ) -> Result<u32> {
        let sb = self.sb.ok_or(EIO)?;
        let p = sb.ptrs_per_block();
        if lbn < 12 {
            let blk = inode.block[lbn as usize];
            if blk >= sb.blocks_count {
                return Err(EIO);
            }
            return Ok(blk);
        }
        let rem = lbn - 12;
        if rem < p {
            if inode.block[12] == 0 {
                return Ok(0);
            }
            return self.read_indirect_ptr(disk, inode.block[12], rem);
        }
        let rem = rem - p;
        let p2 = p.saturating_mul(p);
        if rem < p2 {
            if inode.block[13] == 0 {
                return Ok(0);
            }
            let l1 = self.read_indirect_ptr(disk, inode.block[13], rem / p)?;
            if l1 == 0 {
                return Ok(0);
            }
            return self.read_indirect_ptr(disk, l1, rem % p);
        }
        let rem = rem - p2;
        if inode.block[14] == 0 {
            return Ok(0);
        }
        let i1 = rem / p2;
        if i1 >= p {
            return Err(EIO);
        }
        let l1 = self.read_indirect_ptr(disk, inode.block[14], i1)?;
        if l1 == 0 {
            return Ok(0);
        }
        let rem2 = rem % p2;
        let l2 = self.read_indirect_ptr(disk, l1, rem2 / p)?;
        if l2 == 0 {
            return Ok(0);
        }
        self.read_indirect_ptr(disk, l2, rem2 % p)
    }

    pub(crate) fn read_file(
        &self,
        disk: &mut impl ReadAt,
        vfs_inode: u32,
        offset: u64,
        output: &mut [u8],
    ) -> Result<usize> {
        let sb = self.sb.ok_or(EIO)?;
        let ino = to_ext2_ino(vfs_inode)?;
        let raw = self.read_inode(disk, ino)?;
        if let Some(cache) = self.cache {
            let n = (raw.size.saturating_sub(offset) as usize).min(output.len());
            if cache.read(vfs_inode, offset, &mut output[..n]) {
                return Ok(n);
            }
        }
        self.read_inode_data(disk, &raw, sb.block_size, offset, output)
    }

    fn read_inode_data(
        &self,
        disk: &mut impl ReadAt,
        inode: &RawInode,
        block_size: u32,
        offset: u64,
        output: &mut [u8],
    ) -> Result<usize> {
        if offset >= inode.size || output.is_empty() {
            return Ok(0);
        }
        let total = output
            .len()
            .min((inode.size - offset).min(usize::MAX as u64) as usize);
        let bsz = u64::from(block_size);
        let mut done = 0usize;
        while done < total {
            let pos = offset + done as u64;
            let lbn = u32::try_from(pos / bsz).map_err(|_| EIO)?;
            let within = (pos % bsz) as usize;
            let count = (block_size as usize - within).min(total - done);
            let phys = self.map_block(disk, inode, lbn)?;
            if phys == 0 {
                output[done..done + count].fill(0);
            } else {
                let disk_off = u64::from(phys) * bsz + within as u64;
                self.partition
                    .read_at(disk, disk_off, &mut output[done..done + count])
                    .map_err(|_| EIO)?;
            }
            done += count;
        }
        Ok(done)
    }

    pub(crate) fn read_link(
        &self,
        disk: &mut impl ReadAt,
        vfs_inode: u32,
        output: &mut [u8],
    ) -> Result<usize> {
        let sb = self.sb.ok_or(EIO)?;
        let ino = to_ext2_ino(vfs_inode)?;
        let raw = self.read_inode(disk, ino)?;
        if raw.mode & 0o170000 != 0o120000 {
            return Err(EINVAL);
        }
        let len = usize::try_from(raw.size).map_err(|_| EIO)?;
        if len > output.len() {
            return Err(-36); // ENAMETOOLONG
        }
        if raw.blocks == 0 && len <= 60 {
            let inline = raw.inline_symlink_bytes();
            output[..len].copy_from_slice(&inline[..len]);
            Ok(len)
        } else {
            self.read_inode_data(disk, &raw, sb.block_size, 0, &mut output[..len])
        }
    }

    pub(crate) fn lookup(
        &self,
        disk: &mut impl ReadAt,
        dir_vfs_inode: u32,
        target_name: &[u8],
    ) -> Result<Metadata> {
        let sb = self.sb.ok_or(EIO)?;
        let dir_ino = to_ext2_ino(dir_vfs_inode)?;
        let dir = self.read_inode(disk, dir_ino)?;
        if dir.mode & 0o170000 != 0o040000 {
            return Err(ENOTDIR);
        }
        let bsz = sb.block_size as usize;
        let blocks = dir.size.div_ceil(u64::from(sb.block_size));
        let mut buf = [0u8; MAX_BLOCK_SIZE];
        for lbn in 0..blocks {
            let phys = self.map_block(disk, &dir, lbn as u32)?;
            if phys == 0 {
                continue;
            }
            self.read_block(disk, phys, &mut buf)?;
            let mut pos = 0usize;
            while pos + 8 <= bsz {
                let entry_ino = le32(&buf, pos);
                let rec_len = usize::from(le16(&buf, pos + 4));
                let name_len = usize::from(buf[pos + 6]);
                if rec_len < 8 || rec_len % 4 != 0 || pos + rec_len > bsz {
                    return Err(EIO);
                }
                if entry_ino != 0 && 8 + name_len <= rec_len {
                    let name = &buf[pos + 8..pos + 8 + name_len];
                    if name == target_name {
                        let vfs_ino = to_vfs_inode(entry_ino)?;
                        return self.metadata(disk, vfs_ino);
                    }
                }
                pos += rec_len;
            }
        }
        Err(ENOENT)
    }

    pub(crate) fn directory(
        &self,
        disk: &mut impl ReadAt,
        dir_vfs_inode: u32,
        mut offset: u64,
        parent_vfs_inode: u32,
        mut emit: impl FnMut(u32, u8, &[u8], u64) -> bool,
    ) -> Result<u64> {
        let sb = self.sb.ok_or(EIO)?;
        let dir_ino = to_ext2_ino(dir_vfs_inode)?;
        let dir = self.read_inode(disk, dir_ino)?;
        if dir.mode & 0o170000 != 0o040000 {
            return Err(ENOTDIR);
        }
        let bsz = sb.block_size as usize;
        let has_ft = sb.has_filetype();
        let blocks = dir.size.div_ceil(u64::from(sb.block_size));
        let mut buf = [0u8; MAX_BLOCK_SIZE];
        let mut lbn = offset / u64::from(sb.block_size);
        let mut pos = (offset % u64::from(sb.block_size)) as usize;
        while lbn < blocks {
            let phys = self.map_block(disk, &dir, lbn as u32)?;
            if phys == 0 {
                lbn += 1;
                pos = 0;
                offset = lbn * u64::from(sb.block_size);
                continue;
            }
            self.read_block(disk, phys, &mut buf)?;
            while pos + 8 <= bsz {
                let entry_ino = le32(&buf, pos);
                let rec_len = usize::from(le16(&buf, pos + 4));
                let name_len = usize::from(buf[pos + 6]);
                let file_type = buf[pos + 7];
                if rec_len < 8 || rec_len % 4 != 0 || pos + rec_len > bsz {
                    return Err(EIO);
                }
                let next_offset = lbn * u64::from(sb.block_size) + (pos + rec_len) as u64;
                if entry_ino != 0 && 8 + name_len <= rec_len {
                    let name = &buf[pos + 8..pos + 8 + name_len];
                    let vfs_ino = if dir_vfs_inode == ROOT && name == b".." {
                        parent_vfs_inode
                    } else {
                        to_vfs_inode(entry_ino)?
                    };
                    let dtype = if has_ft && file_type != FT_UNKNOWN {
                        ft_to_dtype(file_type)
                    } else if let Ok(meta) = self.metadata(disk, vfs_ino) {
                        mode_to_dtype(meta.mode)
                    } else {
                        0
                    };
                    if !emit(vfs_ino, dtype, name, next_offset) {
                        return Ok(offset);
                    }
                }
                pos += rec_len;
                offset = next_offset;
            }
            lbn += 1;
            pos = 0;
        }
        Ok(offset)
    }

    // 逐段查找要保留中间节点的类型。若前一段已指向普通文件，
    // 应在尝试下一次目录查找前返回 ENOTDIR，而非把它当作缺失的末级名称。
    pub(crate) fn resolve_path(&self, disk: &mut impl ReadAt, path: &str) -> Result<Metadata> {
        let mut current = self.metadata(disk, ROOT)?;
        for part in path.split('/').filter(|p| !p.is_empty()) {
            if !current.is_directory() {
                return Err(ENOTDIR);
            }
            current = self.lookup(disk, current.inode, part.as_bytes())?;
        }
        Ok(current)
    }
}
