// SPDX-License-Identifier: GPL-3.0-only
//! Stage 4B: Writable ext2 foundation — bitmap allocation, indirect block
//! management, file creation, writes, sparse holes, truncation, and sync.
use super::{
    EINVAL, EIO, ENOENT, ENOTDIR, EROFS, FT_BLKDEV, FT_CHRDEV, FT_DIR, FT_FIFO, FT_REG_FILE,
    FT_SOCK, FT_SYMLINK, FT_UNKNOWN, MAX_BLOCK_SIZE, Mount, RawInode, ReadAt, Result, to_ext2_ino,
    to_vfs_inode,
};

const ENOSPC: isize = -28;
const EEXIST: isize = -17;
const EXT2_INDEX_FL: u32 = 0x0000_1000;
const SECTOR: u64 = 512;

#[allow(dead_code)]
pub(super) fn mode_to_ft(mode: u16) -> u8 {
    match mode & 0o170000 {
        0o100000 => FT_REG_FILE,
        0o040000 => FT_DIR,
        0o020000 => FT_CHRDEV,
        0o060000 => FT_BLKDEV,
        0o010000 => FT_FIFO,
        0o140000 => FT_SOCK,
        0o120000 => FT_SYMLINK,
        _ => FT_UNKNOWN,
    }
}

pub(super) fn dir_entry_min_len(name_len: usize) -> usize {
    (8 + name_len + 3) & !3
}

pub(super) fn encode_inode_rdev(mode: u16, rdev: u32) -> [u32; 2] {
    if !matches!(mode & 0o170000, 0o020000 | 0o060000) {
        return [0, 0];
    }
    let major = (rdev >> 8) & 0xfff;
    let minor = (rdev & 0xff) | ((rdev >> 12) & 0xfff00);
    if major < 256 && minor < 256 {
        [(major << 8) | minor, 0]
    } else {
        [0, rdev]
    }
}

impl RawInode {
    pub(super) fn encode(&self, out: &mut [u8; 128], rev_level: u32) {
        out.fill(0);
        out[0x00..0x02].copy_from_slice(&self.mode.to_le_bytes());
        out[0x02..0x04].copy_from_slice(&(self.uid as u16).to_le_bytes());
        out[0x04..0x08].copy_from_slice(&(self.size as u32).to_le_bytes());
        out[0x08..0x0c].copy_from_slice(&(self.atime as u32).to_le_bytes());
        out[0x0c..0x10].copy_from_slice(&(self.ctime as u32).to_le_bytes());
        out[0x10..0x14].copy_from_slice(&(self.mtime as u32).to_le_bytes());
        out[0x14..0x18].copy_from_slice(&self.dtime.to_le_bytes());
        out[0x18..0x1a].copy_from_slice(&(self.gid as u16).to_le_bytes());
        out[0x1a..0x1c].copy_from_slice(&self.links_count.to_le_bytes());
        out[0x1c..0x20].copy_from_slice(&self.blocks.to_le_bytes());
        out[0x20..0x24].copy_from_slice(&self.flags.to_le_bytes());
        for (i, word) in self.block.iter().enumerate() {
            out[0x28 + i * 4..0x2c + i * 4].copy_from_slice(&word.to_le_bytes());
        }
        out[0x64..0x68].copy_from_slice(&self.generation.to_le_bytes());
        out[0x68..0x6c].copy_from_slice(&self.file_acl.to_le_bytes());
        if rev_level >= 1 && (self.mode & 0o170000 == 0o100000) {
            out[0x6c..0x70].copy_from_slice(&((self.size >> 32) as u32).to_le_bytes());
        }
        out[0x78..0x7a].copy_from_slice(&((self.uid >> 16) as u16).to_le_bytes());
        out[0x7a..0x7c].copy_from_slice(&((self.gid >> 16) as u16).to_le_bytes());
    }
}

#[allow(dead_code)]
impl Mount {
    pub(super) fn require_writable(&self, disk: &impl ReadAt) -> Result<()> {
        if !self.writable || !disk.can_write() {
            return Err(EROFS);
        }
        Ok(())
    }

    pub(super) fn write_bytes(
        &self,
        disk: &mut impl ReadAt,
        offset: u64,
        data: &[u8],
    ) -> Result<()> {
        self.require_writable(disk)?;
        if data.is_empty() {
            return Ok(());
        }
        let end = offset.checked_add(data.len() as u64).ok_or(EIO)?;
        if end > self.partition.bytes {
            return Err(EIO);
        }
        let abs_start = self.partition.offset.checked_add(offset).ok_or(EIO)?;
        let mut sector_buf = [0u8; SECTOR as usize];
        let mut done = 0usize;
        while done < data.len() {
            let pos = abs_start + done as u64;
            let sector = pos / SECTOR;
            let within = (pos % SECTOR) as usize;
            let count = (SECTOR as usize - within).min(data.len() - done);
            if count == SECTOR as usize {
                sector_buf.copy_from_slice(&data[done..done + count]);
            } else {
                disk.read_at(sector * SECTOR, &mut sector_buf)
                    .map_err(|_| EIO)?;
                sector_buf[within..within + count].copy_from_slice(&data[done..done + count]);
            }
            disk.write_sector(sector, &sector_buf).map_err(|_| EIO)?;
            done += count;
        }
        Ok(())
    }

    pub(super) fn write_block(
        &self,
        disk: &mut impl ReadAt,
        block: u32,
        data: &[u8],
    ) -> Result<()> {
        let sb = self.sb.ok_or(EIO)?;
        if block == 0 || block >= sb.blocks_count {
            return Err(EIO);
        }
        let bsz = sb.block_size as usize;
        let offset = u64::from(block) * u64::from(sb.block_size);
        self.write_bytes(disk, offset, &data[..bsz])
    }

    pub(super) fn zero_block(&self, disk: &mut impl ReadAt, block: u32) -> Result<()> {
        let zeros = [0u8; MAX_BLOCK_SIZE];
        self.write_block(disk, block, &zeros)
    }

    pub(super) fn flush_superblock(&self, disk: &mut impl ReadAt, now: Option<i64>) -> Result<()> {
        let sb = self.sb.ok_or(EIO)?;
        let mut raw = [0u8; 1024];
        self.partition
            .read_at(disk, 1024, &mut raw)
            .map_err(|_| EIO)?;
        raw[0x0c..0x10].copy_from_slice(&sb.free_blocks_count.to_le_bytes());
        raw[0x10..0x14].copy_from_slice(&sb.free_inodes_count.to_le_bytes());
        if let Some(sec) = now {
            raw[0x30..0x34].copy_from_slice(&(sec as u32).to_le_bytes()); // s_wtime
        }
        // Keep s_state = EXT2_VALID_FS (1) on sync/flush.
        raw[0x3a..0x3c].copy_from_slice(&1u16.to_le_bytes());
        self.write_bytes(disk, 1024, &raw)
    }

    pub(super) fn flush_group_desc(&self, disk: &mut impl ReadAt, group: usize) -> Result<()> {
        let sb = self.sb.ok_or(EIO)?;
        let gd = self.groups.get(group).ok_or(EIO)?;
        let offset = sb.gdt_offset() + (group as u64) * 32;
        let mut raw = [0u8; 32];
        self.partition
            .read_at(disk, offset, &mut raw)
            .map_err(|_| EIO)?;
        raw[0..4].copy_from_slice(&gd.block_bitmap.to_le_bytes());
        raw[4..8].copy_from_slice(&gd.inode_bitmap.to_le_bytes());
        raw[8..12].copy_from_slice(&gd.inode_table.to_le_bytes());
        raw[12..14].copy_from_slice(&gd.free_blocks_count.to_le_bytes());
        raw[14..16].copy_from_slice(&gd.free_inodes_count.to_le_bytes());
        raw[16..18].copy_from_slice(&gd.used_dirs_count.to_le_bytes());
        self.write_bytes(disk, offset, &raw)
    }

    pub(super) fn write_inode(
        &self,
        disk: &mut impl ReadAt,
        ino: u32,
        inode: &RawInode,
        init_extra: bool,
    ) -> Result<()> {
        let sb = self.sb.ok_or(EIO)?;
        let offset = self.inode_offset(ino)?;
        let mut core = [0u8; 128];
        inode.encode(&mut core, sb.rev_level);
        if init_extra && sb.inode_size > 128 {
            let mut full = [0u8; 256];
            let len = usize::from(sb.inode_size).min(full.len());
            full[..128].copy_from_slice(&core);
            if len >= 160 {
                // Set i_extra_isize = 32 on newly initialized 256-byte ext2 inodes.
                full[0x80..0x82].copy_from_slice(&32u16.to_le_bytes());
            }
            self.write_bytes(disk, offset, &full[..len])
        } else {
            self.write_bytes(disk, offset, &core)
        }
    }

    pub(super) fn inode_group(&self, ino: u32) -> Result<usize> {
        let sb = self.sb.ok_or(EIO)?;
        if ino == 0 || ino > sb.inodes_count {
            return Err(ENOENT);
        }
        Ok(((ino - 1) / sb.inodes_per_group) as usize)
    }

    pub(super) fn group_block_count(&self, group: usize) -> Result<u32> {
        let sb = self.sb.ok_or(EIO)?;
        let start = sb.first_data_block + (group as u32) * sb.blocks_per_group;
        let remaining = sb.blocks_count.saturating_sub(start);
        Ok(remaining.min(sb.blocks_per_group))
    }

    // 超级块给出全卷剩余量，分组位图才决定具体可分配的块。
    // 从位图下标换算盘面位置时还要考虑组起点，不能把组内编号直接用作扇区号。
    pub(super) fn alloc_block(
        &mut self,
        disk: &mut impl ReadAt,
        preferred_group: usize,
    ) -> Result<u32> {
        self.require_writable(disk)?;
        let sb = self.sb.ok_or(EIO)?;
        if sb.free_blocks_count == 0 {
            return Err(ENOSPC);
        }
        let gcount = self.groups.len();
        let mut bitmap = [0u8; MAX_BLOCK_SIZE];
        for step in 0..gcount {
            let group = (preferred_group + step) % gcount;
            if self.groups[group].free_blocks_count == 0 {
                continue;
            }
            let bmp_blk = self.groups[group].block_bitmap;
            self.read_block(disk, bmp_blk, &mut bitmap)?;
            let limit = self.group_block_count(group)? as usize;
            let mut found = None;
            for bit in 0..limit {
                if bitmap[bit / 8] & (1 << (bit % 8)) == 0 {
                    found = Some(bit);
                    break;
                }
            }
            let Some(bit) = found else {
                continue;
            };
            let phys = sb.first_data_block + (group as u32) * sb.blocks_per_group + bit as u32;
            if phys == 0 || phys >= sb.blocks_count {
                return Err(EIO);
            }
            bitmap[bit / 8] |= 1 << (bit % 8);
            self.write_block(disk, bmp_blk, &bitmap)?;
            self.zero_block(disk, phys)?;
            self.groups[group].free_blocks_count =
                self.groups[group].free_blocks_count.saturating_sub(1);
            if let Some(s) = self.sb.as_mut() {
                s.free_blocks_count = s.free_blocks_count.saturating_sub(1);
            }
            self.flush_group_desc(disk, group)?;
            self.flush_superblock(disk, None)?;
            return Ok(phys);
        }
        Err(ENOSPC)
    }

    pub(super) fn free_block(&mut self, disk: &mut impl ReadAt, block: u32) -> Result<()> {
        self.require_writable(disk)?;
        let sb = self.sb.ok_or(EIO)?;
        if block < sb.first_data_block || block >= sb.blocks_count {
            return Err(EIO);
        }
        let rel = block - sb.first_data_block;
        let group = (rel / sb.blocks_per_group) as usize;
        let bit = (rel % sb.blocks_per_group) as usize;
        let bmp_blk = self.groups.get(group).ok_or(EIO)?.block_bitmap;
        let mut bitmap = [0u8; MAX_BLOCK_SIZE];
        self.read_block(disk, bmp_blk, &mut bitmap)?;
        if bitmap[bit / 8] & (1 << (bit % 8)) == 0 {
            return Ok(());
        }
        bitmap[bit / 8] &= !(1 << (bit % 8));
        self.write_block(disk, bmp_blk, &bitmap)?;
        self.groups[group].free_blocks_count =
            self.groups[group].free_blocks_count.saturating_add(1);
        if let Some(s) = self.sb.as_mut() {
            s.free_blocks_count = s.free_blocks_count.saturating_add(1);
        }
        self.flush_group_desc(disk, group)?;
        self.flush_superblock(disk, None)?;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn alloc_inode(
        &mut self,
        disk: &mut impl ReadAt,
        preferred_group: usize,
        is_dir: bool,
        mode: u16,
        uid: u32,
        gid: u32,
        rdev: u32,
        now: i64,
    ) -> Result<u32> {
        self.require_writable(disk)?;
        let sb = self.sb.ok_or(EIO)?;
        if sb.free_inodes_count == 0 {
            return Err(ENOSPC);
        }
        let gcount = self.groups.len();
        let mut bitmap = [0u8; MAX_BLOCK_SIZE];
        for step in 0..gcount {
            let group = (preferred_group + step) % gcount;
            if self.groups[group].free_inodes_count == 0 {
                continue;
            }
            let bmp_blk = self.groups[group].inode_bitmap;
            self.read_block(disk, bmp_blk, &mut bitmap)?;
            let start_bit = if group == 0 {
                sb.first_ino.saturating_sub(1) as usize
            } else {
                0
            };
            let limit = sb.inodes_per_group as usize;
            let mut found = None;
            for bit in start_bit..limit {
                if bitmap[bit / 8] & (1 << (bit % 8)) == 0 {
                    found = Some(bit);
                    break;
                }
            }
            let Some(bit) = found else {
                continue;
            };
            let ino = (group as u32) * sb.inodes_per_group + bit as u32 + 1;
            let prev_gen = self.read_inode(disk, ino).map_or(0, |r| r.generation);
            let mut block = [0u32; 15];
            let encoded_rdev = encode_inode_rdev(mode, rdev);
            block[0] = encoded_rdev[0];
            block[1] = encoded_rdev[1];
            let new_inode = RawInode {
                mode,
                uid,
                size: 0,
                atime: now,
                ctime: now,
                mtime: now,
                dtime: 0,
                gid,
                links_count: 0,
                blocks: 0,
                flags: 0,
                block,
                generation: prev_gen.wrapping_add(1).max(1),
                file_acl: 0,
            };
            bitmap[bit / 8] |= 1 << (bit % 8);
            self.write_block(disk, bmp_blk, &bitmap)?;
            self.write_inode(disk, ino, &new_inode, true)?;
            self.groups[group].free_inodes_count =
                self.groups[group].free_inodes_count.saturating_sub(1);
            if is_dir {
                self.groups[group].used_dirs_count =
                    self.groups[group].used_dirs_count.saturating_add(1);
            }
            if let Some(s) = self.sb.as_mut() {
                s.free_inodes_count = s.free_inodes_count.saturating_sub(1);
            }
            self.flush_group_desc(disk, group)?;
            self.flush_superblock(disk, Some(now))?;
            return Ok(ino);
        }
        Err(ENOSPC)
    }

    pub(super) fn free_inode(&mut self, disk: &mut impl ReadAt, ino: u32, now: i64) -> Result<()> {
        self.require_writable(disk)?;
        let sb = self.sb.ok_or(EIO)?;
        if ino < sb.first_ino || ino > sb.inodes_count {
            return Err(EIO);
        }
        let mut raw = self.read_inode(disk, ino)?;
        let is_dir = raw.mode & 0o170000 == 0o040000;
        let has_data_blocks =
            !(raw.mode & 0o170000 == 0o120000 && raw.blocks == 0 && raw.size <= 60)
                && !matches!(
                    raw.mode & 0o170000,
                    0o020000 | 0o060000 | 0o010000 | 0o140000
                );
        if has_data_blocks {
            if let Some(cache) = self.cache {
                cache.truncate(to_vfs_inode(ino)?, 0);
            }
            self.truncate_inode_blocks(disk, &mut raw, 0)?;
        }
        if raw.file_acl != 0 {
            let acl_blk = raw.file_acl;
            raw.file_acl = 0;
            let _ = self.free_block(disk, acl_blk);
        }
        raw.size = 0;
        raw.blocks = 0;
        raw.links_count = 0;
        // Avoid small integers (<= s_inodes_count) which e2fsck interprets as
        // an ext2 orphan linked-list pointer stored in i_dtime.
        let fallback_dtime = raw.ctime.max(raw.mtime).max(1_700_000_000);
        raw.dtime = if now > i64::from(sb.inodes_count) {
            now as u32
        } else {
            fallback_dtime as u32
        };
        raw.block = [0; 15];
        self.write_inode(disk, ino, &raw, false)?;

        let group = ((ino - 1) / sb.inodes_per_group) as usize;
        let bit = ((ino - 1) % sb.inodes_per_group) as usize;
        let bmp_blk = self.groups.get(group).ok_or(EIO)?.inode_bitmap;
        let mut bitmap = [0u8; MAX_BLOCK_SIZE];
        self.read_block(disk, bmp_blk, &mut bitmap)?;
        if bitmap[bit / 8] & (1 << (bit % 8)) != 0 {
            bitmap[bit / 8] &= !(1 << (bit % 8));
            self.write_block(disk, bmp_blk, &bitmap)?;
            self.groups[group].free_inodes_count =
                self.groups[group].free_inodes_count.saturating_add(1);
            if is_dir {
                self.groups[group].used_dirs_count =
                    self.groups[group].used_dirs_count.saturating_sub(1);
            }
            if let Some(s) = self.sb.as_mut() {
                s.free_inodes_count = s.free_inodes_count.saturating_add(1);
            }
            self.flush_group_desc(disk, group)?;
            self.flush_superblock(disk, Some(now))?;
        }
        Ok(())
    }

    fn write_indirect_ptr(
        &self,
        disk: &mut impl ReadAt,
        block: u32,
        idx: u32,
        val: u32,
    ) -> Result<()> {
        let sb = self.sb.ok_or(EIO)?;
        if block == 0 || block >= sb.blocks_count || idx >= sb.ptrs_per_block() {
            return Err(EIO);
        }
        let offset = u64::from(block) * u64::from(sb.block_size) + u64::from(idx) * 4;
        self.write_bytes(disk, offset, &val.to_le_bytes())
    }

    fn sectors_per_block(&self) -> Result<u32> {
        Ok(self.sb.ok_or(EIO)?.block_size / 512)
    }

    /// Ensure logical block `lbn` of `inode` is allocated, creating indirect
    /// blocks as needed with full rollback on ENOSPC.
    pub(super) fn ensure_block(
        &mut self,
        disk: &mut impl ReadAt,
        inode: &mut RawInode,
        preferred_group: usize,
        lbn: u32,
    ) -> Result<u32> {
        let sb = self.sb.ok_or(EIO)?;
        let spb = self.sectors_per_block()?;
        let p = sb.ptrs_per_block();
        if lbn < 12 {
            let slot = lbn as usize;
            if inode.block[slot] != 0 {
                return Ok(inode.block[slot]);
            }
            let blk = self.alloc_block(disk, preferred_group)?;
            inode.block[slot] = blk;
            inode.blocks = inode.blocks.saturating_add(spb);
            return Ok(blk);
        }
        let rem = lbn - 12;
        if rem < p {
            let mut created_ind = false;
            let ind = if inode.block[12] != 0 {
                inode.block[12]
            } else {
                let b = self.alloc_block(disk, preferred_group)?;
                inode.block[12] = b;
                inode.blocks = inode.blocks.saturating_add(spb);
                created_ind = true;
                b
            };
            let existing = self.read_indirect_ptr(disk, ind, rem)?;
            if existing != 0 {
                return Ok(existing);
            }
            let data_blk = match self.alloc_block(disk, preferred_group) {
                Ok(b) => b,
                Err(e) => {
                    if created_ind {
                        inode.block[12] = 0;
                        inode.blocks = inode.blocks.saturating_sub(spb);
                        let _ = self.free_block(disk, ind);
                    }
                    return Err(e);
                }
            };
            self.write_indirect_ptr(disk, ind, rem, data_blk)?;
            inode.blocks = inode.blocks.saturating_add(spb);
            return Ok(data_blk);
        }
        let rem = rem - p;
        let p2 = p.saturating_mul(p);
        if rem < p2 {
            let i1 = rem / p;
            let i2 = rem % p;
            let mut created_dind = false;
            let dind = if inode.block[13] != 0 {
                inode.block[13]
            } else {
                let b = self.alloc_block(disk, preferred_group)?;
                inode.block[13] = b;
                inode.blocks = inode.blocks.saturating_add(spb);
                created_dind = true;
                b
            };
            let mut created_l1 = false;
            let l1 = match self.read_indirect_ptr(disk, dind, i1)? {
                0 => match self.alloc_block(disk, preferred_group) {
                    Ok(b) => {
                        self.write_indirect_ptr(disk, dind, i1, b)?;
                        inode.blocks = inode.blocks.saturating_add(spb);
                        created_l1 = true;
                        b
                    }
                    Err(e) => {
                        if created_dind {
                            inode.block[13] = 0;
                            inode.blocks = inode.blocks.saturating_sub(spb);
                            let _ = self.free_block(disk, dind);
                        }
                        return Err(e);
                    }
                },
                b => b,
            };
            let existing = self.read_indirect_ptr(disk, l1, i2)?;
            if existing != 0 {
                return Ok(existing);
            }
            let data_blk = match self.alloc_block(disk, preferred_group) {
                Ok(b) => b,
                Err(e) => {
                    if created_l1 {
                        let _ = self.write_indirect_ptr(disk, dind, i1, 0);
                        inode.blocks = inode.blocks.saturating_sub(spb);
                        let _ = self.free_block(disk, l1);
                    }
                    if created_dind {
                        inode.block[13] = 0;
                        inode.blocks = inode.blocks.saturating_sub(spb);
                        let _ = self.free_block(disk, dind);
                    }
                    return Err(e);
                }
            };
            self.write_indirect_ptr(disk, l1, i2, data_blk)?;
            inode.blocks = inode.blocks.saturating_add(spb);
            return Ok(data_blk);
        }
        Err(-27) // EFBIG
    }

    fn free_indirect_range(
        &mut self,
        disk: &mut impl ReadAt,
        ind_blk: u32,
        start_idx: u32,
        level: u8,
        inode_blocks: &mut u32,
    ) -> Result<bool> {
        let sb = self.sb.ok_or(EIO)?;
        let spb = self.sectors_per_block()?;
        let p = sb.ptrs_per_block();
        let mut buf = [0u8; MAX_BLOCK_SIZE];
        self.read_block(disk, ind_blk, &mut buf)?;
        let mut dirty = false;
        let mut any_left = false;
        for idx in 0..p {
            let off = (idx as usize) * 4;
            let ptr = u32::from_le_bytes(buf[off..off + 4].try_into().unwrap());
            if ptr == 0 {
                continue;
            }
            if idx < start_idx {
                any_left = true;
                continue;
            }
            if level == 1 {
                self.free_block(disk, ptr)?;
                *inode_blocks = inode_blocks.saturating_sub(spb);
                buf[off..off + 4].fill(0);
                dirty = true;
            } else {
                let empty = self.free_indirect_range(disk, ptr, 0, level - 1, inode_blocks)?;
                if empty {
                    self.free_block(disk, ptr)?;
                    *inode_blocks = inode_blocks.saturating_sub(spb);
                    buf[off..off + 4].fill(0);
                    dirty = true;
                } else {
                    any_left = true;
                }
            }
        }
        if !any_left {
            return Ok(true);
        }
        if dirty {
            self.write_block(disk, ind_blk, &buf)?;
        }
        Ok(false)
    }

    // 保留块数向上取整，因为新文件末尾可能仍引用一块的前缀。
    // 块指针按文件系统块计数，inode 占用量则按扇区计数，释放时要换算单位。
    pub(super) fn truncate_inode_blocks(
        &mut self,
        disk: &mut impl ReadAt,
        inode: &mut RawInode,
        new_size: u64,
    ) -> Result<()> {
        let sb = self.sb.ok_or(EIO)?;
        let spb = self.sectors_per_block()?;
        let bsz = u64::from(sb.block_size);
        let p = sb.ptrs_per_block();
        let keep_blocks = new_size.div_ceil(bsz);
        let keep = u32::try_from(keep_blocks).unwrap_or(u32::MAX);

        // Zero tail bytes in the last retained partial block when shrinking.
        if new_size < inode.size && !new_size.is_multiple_of(bsz) {
            let last_lbn = (new_size / bsz) as u32;
            let tail_start = (new_size % bsz) as usize;
            let phys = self.map_block(disk, inode, last_lbn)?;
            if phys != 0 {
                let mut buf = [0u8; MAX_BLOCK_SIZE];
                self.read_block(disk, phys, &mut buf)?;
                buf[tail_start..sb.block_size as usize].fill(0);
                self.write_block(disk, phys, &buf)?;
            }
        }

        // Direct blocks 0..12
        for slot in (keep as usize).min(12)..12 {
            let blk = inode.block[slot];
            if blk != 0 {
                inode.block[slot] = 0;
                self.free_block(disk, blk)?;
                inode.blocks = inode.blocks.saturating_sub(spb);
            }
        }

        // Single indirect block (12..12+p)
        if inode.block[12] != 0 {
            let start = keep.saturating_sub(12);
            if start < p {
                let ind = inode.block[12];
                let empty = self.free_indirect_range(disk, ind, start, 1, &mut inode.blocks)?;
                if empty {
                    inode.block[12] = 0;
                    self.free_block(disk, ind)?;
                    inode.blocks = inode.blocks.saturating_sub(spb);
                }
            }
        }

        // Double indirect block (12+p .. 12+p+p^2)
        let p2 = p.saturating_mul(p);
        if inode.block[13] != 0 {
            let dstart = keep.saturating_sub(12 + p);
            if dstart < p2 {
                let dind = inode.block[13];
                let i1 = dstart / p;
                let i2 = dstart % p;
                let mut buf = [0u8; MAX_BLOCK_SIZE];
                self.read_block(disk, dind, &mut buf)?;
                let mut dirty = false;
                let mut any_left = false;
                for idx in 0..p {
                    let off = (idx as usize) * 4;
                    let l1 = u32::from_le_bytes(buf[off..off + 4].try_into().unwrap());
                    if l1 == 0 {
                        continue;
                    }
                    if idx < i1 {
                        any_left = true;
                        continue;
                    }
                    let sub_start = if idx == i1 { i2 } else { 0 };
                    let empty =
                        self.free_indirect_range(disk, l1, sub_start, 1, &mut inode.blocks)?;
                    if empty {
                        self.free_block(disk, l1)?;
                        inode.blocks = inode.blocks.saturating_sub(spb);
                        buf[off..off + 4].fill(0);
                        dirty = true;
                    } else {
                        any_left = true;
                    }
                }
                if !any_left {
                    inode.block[13] = 0;
                    self.free_block(disk, dind)?;
                    inode.blocks = inode.blocks.saturating_sub(spb);
                } else if dirty {
                    self.write_block(disk, dind, &buf)?;
                }
            }
        }

        // Triple indirect block (if any)
        if inode.block[14] != 0 && keep <= 12 + p + p2 {
            let tind = inode.block[14];
            let empty = self.free_indirect_range(disk, tind, 0, 3, &mut inode.blocks)?;
            if empty {
                inode.block[14] = 0;
                self.free_block(disk, tind)?;
                inode.blocks = inode.blocks.saturating_sub(spb);
            }
        }

        inode.size = new_size;
        Ok(())
    }

    pub(super) fn insert_dir_entry(
        &mut self,
        disk: &mut impl ReadAt,
        dir_ino: u32,
        child_ino: u32,
        name: &[u8],
        file_type: u8,
        now: i64,
    ) -> Result<()> {
        if name.is_empty() || name.len() > 255 {
            return Err(EINVAL);
        }
        let sb = self.sb.ok_or(EIO)?;
        let bsz = sb.block_size as usize;
        let need = dir_entry_min_len(name.len());
        let ft = if sb.has_filetype() { file_type } else { 0 };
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
            while pos + 8 <= bsz {
                let entry_ino = u32::from_le_bytes(buf[pos..pos + 4].try_into().unwrap());
                let rec_len = usize::from(u16::from_le_bytes([buf[pos + 4], buf[pos + 5]]));
                let name_len = usize::from(buf[pos + 6]);
                if rec_len < 8 || rec_len % 4 != 0 || pos + rec_len > bsz {
                    return Err(EIO);
                }
                if entry_ino == 0 && rec_len >= need {
                    // Reuse deleted slot directly.
                    buf[pos..pos + 4].copy_from_slice(&child_ino.to_le_bytes());
                    buf[pos + 4..pos + 6].copy_from_slice(&(rec_len as u16).to_le_bytes());
                    buf[pos + 6] = name.len() as u8;
                    buf[pos + 7] = ft;
                    buf[pos + 8..pos + 8 + name.len()].copy_from_slice(name);
                    self.write_block(disk, phys, &buf)?;
                    dir.flags &= !EXT2_INDEX_FL;
                    dir.mtime = now;
                    dir.ctime = now;
                    self.write_inode(disk, dir_ino, &dir, false)?;
                    return Ok(());
                }
                if entry_ino != 0 {
                    let used = dir_entry_min_len(name_len);
                    let slack = rec_len.saturating_sub(used);
                    if slack >= need {
                        buf[pos + 4..pos + 6].copy_from_slice(&(used as u16).to_le_bytes());
                        let new_pos = pos + used;
                        buf[new_pos..new_pos + 4].copy_from_slice(&child_ino.to_le_bytes());
                        buf[new_pos + 4..new_pos + 6]
                            .copy_from_slice(&(slack as u16).to_le_bytes());
                        buf[new_pos + 6] = name.len() as u8;
                        buf[new_pos + 7] = ft;
                        buf[new_pos + 8..new_pos + 8 + name.len()].copy_from_slice(name);
                        self.write_block(disk, phys, &buf)?;
                        dir.flags &= !EXT2_INDEX_FL;
                        dir.mtime = now;
                        dir.ctime = now;
                        self.write_inode(disk, dir_ino, &dir, false)?;
                        return Ok(());
                    }
                }
                pos += rec_len;
            }
        }

        // Allocate a brand-new directory block.
        let group = self.inode_group(dir_ino)?;
        let phys = self.ensure_block(disk, &mut dir, group, blocks)?;
        buf[..bsz].fill(0);
        buf[0..4].copy_from_slice(&child_ino.to_le_bytes());
        buf[4..6].copy_from_slice(&(bsz as u16).to_le_bytes());
        buf[6] = name.len() as u8;
        buf[7] = ft;
        buf[8..8 + name.len()].copy_from_slice(name);
        self.write_block(disk, phys, &buf)?;
        dir.size = u64::from(blocks + 1) * u64::from(sb.block_size);
        dir.flags &= !EXT2_INDEX_FL;
        dir.mtime = now;
        dir.ctime = now;
        self.write_inode(disk, dir_ino, &dir, false)?;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn create_file(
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
        let parent_ino = to_ext2_ino(parent_vfs)?;
        let group = self.inode_group(parent_ino)?;
        let file_mode = 0o100000 | (mode & 0o7777);
        let child_ino = self.alloc_inode(disk, group, false, file_mode, uid, gid, 0, now)?;
        let mut child = self.read_inode(disk, child_ino)?;
        child.links_count = 1;
        self.write_inode(disk, child_ino, &child, false)?;
        if let Err(err) = self.insert_dir_entry(disk, parent_ino, child_ino, name, FT_REG_FILE, now)
        {
            let _ = self.free_inode(disk, child_ino, now);
            return Err(err);
        }
        to_vfs_inode(child_ino)
    }

    pub(crate) fn write_file(
        &mut self,
        disk: &mut impl ReadAt,
        vfs_inode: u32,
        offset: u64,
        data: &[u8],
        now: i64,
    ) -> Result<usize> {
        let result = self.write_file_data(disk, vfs_inode, offset, data, now);
        if let Some(cache) = self.cache {
            match result {
                Ok(n) => cache.write(vfs_inode, offset, &data[..n]),
                // A failed sector write can leave part of the old page changed.
                Err(_) => cache.truncate(vfs_inode, 0),
            }
        }
        result
    }

    fn write_file_data(
        &mut self,
        disk: &mut impl ReadAt,
        vfs_inode: u32,
        offset: u64,
        data: &[u8],
        now: i64,
    ) -> Result<usize> {
        self.require_writable(disk)?;
        let sb = self.sb.ok_or(EIO)?;
        let ino = to_ext2_ino(vfs_inode)?;
        let mut raw = self.read_inode(disk, ino)?;
        if raw.mode & 0o170000 != 0o100000 {
            return Err(EINVAL);
        }
        if data.is_empty() {
            return Ok(0);
        }
        let bsz = u64::from(sb.block_size);
        let group = self.inode_group(ino)?;
        let mut done = 0usize;
        while done < data.len() {
            let pos = offset.checked_add(done as u64).ok_or(-27isize)?;
            let lbn = u32::try_from(pos / bsz).map_err(|_| -27isize)?;
            let within = (pos % bsz) as usize;
            let count = (sb.block_size as usize - within).min(data.len() - done);
            let phys = match self.ensure_block(disk, &mut raw, group, lbn) {
                Ok(b) => b,
                Err(e) => {
                    if done > 0 {
                        let new_end = offset + done as u64;
                        if new_end > raw.size {
                            raw.size = new_end;
                        }
                        raw.mtime = now;
                        raw.ctime = now;
                        let _ = self.write_inode(disk, ino, &raw, false);
                        return Ok(done);
                    }
                    return Err(e);
                }
            };
            let disk_off = u64::from(phys) * bsz + within as u64;
            self.write_bytes(disk, disk_off, &data[done..done + count])?;
            done += count;
        }
        let end_pos = offset + done as u64;
        if end_pos > raw.size {
            raw.size = end_pos;
        }
        raw.mtime = now;
        raw.ctime = now;
        self.write_inode(disk, ino, &raw, false)?;
        Ok(done)
    }

    pub(crate) fn truncate(
        &mut self,
        disk: &mut impl ReadAt,
        vfs_inode: u32,
        new_size: u64,
        now: i64,
    ) -> Result<()> {
        self.require_writable(disk)?;
        let ino = to_ext2_ino(vfs_inode)?;
        let mut raw = self.read_inode(disk, ino)?;
        if raw.mode & 0o170000 != 0o100000 {
            return Err(EINVAL);
        }
        if new_size < raw.size {
            if let Some(cache) = self.cache {
                cache.truncate(vfs_inode, new_size);
            }
            self.truncate_inode_blocks(disk, &mut raw, new_size)?;
        } else {
            raw.size = new_size;
        }
        raw.mtime = now;
        raw.ctime = now;
        self.write_inode(disk, ino, &raw, false)?;
        Ok(())
    }

    // 先写出可写卷的超级块变化，再请求块设备冲刷。只把数据交给设备
    // 不能说明最后一轮块分配统计也已经提交。
    pub(crate) fn sync(&self, disk: &mut impl ReadAt, now: Option<i64>) -> Result<()> {
        if self.writable && disk.can_write() {
            self.flush_superblock(disk, now)?;
            disk.flush().map_err(|_| EIO)?;
        }
        Ok(())
    }
}
