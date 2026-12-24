// SPDX-License-Identifier: GPL-3.0-only
//! Write-through FAT32 metadata and data for an explicitly writable mount.
use super::super::{EEXIST, EISDIR, ENAMETOOLONG, ENOTDIR, ENOTEMPTY, EROFS};
use super::{
    EINVAL, EIO, ENOENT, ENTRY, FIRST, Mount, Node, ReadAt, Result, SECTOR, Volume, le16, le32,
    short_name,
};

const EACCES: isize = -13;
const EFBIG: isize = -27;
const ENOSPC: isize = -28;
const MAX_LFN_ENTRIES: usize = 20;
const LFN_OFFSETS: [usize; 13] = [1, 3, 5, 7, 9, 14, 16, 18, 20, 22, 24, 28, 30];

fn lfn_checksum(short_11: &[u8]) -> u8 {
    short_11
        .iter()
        .fold(0u8, |sum, &b| sum.rotate_right(1).wrapping_add(b))
}

fn is_valid_short_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b"!#$%&'()-@^_`{}~".contains(&b)
}

fn is_valid_lfn_char(ch: char) -> bool {
    let code = ch as u32;
    code >= 0x20 && !matches!(ch, '"' | '*' | '/' | ':' | '<' | '>' | '?' | '\\' | '|')
}

struct EncodedEntries {
    entries: [[u8; ENTRY]; MAX_LFN_ENTRIES + 1],
    count: usize,
}

impl EncodedEntries {
    fn short_entry(&self) -> &[u8; ENTRY] {
        &self.entries[self.count - 1]
    }
}

fn build_dir_entries(
    volume: Volume,
    disk: &mut impl ReadAt,
    dir_cluster: u32,
    name: &[u8],
    attr: u8,
) -> Result<EncodedEntries> {
    if name.is_empty() || matches!(name, b"." | b"..") {
        return Err(EINVAL);
    }
    if let Ok(mut short) = short_entry(name) {
        short[11] = attr;
        let mut out = EncodedEntries {
            entries: [[0; ENTRY]; MAX_LFN_ENTRIES + 1],
            count: 1,
        };
        out.entries[0] = short;
        return Ok(out);
    }
    let text = core::str::from_utf8(name).map_err(|_| EINVAL)?;
    if text.ends_with('.') || text.ends_with(' ') || !text.chars().all(is_valid_lfn_char) {
        return Err(EINVAL);
    }
    let mut units = [0u16; 255];
    let mut ulen = 0usize;
    for unit in text.encode_utf16() {
        if ulen == units.len() {
            return Err(ENAMETOOLONG);
        }
        units[ulen] = unit;
        ulen += 1;
    }
    if ulen == 0 {
        return Err(EINVAL);
    }
    // Generate a unique 8.3 numeric-tail alias for this directory.
    let trimmed = text.trim_start_matches(['.', ' ']);
    let (raw_base, raw_ext) = match trimmed.rfind('.') {
        Some(dot) if dot > 0 => (&trimmed[..dot], &trimmed[dot + 1..]),
        _ => (trimmed, ""),
    };
    let mut clean_base = [0u8; 8];
    let mut base_len = 0usize;
    for b in raw_base.bytes() {
        if b == b' ' || b == b'.' {
            continue;
        }
        let c = if is_valid_short_char(b) {
            b.to_ascii_uppercase()
        } else {
            b'_'
        };
        if base_len < 6 {
            clean_base[base_len] = c;
            base_len += 1;
        }
    }
    if base_len == 0 {
        clean_base[0] = b'_';
        base_len = 1;
    }
    let mut clean_ext = [b' '; 3];
    let mut ext_len = 0usize;
    for b in raw_ext.bytes() {
        if b == b' ' || b == b'.' {
            continue;
        }
        let c = if is_valid_short_char(b) {
            b.to_ascii_uppercase()
        } else {
            b'_'
        };
        if ext_len < 3 {
            clean_ext[ext_len] = c;
            ext_len += 1;
        }
    }
    let mut short = [0u8; ENTRY];
    let mut found_alias = false;
    for seq in 1u32..=999_999 {
        let mut tail_buf = [0u8; 8];
        let mut t = seq;
        let mut tlen = 0usize;
        while t > 0 {
            tail_buf[tlen] = b'0' + (t % 10) as u8;
            t /= 10;
            tlen += 1;
        }
        tail_buf[..tlen].reverse();
        let prefix = base_len.min(8 - 1 - tlen);
        short.fill(0);
        short[..11].fill(b' ');
        short[..prefix].copy_from_slice(&clean_base[..prefix]);
        short[prefix] = b'~';
        short[prefix + 1..prefix + 1 + tlen].copy_from_slice(&tail_buf[..tlen]);
        short[8..11].copy_from_slice(&clean_ext);
        let mut alias_text = [0u8; 12];
        let alias_len = short_name(&short, &mut alias_text);
        let mut collision = false;
        volume.directory(disk, dir_cluster, |existing| {
            if existing
                .short()
                .eq_ignore_ascii_case(&alias_text[..alias_len])
            {
                collision = true;
                return Ok(false);
            }
            Ok(true)
        })?;
        if !collision {
            found_alias = true;
            break;
        }
    }
    if !found_alias {
        return Err(ENOSPC);
    }
    short[11] = attr;
    let checksum = lfn_checksum(&short[..11]);
    let lfn_count = ulen.div_ceil(13);
    let mut out = EncodedEntries {
        entries: [[0; ENTRY]; MAX_LFN_ENTRIES + 1],
        count: lfn_count + 1,
    };
    for idx in 0..lfn_count {
        let seq = lfn_count - idx;
        let mut rec = [0u8; ENTRY];
        rec[0] = (seq as u8) | if idx == 0 { 0x40 } else { 0 };
        rec[11] = 0x0f;
        rec[13] = checksum;
        let start = (seq - 1) * 13;
        for (k, &off) in LFN_OFFSETS.iter().enumerate() {
            let pos = start + k;
            let unit = if pos < ulen {
                units[pos]
            } else if pos == ulen {
                0x0000
            } else {
                0xffff
            };
            rec[off..off + 2].copy_from_slice(&unit.to_le_bytes());
        }
        out.entries[idx] = rec;
    }
    out.entries[lfn_count] = short;
    Ok(out)
}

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

    // 目录项给出的首簇与文件内的逻辑簇序号属于两套坐标。每前进一步都要
    // 沿 FAT 链取后继，不能把逻辑序号直接加到物理簇号上。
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

    fn node_cluster_at(self, disk: &mut impl ReadAt, node: &mut Node, index: u64) -> Result<u32> {
        if index >= u64::from(self.count) {
            return Err(EIO);
        }
        let (start_cluster, steps) =
            if node.tail_cluster != 0 && index == u64::from(node.tail_index) {
                return Ok(node.tail_cluster);
            } else if node.cursor_cluster != 0 && index >= u64::from(node.cursor_index) {
                (node.cursor_cluster, index - u64::from(node.cursor_index))
            } else {
                (node.cluster, index)
            };
        let cluster = self.cluster_at(disk, start_cluster, steps)?;
        node.cursor_index = index as u32;
        node.cursor_cluster = cluster;
        Ok(cluster)
    }

    fn write_range(
        self,
        disk: &mut impl ReadAt,
        node: &mut Node,
        offset: u64,
        mut bytes: &[u8],
    ) -> Result<()> {
        let mut cluster_idx = offset / self.cluster_bytes;
        let mut cluster = self.node_cluster_at(disk, node, cluster_idx)?;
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
                cluster_idx += 1;
                node.cursor_index = cluster_idx as u32;
                node.cursor_cluster = cluster;
                position = 0;
            }
        }
        Ok(())
    }

    fn update_entry(self, disk: &mut impl ReadAt, node: Node) -> Result<()> {
        let mut entry = [0; ENTRY];
        self.read(disk, node.key, &mut entry)?;
        if node.directory {
            entry[11] |= 0x10;
        } else {
            entry[11] |= 0x20; // archive
        }
        if node.read_only {
            entry[11] |= 0x01;
        } else {
            entry[11] &= !0x01;
        }
        let high = (le16(&entry, 20) & 0xf000) | (node.cluster >> 16) as u16;
        entry[20..22].copy_from_slice(&high.to_le_bytes());
        node.modified.write(&mut entry);
        entry[26..28].copy_from_slice(&(node.cluster as u16).to_le_bytes());
        entry[28..32].copy_from_slice(&node.size.to_le_bytes());
        self.write_bytes(disk, node.key, &entry)
    }

    fn delete_entry(self, disk: &mut impl ReadAt, dir_cluster: u32, short_key: u64) -> Result<()> {
        let mut cluster = dir_cluster;
        let mut sector = [0u8; SECTOR_BYTES];
        let mut lfn_keys = [0u64; MAX_LFN_ENTRIES];
        let mut lfn_len = 0usize;
        let mut lfn_cksum = 0u8;
        for _ in 0..self.count {
            let base = self.cluster_offset(cluster)?;
            for offset in (0..self.cluster_bytes).step_by(SECTOR_BYTES) {
                let start = base + offset;
                self.read(disk, start, &mut sector)?;
                for (index, entry) in sector.as_chunks::<ENTRY>().0.iter().enumerate() {
                    let key = start + (index * ENTRY) as u64;
                    match (entry[0], entry[11]) {
                        (0, _) => return Err(ENOENT),
                        (0xe5, _) => lfn_len = 0,
                        (_, 0x0f) => {
                            if entry[0] & 0x40 != 0 {
                                lfn_len = 0;
                                lfn_cksum = entry[13];
                            }
                            if entry[13] == lfn_cksum && lfn_len < MAX_LFN_ENTRIES {
                                lfn_keys[lfn_len] = key;
                                lfn_len += 1;
                            } else {
                                lfn_len = 0;
                            }
                        }
                        _ => {
                            if key == short_key {
                                let cksum = lfn_checksum(&entry[..11]);
                                if lfn_len > 0 && cksum == lfn_cksum {
                                    for &k in &lfn_keys[..lfn_len] {
                                        self.write_bytes(disk, k, &[0xe5])?;
                                    }
                                }
                                self.write_bytes(disk, short_key, &[0xe5])?;
                                return Ok(());
                            }
                            lfn_len = 0;
                        }
                    }
                }
            }
            let Some(next) = self.next(disk, cluster)? else {
                break;
            };
            cluster = next;
        }
        Err(ENOENT)
    }

    fn is_dir_empty(self, disk: &mut impl ReadAt, dir_cluster: u32) -> Result<bool> {
        let mut empty = true;
        self.directory(disk, dir_cluster, |_| {
            empty = false;
            Ok(false)
        })?;
        Ok(empty)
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
            .all(|&byte| is_valid_short_char(byte))
    {
        return Err(EINVAL);
    }
    // Mixed case within base or extension requires an LFN entry to preserve exact case.
    for part in [base, extension] {
        let has_upper = part.iter().any(|b| b.is_ascii_uppercase());
        let has_lower = part.iter().any(|b| b.is_ascii_lowercase());
        if has_upper && has_lower {
            return Err(EINVAL);
        }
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

    fn write_encoded_entries(
        &mut self,
        disk: &mut impl ReadAt,
        volume: Volume,
        dir_cluster: u32,
        encoded: &EncodedEntries,
    ) -> Result<u64> {
        let need = encoded.count;
        if need == 1 {
            let key = match volume.open_slot(disk, dir_cluster)? {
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
                    volume.set_cell(disk, tail, cluster)?;
                    volume.update_fsinfo(disk, free - 1, self.next_free)?;
                    self.free_clusters = Some(free - 1);
                    volume.cluster_offset(cluster)?
                }
            };
            volume.write_bytes(disk, key, &encoded.entries[0])?;
            return Ok(key);
        }
        // Collect `need` consecutive free slots across the directory cluster chain.
        let mut keys = [0u64; MAX_LFN_ENTRIES + 1];
        let mut found = 0usize;
        let mut cluster = dir_cluster;
        let mut tail = dir_cluster;
        let mut sector = [0u8; SECTOR_BYTES];
        let mut hit_zero = false;
        'scan: for _ in 0..volume.count {
            tail = cluster;
            let base = volume.cluster_offset(cluster)?;
            for offset in (0..volume.cluster_bytes).step_by(SECTOR_BYTES) {
                let start = base + offset;
                volume.read(disk, start, &mut sector)?;
                for (index, entry) in sector.as_chunks::<ENTRY>().0.iter().enumerate() {
                    let key = start + (index * ENTRY) as u64;
                    if hit_zero || entry[0] == 0 || entry[0] == 0xe5 {
                        if entry[0] == 0 {
                            hit_zero = true;
                        }
                        keys[found] = key;
                        found += 1;
                        if found == need {
                            if hit_zero {
                                let after = key + ENTRY as u64;
                                let next_marker = if after < base + volume.cluster_bytes {
                                    Some(after)
                                } else {
                                    volume
                                        .next(disk, cluster)?
                                        .map(|n| volume.cluster_offset(n))
                                        .transpose()?
                                };
                                if let Some(end_key) = next_marker {
                                    volume.write_bytes(disk, end_key, &[0])?;
                                }
                            }
                            break 'scan;
                        }
                    } else {
                        found = 0;
                    }
                }
            }
            let Some(next) = volume.next(disk, cluster)? else {
                break;
            };
            cluster = next;
        }
        if found < need {
            let free = self.free_clusters.ok_or(EROFS)?;
            if free == 0 {
                return Err(ENOSPC);
            }
            let new_cluster = self.allocate_zeroed_cluster(disk, volume)?;
            volume.set_cell(disk, tail, new_cluster)?;
            volume.update_fsinfo(disk, free - 1, self.next_free)?;
            self.free_clusters = Some(free - 1);
            let base = volume.cluster_offset(new_cluster)?;
            let mut off = 0u64;
            while found < need {
                if off >= volume.cluster_bytes {
                    return Err(ENOSPC);
                }
                keys[found] = base + off;
                found += 1;
                off += ENTRY as u64;
            }
        }
        for (&key, entry) in keys[..need].iter().zip(&encoded.entries[..need]) {
            volume.write_bytes(disk, key, entry)?;
        }
        Ok(keys[need - 1])
    }

    // 空文件可没有首簇。非空链最多经过全卷的簇数，超过上界说明链有异常，
    // 不能继续把已经处理过的簇当作新的可回收空间。
    fn free_chain(&mut self, disk: &mut impl ReadAt, volume: Volume, head: u32) -> Result<()> {
        if head == 0 {
            return Ok(());
        }
        let mut freed = 0u32;
        let mut cluster = Some(head);
        while let Some(curr) = cluster {
            if freed >= volume.count {
                return Err(EIO);
            }
            cluster = volume.next(disk, curr)?;
            volume.set_cell(disk, curr, 0)?;
            self.next_free = self.next_free.min(curr);
            freed += 1;
        }
        if let Some(free) = self.free_clusters {
            let updated = free.saturating_add(freed);
            volume.update_fsinfo(disk, updated, self.next_free)?;
            self.free_clusters = Some(updated);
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
        let volume = self.volume.ok_or(ENOENT)?;
        let dir = self.node(parent)?;
        let encoded = build_dir_entries(volume, disk, dir.cluster, name, 0x20)?;
        let result = self.write_encoded_entries(disk, volume, dir.cluster, &encoded);
        let key = self.check_io(result)?;
        let mut node = Node { key, ..Node::EMPTY };
        node.short_len = short_name(encoded.short_entry(), &mut node.short);
        node.name_len = name.len().min(node.name.len());
        node.name[..node.name_len].copy_from_slice(&name[..node.name_len]);
        self.remember(node, parent)
    }

    pub(in super::super) fn mkdir(
        &mut self,
        disk: &mut impl ReadAt,
        parent: u32,
        name: &[u8],
        now: Option<i64>,
    ) -> Result<u32> {
        if !self.writable() {
            return Err(EROFS);
        }
        let volume = self.volume.ok_or(ENOENT)?;
        let dir = self.node(parent)?;
        if !dir.directory {
            return Err(ENOTDIR);
        }
        let mut encoded = build_dir_entries(volume, disk, dir.cluster, name, 0x10)?;
        let free = self.free_clusters.ok_or(EROFS)?;
        if free == 0 {
            return Err(ENOSPC);
        }
        let modified = now
            .and_then(super::time::Modified::from_seconds)
            .unwrap_or(super::time::Modified::UNSET);
        let result = (|| {
            let child_cluster = self.allocate_zeroed_cluster(disk, volume)?;
            self.free_clusters = Some(free - 1);
            volume.update_fsinfo(disk, free - 1, self.next_free)?;
            // Initialize '.' and '..' entries in the new directory cluster.
            let parent_dotdot = if parent == FIRST { 0 } else { dir.cluster };
            let mut dot = [0u8; ENTRY * 2];
            dot[0..11].copy_from_slice(b".          ");
            dot[11] = 0x10;
            dot[20..22].copy_from_slice(&((child_cluster >> 16) as u16).to_le_bytes());
            dot[26..28].copy_from_slice(&(child_cluster as u16).to_le_bytes());
            modified.write((&mut dot[0..ENTRY]).try_into().unwrap());
            dot[ENTRY..ENTRY + 11].copy_from_slice(b"..         ");
            dot[ENTRY + 11] = 0x10;
            dot[ENTRY + 20..ENTRY + 22]
                .copy_from_slice(&((parent_dotdot >> 16) as u16).to_le_bytes());
            dot[ENTRY + 26..ENTRY + 28].copy_from_slice(&(parent_dotdot as u16).to_le_bytes());
            modified.write((&mut dot[ENTRY..ENTRY * 2]).try_into().unwrap());
            volume.write_bytes(disk, volume.cluster_offset(child_cluster)?, &dot)?;
            let short = &mut encoded.entries[encoded.count - 1];
            short[20..22].copy_from_slice(&((child_cluster >> 16) as u16).to_le_bytes());
            short[26..28].copy_from_slice(&(child_cluster as u16).to_le_bytes());
            modified.write(short);
            let key = self.write_encoded_entries(disk, volume, dir.cluster, &encoded)?;
            Ok((key, child_cluster))
        })();
        let (key, child_cluster) = self.check_io(result)?;
        let mut node = Node {
            key,
            directory: true,
            cluster: child_cluster,
            modified,
            ..Node::EMPTY
        };
        node.short_len = short_name(encoded.short_entry(), &mut node.short);
        node.name_len = name.len().min(node.name.len());
        node.name[..node.name_len].copy_from_slice(&name[..node.name_len]);
        self.remember(node, parent)
    }

    pub(in super::super) fn unlink(
        &mut self,
        disk: &mut impl ReadAt,
        parent: u32,
        inode: u32,
        directory: bool,
        keep_clusters: bool,
    ) -> Result<()> {
        if !self.writable() {
            return Err(EROFS);
        }
        if inode == FIRST {
            return Err(super::super::EBUSY);
        }
        let volume = self.volume.ok_or(ENOENT)?;
        let dir = self.node(parent)?;
        let node = self.node(inode)?;
        if node.directory != directory {
            return Err(if directory { ENOTDIR } else { EISDIR });
        }
        if directory && !volume.is_dir_empty(disk, node.cluster)? {
            return Err(ENOTEMPTY);
        }
        let result = (|| {
            volume.delete_entry(disk, dir.cluster, node.key)?;
            if !keep_clusters {
                self.free_chain(disk, volume, node.cluster)?;
            }
            Ok(())
        })();
        self.check_io(result)?;
        if let Some(cache) = self.cache {
            cache.truncate(inode, 0);
        }
        if !keep_clusters {
            self.nodes[(inode - FIRST) as usize] = Node::EMPTY;
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub(in super::super) fn rename(
        &mut self,
        disk: &mut impl ReadAt,
        old_parent: u32,
        source_inode: u32,
        new_parent: u32,
        new_name: &[u8],
        target_inode: Option<u32>,
        noreplace: bool,
        now: Option<i64>,
    ) -> Result<()> {
        if !self.writable() {
            return Err(EROFS);
        }
        if source_inode == FIRST {
            return Err(super::super::EBUSY);
        }
        if let Some(target) = target_inode {
            if noreplace {
                return Err(EEXIST);
            }
            if target == source_inode {
                return Ok(());
            }
        }
        let volume = self.volume.ok_or(ENOENT)?;
        let old_dir = self.node(old_parent)?;
        let new_dir = self.node(new_parent)?;
        let mut src = self.node(source_inode)?;
        // Prevent moving a directory into its own subtree.
        if src.directory {
            let mut cursor = new_parent;
            while cursor != FIRST {
                if cursor == source_inode {
                    return Err(EINVAL);
                }
                cursor = self.node(cursor)?.parent;
            }
        }
        if let Some(target) = target_inode {
            let dst = self.node(target)?;
            if src.directory != dst.directory {
                return Err(if src.directory { ENOTDIR } else { EISDIR });
            }
            if dst.directory && !volume.is_dir_empty(disk, dst.cluster)? {
                return Err(ENOTEMPTY);
            }
        }
        let attr = (if src.directory { 0x10 } else { 0x20 }) | if src.read_only { 0x01 } else { 0 };
        let result = (|| {
            if let Some(target) = target_inode {
                let dst = self.node(target)?;
                volume.delete_entry(disk, new_dir.cluster, dst.key)?;
                self.free_chain(disk, volume, dst.cluster)?;
                if let Some(cache) = self.cache {
                    cache.truncate(target, 0);
                }
                self.nodes[(target - FIRST) as usize] = Node::EMPTY;
            }
            let mut encoded = build_dir_entries(volume, disk, new_dir.cluster, new_name, attr)?;
            let short = &mut encoded.entries[encoded.count - 1];
            short[20..22].copy_from_slice(&((src.cluster >> 16) as u16).to_le_bytes());
            short[26..28].copy_from_slice(&(src.cluster as u16).to_le_bytes());
            short[28..32].copy_from_slice(&src.size.to_le_bytes());
            if let Some(modified) = now.and_then(super::time::Modified::from_seconds) {
                src.modified = modified;
            }
            src.modified.write(short);
            let new_key = self.write_encoded_entries(disk, volume, new_dir.cluster, &encoded)?;
            volume.delete_entry(disk, old_dir.cluster, src.key)?;
            if src.directory && old_parent != new_parent {
                let parent_cluster = if new_parent == FIRST {
                    0
                } else {
                    new_dir.cluster
                };
                let mut dotdot = [0u8; ENTRY];
                let off = volume.cluster_offset(src.cluster)? + ENTRY as u64;
                volume.read(disk, off, &mut dotdot)?;
                dotdot[20..22].copy_from_slice(&((parent_cluster >> 16) as u16).to_le_bytes());
                dotdot[26..28].copy_from_slice(&(parent_cluster as u16).to_le_bytes());
                volume.write_bytes(disk, off, &dotdot)?;
            }
            src.key = new_key;
            src.parent = new_parent;
            src.short_len = short_name(encoded.short_entry(), &mut src.short);
            src.name_len = new_name.len().min(src.name.len());
            src.name[..src.name_len].copy_from_slice(&new_name[..src.name_len]);
            Ok(())
        })();
        self.check_io(result)?;
        self.nodes[(source_inode - FIRST) as usize] = src;
        Ok(())
    }

    pub(in super::super) fn set_readonly(
        &mut self,
        disk: &mut impl ReadAt,
        inode: u32,
        read_only: bool,
    ) -> Result<()> {
        if !self.writable() {
            return Err(EROFS);
        }
        if inode == FIRST {
            return Ok(());
        }
        let volume = self.volume.ok_or(ENOENT)?;
        let mut node = self.node(inode)?;
        node.read_only = read_only;
        let result = volume.update_entry(disk, node);
        self.check_io(result)?;
        self.nodes[(inode - FIRST) as usize] = node;
        Ok(())
    }

    pub(in super::super) fn set_mtime(
        &mut self,
        disk: &mut impl ReadAt,
        inode: u32,
        seconds: i64,
    ) -> Result<()> {
        if !self.writable() {
            return Err(EROFS);
        }
        if inode == FIRST {
            return Ok(());
        }
        let volume = self.volume.ok_or(ENOENT)?;
        let mut node = self.node(inode)?;
        if let Some(modified) = super::time::Modified::from_seconds(seconds) {
            node.modified = modified;
            let result = volume.update_entry(disk, node);
            self.check_io(result)?;
            self.nodes[(inode - FIRST) as usize] = node;
        }
        Ok(())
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
                volume.node_cluster_at(disk, node, old - 1)?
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
            if new > 0 {
                node.tail_index = (new - 1) as u32;
                node.tail_cluster = tail;
            }
        } else if new < old {
            node.cursor_index = 0;
            node.cursor_cluster = 0;
            node.tail_index = 0;
            node.tail_cluster = 0;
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
                volume.write_range(disk, &mut node, offset, data)?;
            }
            if let Some(modified) = now.and_then(super::time::Modified::from_seconds) {
                node.modified = modified;
            }
            volume.update_entry(disk, node)
        })();
        if let Some(cache) = self.cache {
            match (result, write) {
                (Ok(()), Some((offset, data))) => cache.write(inode, offset, data),
                (Ok(()), None) => cache.truncate(inode, u64::from(size)),
                (Err(_), _) => cache.truncate(inode, 0),
            }
        }
        self.check_io(result)?;
        self.nodes[(inode - FIRST) as usize] = node;
        Ok(())
    }
}
