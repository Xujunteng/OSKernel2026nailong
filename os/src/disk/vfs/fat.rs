// SPDX-License-Identifier: GPL-3.0-only
//! FAT32 on a bounded MBR partition. BPB, FAT and directory records
//! follow the Microsoft FAT on-disk format specification.
use super::rtc;
use super::{EINVAL, EIO, ENOENT, Metadata, ReadAt, Result, ext4::Partition};

#[path = "fat/time.rs"]
mod time;
#[path = "fat/write.rs"]
mod write;

const SECTOR: u64 = 512;
const ENTRY: usize = 32;
const SLOTS: usize = 512;
pub(super) const FIRST: u32 = super::blocks::FIRST - SLOTS as u32;

pub(super) fn contains(inode: u32) -> bool {
    (FIRST..super::blocks::FIRST).contains(&inode)
}

fn le16(bytes: &[u8], offset: usize) -> u16 {
    u16::from_le_bytes(bytes[offset..offset + 2].try_into().unwrap())
}

fn le32(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap())
}

#[derive(Clone, Copy)]
struct Volume {
    partition: Partition,
    fat: u64,
    fat_bytes: u64,
    write_copies: u64,
    reserved: u64,
    fsinfo: u64,
    backup_boot: u64,
    data: u64,
    cluster_bytes: u64,
    count: u32,
    serial: u32,
}

impl Volume {
    fn open(partition: Partition, disk: &mut impl ReadAt) -> Result<(Self, u32)> {
        let mut bpb = [0; SECTOR as usize];
        partition.read_at(disk, 0, &mut bpb).map_err(|_| EIO)?;
        if bpb[510..] != [0x55, 0xaa]
            || le16(&bpb, 11) != SECTOR as u16
            || le16(&bpb, 17) != 0
            || le16(&bpb, 19) != 0
            || le16(&bpb, 22) != 0
            || le16(&bpb, 42) != 0
        {
            return Err(EINVAL);
        }
        let sectors_per_cluster = u64::from(bpb[13]);
        let reserved = u64::from(le16(&bpb, 14));
        let copies = u64::from(bpb[16]);
        let sectors = u64::from(le32(&bpb, 32));
        let fat_sectors = u64::from(le32(&bpb, 36));
        let flags = le16(&bpb, 40);
        let active = if flags & 0x80 == 0 {
            0
        } else {
            u64::from(flags & 0xf)
        };
        let first_data = reserved + copies * fat_sectors;
        if !sectors_per_cluster.is_power_of_two()
            || sectors_per_cluster > 128
            || reserved == 0
            || fat_sectors == 0
            || active >= copies
            || first_data >= sectors
            || sectors > partition.bytes / SECTOR
        {
            return Err(EINVAL);
        }
        let count = (sectors - first_data) / sectors_per_cluster;
        if !(65_525..0x0fff_fff5).contains(&count) || (count + 2) * 4 > fat_sectors * SECTOR {
            return Err(EINVAL);
        }
        let volume = Self {
            partition,
            fat: (reserved + active * fat_sectors) * SECTOR,
            fat_bytes: fat_sectors * SECTOR,
            write_copies: if flags & 0x80 == 0 { copies } else { 1 },
            reserved,
            fsinfo: u64::from(le16(&bpb, 48)),
            backup_boot: u64::from(le16(&bpb, 50)),
            data: first_data * SECTOR,
            cluster_bytes: sectors_per_cluster * SECTOR,
            count: count as u32,
            serial: le32(&bpb, 67),
        };
        let root = le32(&bpb, 44);
        volume.cluster_offset(root)?;
        Ok((volume, root))
    }

    fn cluster_offset(self, cluster: u32) -> Result<u64> {
        if !(2..self.count + 2).contains(&cluster) {
            return Err(EIO);
        }
        Ok(self.data + u64::from(cluster - 2) * self.cluster_bytes)
    }

    fn read(self, disk: &mut impl ReadAt, offset: u64, bytes: &mut [u8]) -> Result<()> {
        self.partition.read_at(disk, offset, bytes).map_err(|_| EIO)
    }

    fn next(self, disk: &mut impl ReadAt, cluster: u32) -> Result<Option<u32>> {
        self.cluster_offset(cluster)?;
        let mut entry = [0; 4];
        self.read(disk, self.fat + u64::from(cluster) * 4, &mut entry)?;
        let next = u32::from_le_bytes(entry) & 0x0fff_ffff;
        if next >= 0x0fff_fff8 {
            return Ok(None);
        }
        if next == cluster {
            return Err(EIO);
        }
        self.cluster_offset(next)?;
        Ok(Some(next))
    }

    fn directory(
        self,
        disk: &mut impl ReadAt,
        mut cluster: u32,
        mut visit: impl FnMut(Node) -> Result<bool>,
    ) -> Result<()> {
        let mut sector = [0; SECTOR as usize];
        let mut long = LongName::EMPTY;
        for _ in 0..self.count {
            let base = self.cluster_offset(cluster)?;
            for sector_offset in (0..self.cluster_bytes).step_by(SECTOR as usize) {
                let start = base + sector_offset;
                self.read(disk, start, &mut sector)?;
                for (index, entry) in sector.as_chunks::<ENTRY>().0.iter().enumerate() {
                    match (entry[0], entry[11]) {
                        (0, _) => return Ok(()),
                        (0xe5, _) => long = LongName::EMPTY,
                        (_, 0x0f) => long.add(entry),
                        (_, attr) => {
                            if attr & 8 == 0 && entry[0] != b'.' {
                                let mut node = Node {
                                    key: start + (index * ENTRY) as u64,
                                    directory: attr & 0x10 != 0,
                                    read_only: attr & 1 != 0,
                                    cluster: (u32::from(le16(entry, 20) & 0x0fff) << 16)
                                        | u32::from(le16(entry, 26)),
                                    size: le32(entry, 28),
                                    modified: time::Modified::read(entry),
                                    ..Node::EMPTY
                                };
                                node.short_len = short_name(entry, &mut node.short);
                                node.name_len = long.name(entry, &mut node.name);
                                if node.name_len == 0 {
                                    node.name[..node.short_len]
                                        .copy_from_slice(&node.short[..node.short_len]);
                                    node.name_len = node.short_len;
                                }
                                if node.directory || node.size != 0 {
                                    self.cluster_offset(node.cluster)?;
                                }
                                if node.name_len > 0
                                    && !node.name().iter().any(|&byte| matches!(byte, 0 | b'/'))
                                    && !visit(node)?
                                {
                                    return Ok(());
                                }
                            }
                            long = LongName::EMPTY;
                        }
                    }
                }
            }
            let Some(next) = self.next(disk, cluster)? else {
                return Ok(());
            };
            cluster = next;
        }
        Err(EIO)
    }

    fn read_file(
        self,
        disk: &mut impl ReadAt,
        node: Node,
        offset: u64,
        out: &mut [u8],
    ) -> Result<usize> {
        let limit = u64::from(node.size)
            .saturating_sub(offset)
            .min(out.len() as u64) as usize;
        if limit == 0 {
            return Ok(0);
        }
        let mut cluster = node.cluster;
        let skipped = offset / self.cluster_bytes;
        if skipped >= u64::from(self.count) {
            return Err(EIO);
        }
        for _ in 0..skipped {
            cluster = self.next(disk, cluster)?.ok_or(EIO)?;
        }
        let mut pos = offset % self.cluster_bytes;
        let mut done = 0;
        for _ in skipped..u64::from(self.count) {
            let len = (limit - done).min((self.cluster_bytes - pos) as usize);
            self.read(
                disk,
                self.cluster_offset(cluster)? + pos,
                &mut out[done..done + len],
            )?;
            done += len;
            if done == limit {
                return Ok(done);
            }
            cluster = self.next(disk, cluster)?.ok_or(EIO)?;
            pos = 0;
        }
        Err(EIO)
    }
}

fn short_name(entry: &[u8; ENTRY], out: &mut [u8; 12]) -> usize {
    let mut len = 0;
    for (range, lower) in [(0..8, 8), (8..11, 16)] {
        if range.start == 8 && entry[8] != b' ' {
            out[len] = b'.';
            len += 1;
        }
        for i in range {
            if entry[i] == b' ' {
                break;
            }
            out[len] = if i == 0 && entry[i] == 5 {
                0xe5
            } else if entry[12] & lower != 0 {
                entry[i].to_ascii_lowercase()
            } else {
                entry[i]
            };
            len += 1;
        }
    }
    len
}

struct LongName {
    units: [u16; 260],
    pending: u8,
    checksum: u8,
    valid: bool,
}

impl LongName {
    const EMPTY: Self = Self {
        units: [0xffff; 260],
        pending: 0,
        checksum: 0,
        valid: false,
    };

    fn add(&mut self, entry: &[u8; ENTRY]) {
        let sequence = entry[0] & 0x1f;
        if entry[0] & 0x40 != 0 {
            *self = Self {
                pending: sequence,
                checksum: entry[13],
                valid: true,
                ..Self::EMPTY
            };
        }
        if !self.valid
            || sequence != self.pending
            || !(1..=20).contains(&sequence)
            || entry[13] != self.checksum
            || entry[12] != 0
            || le16(entry, 26) != 0
        {
            self.valid = false;
            return;
        }
        let start = usize::from(sequence - 1) * 13;
        for (unit, offset) in self.units[start..start + 13]
            .iter_mut()
            .zip([1, 3, 5, 7, 9, 14, 16, 18, 20, 22, 24, 28, 30])
        {
            *unit = le16(entry, offset);
        }
        self.pending -= 1;
    }

    fn name(&self, entry: &[u8; ENTRY], output: &mut [u8; 255]) -> usize {
        let checksum = entry[..11]
            .iter()
            .fold(0u8, |sum, &b| sum.rotate_right(1).wrapping_add(b));
        if !self.valid || self.pending != 0 || checksum != self.checksum {
            return 0;
        }
        let units = self
            .units
            .iter()
            .copied()
            .take_while(|&v| v != 0 && v != 0xffff);
        let mut len = 0;
        for decoded in char::decode_utf16(units) {
            let Ok(ch) = decoded else { return 0 };
            if ch == '/' || output.len() - len < ch.len_utf8() {
                return 0;
            }
            len += ch.encode_utf8(&mut output[len..]).len();
        }
        len
    }
}

#[derive(Clone, Copy)]
struct Node {
    key: u64,
    parent: u32,
    directory: bool,
    read_only: bool,
    cluster: u32,
    size: u32,
    cursor_index: u32,
    cursor_cluster: u32,
    tail_index: u32,
    tail_cluster: u32,
    modified: time::Modified,
    name: [u8; 255],
    name_len: usize,
    short: [u8; 12],
    short_len: usize,
}

impl Node {
    const EMPTY: Self = Self {
        key: 0,
        parent: 0,
        directory: false,
        read_only: false,
        cluster: 0,
        size: 0,
        cursor_index: 0,
        cursor_cluster: 0,
        tail_index: 0,
        tail_cluster: 0,
        modified: time::Modified::UNSET,
        name: [0; 255],
        name_len: 0,
        short: [0; 12],
        short_len: 0,
    };

    fn short(&self) -> &[u8] {
        &self.short[..self.short_len]
    }
    fn name(&self) -> &[u8] {
        &self.name[..self.name_len]
    }

    fn metadata(self, inode: u32, volume: Volume, writable: bool) -> Metadata {
        let mode = if self.directory { 0o40555 } else { 0o100444 };
        Metadata {
            inode,
            mode: mode
                | if writable && !self.read_only {
                    0o222
                } else {
                    0
                },
            size: u64::from(self.size),
            uid: 0,
            gid: 0,
            rdev: 0,
            links: if self.directory { 2 } else { 1 },
            blocks: u64::from(self.size).div_ceil(volume.cluster_bytes)
                * (volume.cluster_bytes / SECTOR),
            atime: (0, 0),
            mtime: (self.modified.seconds(), 0),
            ctime: (0, 0),
        }
    }
}

pub(super) struct Mount {
    volume: Option<Volume>,
    pub(super) covered: u32,
    cache: Option<super::ram::LoopCache>,
    nodes: [Node; SLOTS],
    used: usize,
    free_clusters: Option<u32>,
    next_free: u32,
    failed: bool,
}

impl Mount {
    pub(super) const fn empty() -> Self {
        Self {
            volume: None,
            covered: 0,
            cache: None,
            nodes: [Node::EMPTY; SLOTS],
            used: 0,
            free_clusters: None,
            next_free: 2,
            failed: false,
        }
    }

    pub(super) fn attach(
        &mut self,
        covered: u32,
        partition: Partition,
        writable: bool,
        disk: &mut impl super::blocks::FileMedia,
    ) -> Result<()> {
        let (volume, cluster) = Volume::open(partition, disk)?;
        let free_clusters = writable.then(|| volume.count_free(disk)).transpose()?;
        self.cache = disk.file_cache();
        self.volume = Some(volume);
        self.free_clusters = free_clusters;
        self.failed = false;
        self.next_free = 2;
        self.covered = covered;
        self.used = 1;
        self.nodes[0] = Node {
            directory: true,
            cluster,
            ..Node::EMPTY
        };
        Ok(())
    }

    pub(super) fn clear(&mut self) {
        if let Some(cache) = self.cache.take() {
            cache.clear();
        }
        self.volume = None;
        self.covered = 0;
        self.used = 0;
        self.free_clusters = None;
        self.failed = false;
    }

    fn node(&self, inode: u32) -> Result<Node> {
        if self.failed {
            return Err(EIO);
        }
        let index = inode.checked_sub(FIRST).ok_or(ENOENT)? as usize;
        if index < self.used && (index == 0 || self.nodes[index].key != 0) {
            Ok(self.nodes[index])
        } else {
            Err(ENOENT)
        }
    }

    fn remember(&mut self, mut node: Node, parent: u32) -> Result<u32> {
        if let Some(index) = self.nodes[..self.used]
            .iter()
            .position(|n| n.key != 0 && n.key == node.key)
        {
            if self.nodes[index].parent != parent {
                return Err(EIO);
            }
            return Ok(FIRST + index as u32);
        }
        node.parent = parent;
        if let Some(index) = self.nodes[1..self.used].iter().position(|n| n.key == 0) {
            let slot = index + 1;
            self.nodes[slot] = node;
            return Ok(FIRST + slot as u32);
        }
        let slot = self.nodes.get_mut(self.used).ok_or(-23isize)?;
        *slot = node;
        self.used += 1;
        Ok(FIRST + self.used as u32 - 1)
    }

    pub(super) fn metadata(&self, inode: u32) -> Result<Metadata> {
        Ok(self
            .node(inode)?
            .metadata(inode, self.volume.ok_or(ENOENT)?, self.writable()))
    }

    pub(super) fn parent(&self, inode: u32) -> Result<u32> {
        Ok(self.node(inode)?.parent)
    }

    pub(super) fn name(&self, inode: u32, out: &mut [u8; 255]) -> Result<usize> {
        let node = self.node(inode)?;
        out[..node.name_len].copy_from_slice(node.name());
        Ok(node.name_len)
    }

    pub(super) fn lookup(
        &mut self,
        disk: &mut impl ReadAt,
        parent: u32,
        name: &[u8],
    ) -> Result<Metadata> {
        let directory = self.node(parent)?;
        if !directory.directory {
            return Err(super::ENOTDIR);
        }
        let mut found = None;
        self.volume
            .ok_or(ENOENT)?
            .directory(disk, directory.cluster, |node| {
                if name.eq_ignore_ascii_case(node.name()) || name.eq_ignore_ascii_case(node.short())
                {
                    found = Some(node);
                    return Ok(false);
                }
                Ok(true)
            })?;
        let node = found.ok_or(ENOENT)?;
        let inode = self.remember(node, parent)?;
        self.metadata(inode)
    }

    pub(super) fn directory(
        &mut self,
        disk: &mut impl ReadAt,
        inode: u32,
        mut cookie: u64,
        parent: u32,
        mut emit: impl FnMut(u32, u8, &[u8], u64) -> bool,
    ) -> Result<u64> {
        if cookie == 0 {
            if !emit(inode, 4, b".", 1) {
                return Ok(cookie);
            }
            cookie = 1;
        }
        if cookie == 1 {
            if !emit(parent, 4, b"..", 2) {
                return Ok(cookie);
            }
            cookie = 2;
        }
        let mut index = 2;
        self.volume
            .ok_or(ENOENT)?
            .directory(disk, self.node(inode)?.cluster, |node| {
                index += 1;
                if index <= cookie {
                    return Ok(true);
                }
                let child = self.remember(node, inode)?;
                if !emit(
                    child,
                    if node.directory { 4 } else { 8 },
                    node.name(),
                    index,
                ) {
                    return Ok(false);
                }
                cookie = index;
                Ok(true)
            })?;
        Ok(cookie)
    }

    pub(super) fn statfs(&self, disk: &mut impl ReadAt) -> Result<(u64, super::ext4::SpaceUsage)> {
        if self.failed {
            return Err(EIO);
        }
        let volume = self.volume.ok_or(ENOENT)?;
        let free = u64::from(match self.free_clusters {
            Some(free) => free,
            None => volume.count_free(disk)?,
        });
        Ok((
            volume.cluster_bytes,
            super::ext4::SpaceUsage {
                blocks: u64::from(volume.count),
                free_blocks: free,
                available_blocks: free,
                fsid: u64::from(volume.serial),
                ..super::ext4::SpaceUsage::default()
            },
        ))
    }

    pub(super) fn read(
        &self,
        disk: &mut impl ReadAt,
        inode: u32,
        offset: u64,
        out: &mut [u8],
    ) -> Result<usize> {
        let node = self.node(inode)?;
        if let Some(cache) = self.cache {
            let n = (u64::from(node.size).saturating_sub(offset) as usize).min(out.len());
            if cache.read(inode, offset, &mut out[..n]) {
                return Ok(n);
            }
        }
        self.volume
            .ok_or(ENOENT)?
            .read_file(disk, node, offset, out)
    }

    pub(super) fn fsid(&self) -> u64 {
        self.volume.map_or(0, |v| u64::from(v.serial))
    }

    pub(super) fn is_dir(&self, inode: u32) -> bool {
        self.node(inode).is_ok_and(|n| n.directory)
    }
}
