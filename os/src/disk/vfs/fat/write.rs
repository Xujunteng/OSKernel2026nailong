// SPDX-License-Identifier: GPL-3.0-only
//! Write-through FAT32 metadata and data for an explicitly writable mount.
use super::super::{EISDIR, EROFS};
use super::{
    EINVAL, EIO, ENOENT, ENTRY, FIRST, Mount, Node, ReadAt, Result, SECTOR, Volume, le16, le32,
    short_name,
};

const EACCES: isize = -13;
const EFBIG: isize = -27;
const ENOSPC: isize = -28;

const MASK: u32 = 0x0fff_ffff;
const END: u32 = MASK;
const SECTOR_BYTES: usize = SECTOR as usize;

enum DirectorySlot {
    Available { key: u64, end: Option<u64> },
    Full { tail: u32 },
}

impl Volume {
    pub(super) fn count_free(self, disk: &mut impl ReadAt) -> Result<u32> {
        let mut free = 0;
        let mut buffer = [0; SECTOR_BYTES];
        let mut entries = u64::from(self.count) + 2;
        let mut offset = self.fat;
        while entries != 0 {
            self.read(disk, offset, &mut buffer)?;
            let n = entries.min(SECTOR / 4) as usize;
            let first = if offset == self.fat { 2 } else { 0 };
            free += buffer.as_chunks::<4>().0[first..n]
                .iter()
                .filter(|word| u32::from_le_bytes(**word) & MASK == 0)
                .count() as u32;
            entries -= n as u64;
            offset += SECTOR;
        }
        Ok(free)
    }

    fn write_bytes(self, disk: &mut impl ReadAt, mut offset: u64, mut data: &[u8]) -> Result<()> {
        if offset
            .checked_add(data.len() as u64)
            .is_none_or(|end| end > self.partition.bytes)
        {
            return Err(EIO);
        }
        let mut scratch = [0; SECTOR_BYTES];
        while !data.is_empty() {
            let base = offset / SECTOR * SECTOR;
            let start = (offset - base) as usize;
            let count = (SECTOR_BYTES - start).min(data.len());
            let bytes = if count == SECTOR_BYTES {
                data[..count].try_into().unwrap()
            } else {
                self.read(disk, base, &mut scratch)?;
                scratch[start..start + count].copy_from_slice(&data[..count]);
                &scratch
            };
            disk.write_sector((self.partition.offset + base) / SECTOR, bytes)
                .map_err(|_| EIO)?;
            offset += count as u64;
            data = &data[count..];
        }
        Ok(())
    }

    fn fat_cell(self, disk: &mut impl ReadAt, cluster: u32) -> Result<u32> {
        let mut entry = [0; 4];
        self.read(disk, self.fat + u64::from(cluster) * 4, &mut entry)?;
        Ok(u32::from_le_bytes(entry))
    }

    fn set_cell(self, disk: &mut impl ReadAt, cluster: u32, value: u32) -> Result<()> {
        self.cluster_offset(cluster)?;
        let old = self.fat_cell(disk, cluster)?;
        let bytes = ((old & !MASK) | value).to_le_bytes();
        for copy in 0..self.write_copies {
            self.write_bytes(
                disk,
                self.fat + copy * self.fat_bytes + u64::from(cluster) * 4,
                &bytes,
            )?;
        }
        Ok(())
    }

    fn zero(self, disk: &mut impl ReadAt, mut offset: u64, mut size: u64) -> Result<()> {
        let zeros = [0; SECTOR_BYTES];
        while size != 0 {
            let count = size.min(SECTOR);
            self.write_bytes(disk, offset, &zeros[..count as usize])?;
            offset += count;
            size -= count;
        }
        Ok(())
    }

    fn cluster_at(self, disk: &mut impl ReadAt, mut cluster: u32, index: u64) -> Result<u32> {
        if index >= u64::from(self.count) {
            return Err(EIO);
        }
        self.cluster_offset(cluster)?;
        for _ in 0..index {
            cluster = self.next(disk, cluster)?.ok_or(EIO)?;
        }
        Ok(cluster)
    }

    fn write_range(
        self,
        disk: &mut impl ReadAt,
        node: Node,
        offset: u64,
        mut bytes: &[u8],
    ) -> Result<()> {
        let mut cluster = self.cluster_at(disk, node.cluster, offset / self.cluster_bytes)?;
        let mut position = offset % self.cluster_bytes;
        while !bytes.is_empty() {
            let count = bytes.len().min((self.cluster_bytes - position) as usize);
            self.write_bytes(
                disk,
                self.cluster_offset(cluster)? + position,
                &bytes[..count],
            )?;
            bytes = &bytes[count..];
            if !bytes.is_empty() {
                cluster = self.next(disk, cluster)?.ok_or(EIO)?;
                position = 0;
            }
        }
        Ok(())
    }

    fn update_entry(self, disk: &mut impl ReadAt, node: Node) -> Result<()> {
        let mut entry = [0; ENTRY];
        self.read(disk, node.key, &mut entry)?;
        entry[11] |= 0x20; // archive
        let high = (le16(&entry, 20) & 0xf000) | (node.cluster >> 16) as u16;
        entry[20..22].copy_from_slice(&high.to_le_bytes());
        node.modified.write(&mut entry);
        entry[26..28].copy_from_slice(&(node.cluster as u16).to_le_bytes());
        entry[28..32].copy_from_slice(&node.size.to_le_bytes());
        self.write_bytes(disk, node.key, &entry)
    }

    fn open_slot(self, disk: &mut impl ReadAt, mut cluster: u32) -> Result<DirectorySlot> {
        let mut sector = [0; SECTOR_BYTES];
        for _ in 0..self.count {
            let base = self.cluster_offset(cluster)?;
            for offset in (0..self.cluster_bytes).step_by(SECTOR_BYTES) {
                let start = base + offset;
                self.read(disk, start, &mut sector)?;
                for (index, entry) in sector.as_chunks::<ENTRY>().0.iter().enumerate() {
                    let key = start + (index * ENTRY) as u64;
                    match entry[0] {
                        0xe5 => return Ok(DirectorySlot::Available { key, end: None }),
                        0 => {
                            let after = key + ENTRY as u64;
                            let end = if after < base + self.cluster_bytes {
                                Some(after)
                            } else {
                                self.next(disk, cluster)?
                                    .map(|next| self.cluster_offset(next))
                                    .transpose()?
                            };
                            return Ok(DirectorySlot::Available { key, end });
                        }
                        _ => {}
                    }
                }
            }
            let Some(next) = self.next(disk, cluster)? else {
                return Ok(DirectorySlot::Full { tail: cluster });
            };
            cluster = next;
        }
        Err(EIO)
    }

    fn update_fsinfo(self, disk: &mut impl ReadAt, free: u32, next: u32) -> Result<()> {
        let mut sector = [0; SECTOR_BYTES];
        let reserved = self.reserved;
        if self.fsinfo == 0 || self.fsinfo >= reserved {
            return Ok(());
        }
        for info in [self.fsinfo, self.backup_boot + self.fsinfo] {
            if info >= reserved || (info != self.fsinfo && self.backup_boot == 0) {
                continue;
            }
            self.read(disk, info * SECTOR, &mut sector)?;
            if le32(&sector, 0) != 0x4161_5252
                || le32(&sector, 484) != 0x6141_7272
                || le32(&sector, 508) != 0xaa55_0000
            {
                continue;
            }
            sector[488..492].copy_from_slice(&free.to_le_bytes());
            sector[492..496].copy_from_slice(&next.to_le_bytes());
            self.write_bytes(disk, info * SECTOR, &sector)?;
        }
        Ok(())
    }
}

fn short_entry(name: &[u8]) -> Result<[u8; ENTRY]> {
    let (base, extension) = match name.iter().position(|&byte| byte == b'.') {
        Some(dot) => (&name[..dot], &name[dot + 1..]),
        None => (name, &[][..]),
    };
    if base.is_empty()
        || base.len() > 8
        || extension.len() > 3
        || name.last() == Some(&b'.')
        || !base
            .iter()
            .chain(extension)
            .all(|&byte| byte.is_ascii_alphanumeric() || b"!#$%&'()-@^_`{}~".contains(&byte))
    {
        return Err(EINVAL);
    }
    let mut entry = [0; ENTRY];
    entry[..11].fill(b' ');
    for (part, start, lower) in [(base, 0, 8), (extension, 8, 16)] {
        for (dst, &src) in entry[start..].iter_mut().zip(part) {
            *dst = src.to_ascii_uppercase();
        }
        if part.iter().all(|byte| !byte.is_ascii_uppercase()) {
            entry[12] |= lower;
        }
    }
    entry[11] = 0x20;
    Ok(entry)
}

impl Mount {
    pub(in super::super) fn writable(&self) -> bool {
        self.free_clusters.is_some()
    }

    pub(in super::super) fn flush(&self, disk: &mut impl ReadAt) -> Result<()> {
        if self.writable() {
            disk.flush().map_err(|_| EIO)?;
        }
        Ok(())
    }

    pub(in super::super) fn create(
        &mut self,
        disk: &mut impl ReadAt,
        parent: u32,
        name: &[u8],
    ) -> Result<u32> {
        if !self.writable() {
            return Err(EROFS);
        }
        if self.used == self.nodes.len() {
            return Err(-23); // ENFILE
        }
        let volume = self.volume.ok_or(ENOENT)?;
        let dir = self.node(parent)?;
        let entry = short_entry(name)?;
        let result = (|| {
            let key = match volume.open_slot(disk, dir.cluster)? {
                DirectorySlot::Available { key, end } => {
                    if let Some(end) = end {
                        volume.write_bytes(disk, end, &[0])?;
                    }
                    key
                }
                DirectorySlot::Full { tail } => {
                    let free = self.free_clusters.ok_or(EROFS)?;
                    if free == 0 {
                        return Err(ENOSPC);
                    }
                    let cluster = self.allocate_zeroed_cluster(disk, volume)?;
                    // An appended directory cluster starts with a zero end marker.
                    volume.set_cell(disk, tail, cluster)?;
                    volume.update_fsinfo(disk, free - 1, self.next_free)?;
                    self.free_clusters = Some(free - 1);
                    volume.cluster_offset(cluster)?
                }
            };
            volume.write_bytes(disk, key, &entry)?;
            Ok(key)
        })();
        let key = self.check_io(result)?;
        let mut node = Node { key, ..Node::EMPTY };
        node.short_len = short_name(&entry, &mut node.short);
        node.name_len = node.short_len;
        node.name[..node.name_len].copy_from_slice(&node.short[..node.short_len]);
        self.remember(node, parent)
    }

    fn check_io<T>(&mut self, result: Result<T>) -> Result<T> {
        if matches!(result, Err(EIO)) {
            self.failed = true;
        }
        result
    }

    fn allocate_zeroed_cluster(&mut self, disk: &mut impl ReadAt, volume: Volume) -> Result<u32> {
        let start = self.next_free;
        let mut cluster = start;
        loop {
            if volume.fat_cell(disk, cluster)? & MASK == 0 {
                volume.zero(disk, volume.cluster_offset(cluster)?, volume.cluster_bytes)?;
                volume.set_cell(disk, cluster, END)?;
                self.next_free = if cluster == volume.count + 1 {
                    2
                } else {
                    cluster + 1
                };
                return Ok(cluster);
            }
            cluster = if cluster == volume.count + 1 {
                2
            } else {
                cluster + 1
            };
            if cluster == start {
                return Err(EIO);
            }
        }
    }

    fn change_size(
        &mut self,
        disk: &mut impl ReadAt,
        volume: Volume,
        node: &mut Node,
        size: u32,
    ) -> Result<()> {
        let old = u64::from(node.size).div_ceil(volume.cluster_bytes);
        let new = u64::from(size).div_ceil(volume.cluster_bytes);
        let free = self.free_clusters.ok_or(EROFS)?;
        if new.saturating_sub(old) > u64::from(free) {
            return Err(ENOSPC);
        }
        if size > node.size {
            let mut tail = if old == 0 {
                0
            } else {
                volume.cluster_at(disk, node.cluster, old - 1)?
            };
            if tail != 0 {
                if volume.next(disk, tail)?.is_some() {
                    return Err(EIO);
                }
                let position = u64::from(node.size) % volume.cluster_bytes;
                if position != 0 {
                    let zeros = u64::from(size - node.size).min(volume.cluster_bytes - position);
                    volume.zero(disk, volume.cluster_offset(tail)? + position, zeros)?;
                }
            }
            for _ in old..new {
                let cluster = self.allocate_zeroed_cluster(disk, volume)?;
                if tail == 0 {
                    node.cluster = cluster;
                } else {
                    volume.set_cell(disk, tail, cluster)?;
                }
                tail = cluster;
            }
        } else if new < old {
            let old_head = node.cluster;
            if new == 0 {
                node.cluster = 0;
            }
            node.size = size;
            // Publish the smaller size before disconnecting/freeing its clusters.
            volume.update_entry(disk, *node)?;
            let mut cluster = if new == 0 {
                Some(old_head)
            } else {
                let tail = volume.cluster_at(disk, node.cluster, new - 1)?;
                let first = volume.next(disk, tail)?;
                volume.set_cell(disk, tail, END)?;
                first
            };
            for _ in new..old {
                let current = cluster.ok_or(EIO)?;
                cluster = volume.next(disk, current)?;
                volume.set_cell(disk, current, 0)?;
                self.next_free = self.next_free.min(current);
            }
            if cluster.is_some() {
                return Err(EIO);
            }
        }
        if new != old {
            let free = (u64::from(free) + old - new) as u32;
            volume.update_fsinfo(disk, free, self.next_free)?;
            self.free_clusters = Some(free);
        }
        node.size = size;
        Ok(())
    }

    pub(in super::super) fn resize(
        &mut self,
        disk: &mut impl ReadAt,
        inode: u32,
        size: u64,
        now: Option<i64>,
    ) -> Result<()> {
        let size = size.try_into().map_err(|_| EFBIG)?;
        self.modify(disk, inode, size, None, now)
    }

    pub(in super::super) fn write(
        &mut self,
        disk: &mut impl ReadAt,
        inode: u32,
        offset: u64,
        data: &[u8],
        now: Option<i64>,
    ) -> Result<usize> {
        let end = offset.checked_add(data.len() as u64).ok_or(EFBIG)?;
        let size = end
            .max(u64::from(self.node(inode)?.size))
            .try_into()
            .map_err(|_| EFBIG)?;
        self.modify(disk, inode, size, Some((offset, data)), now)?;
        Ok(data.len())
    }

    fn modify(
        &mut self,
        disk: &mut impl ReadAt,
        inode: u32,
        size: u32,
        write: Option<(u64, &[u8])>,
        now: Option<i64>,
    ) -> Result<()> {
        if !self.writable() {
            return Err(EROFS);
        }
        let volume = self.volume.ok_or(ENOENT)?;
        let mut node = self.node(inode)?;
        if node.directory {
            return Err(EISDIR);
        }
        if node.read_only {
            return Err(EACCES);
        }
        let result = (|| {
            self.change_size(disk, volume, &mut node, size)?;
            if let Some((offset, data)) = write {
                volume.write_range(disk, node, offset, data)?;
            }
            if let Some(modified) = now.and_then(super::time::Modified::from_seconds) {
                node.modified = modified;
            }
            volume.update_entry(disk, node)
        })();
        self.check_io(result)?;
        self.nodes[(inode - FIRST) as usize] = node;
        Ok(())
    }
}
