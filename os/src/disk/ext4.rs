//! Reused from team C: Xujunteng/OSKernel2026nailong@881fa4f5b7d1fdeb55b04516b2e002cdc16c8f4b, kernel/src/ext4.rs.
//! GPL-3.0-only; adapted 2026-11-17 for ch5 identity-mapped kernel RAM.
//! Small read-only EXT4 subset, independently implemented from Linux's on-disk
//! format documentation. 4 KiB blocks and 256-byte inodes on a bare disk or MBR.
//! No journal replay.

#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    Io,
    BadMagic,
    DirtyFilesystem,
    UnsupportedFeatures,
    UnsupportedLayout,
    CorruptMetadata,
    Checksum,
    BadInode,
    UnsupportedInode,
    NotFound,
    NotDirectory,
    NotRegularFile,
    InvalidPath,
    BufferTooSmall,
    SymlinkLoop,
}

pub trait ReadAt {
    /// Evict clean sector copies when this reader maintains a cache.
    /// RAM files and pinned file pages remain owned by their mappings.
    #[allow(dead_code)]
    fn drop_read_cache(&mut self) {}

    fn size_bytes(&self) -> u64;
    fn read_at(&mut self, offset: u64, output: &mut [u8]) -> Result<(), Error>;

    #[allow(dead_code)] // Writable mounted filesystems use this capability.
    fn can_write(&self) -> bool {
        false
    }

    #[allow(dead_code)]
    fn write_sector(&mut self, _sector: u64, _data: &[u8; 512]) -> Result<(), Error> {
        Err(Error::Io)
    }

    #[allow(dead_code)]
    fn flush(&mut self) -> Result<(), Error> {
        Err(Error::Io)
    }
}

/// A bounded primary partition on the suite's 512-byte-sector disk.
#[derive(Clone, Copy)]
pub(crate) struct Partition {
    pub(crate) offset: u64,
    pub(crate) bytes: u64,
    kind: u8,
}

impl Partition {
    #[allow(dead_code)]
    pub(crate) const fn whole(bytes: u64) -> Self {
        Self {
            offset: 0,
            bytes,
            kind: 0,
        }
    }

    pub(crate) fn read(disk: &mut impl ReadAt, index: usize) -> Result<Option<Self>, Error> {
        if !(1..=4).contains(&index) {
            return Ok(None);
        }
        let mut sector = [0; 512];
        disk.read_at(0, &mut sector)?;
        if sector[510..] != [0x55, 0xaa] {
            return Ok(None);
        }
        let mut partitions = [None; 4];
        for (slot, entry) in partitions
            .iter_mut()
            .zip(sector[446..510].as_chunks::<16>().0)
        {
            let kind = entry[4];
            if kind == 0 {
                continue;
            }
            // A protective or extended MBR needs its own partition parser.
            if matches!(kind, 0xee | 0x05 | 0x0f | 0x85) {
                return Err(Error::UnsupportedLayout);
            }
            let offset = u64::from(u32le(entry, 8)) * 512;
            let bytes = u64::from(u32le(entry, 12)) * 512;
            if entry[0] & 0x7f != 0
                || offset == 0
                || bytes == 0
                || offset + bytes > disk.size_bytes()
            {
                return Err(Error::CorruptMetadata);
            }
            *slot = Some(Self {
                offset,
                bytes,
                kind,
            });
        }
        for (i, current) in partitions.iter().enumerate() {
            if let Some(current) = current
                && partitions[..i]
                    .iter()
                    .flatten()
                    .any(|other| current.overlaps(*other))
            {
                return Err(Error::CorruptMetadata);
            }
        }
        Ok(partitions[index - 1])
    }

    pub(crate) fn overlaps(self, other: Self) -> bool {
        self.offset < other.offset + other.bytes && other.offset < self.offset + self.bytes
    }

    pub(crate) fn read_at(
        self,
        disk: &mut impl ReadAt,
        offset: u64,
        output: &mut [u8],
    ) -> Result<(), Error> {
        if offset
            .checked_add(output.len() as u64)
            .is_none_or(|end| end > self.bytes)
        {
            return Err(Error::CorruptMetadata);
        }
        disk.read_at(self.offset + offset, output)
    }
}

fn u16le(data: &[u8], offset: usize) -> u16 {
    u16::from_le_bytes([data[offset], data[offset + 1]])
}

fn u32le(data: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(data[offset..offset + 4].try_into().unwrap())
}

// EXT4 stores the high words of block counters separately on 64-bit volumes.
fn block_count(sb: &[u8], low: usize, high: usize, wide: bool) -> u64 {
    let high = if wide { u32le(sb, high) } else { 0 };
    u64::from(u32le(sb, low)) | (u64::from(high) << 32)
}

const CRC32C: [u32; 256] = {
    let mut table = [0; 256];
    let mut index = 0;
    while index < table.len() {
        let mut value = index as u32;
        let mut bit = 0;
        while bit < 8 {
            value = (value >> 1) ^ (0x82f6_3b78 & 0u32.wrapping_sub(value & 1));
            bit += 1;
        }
        table[index] = value;
        index += 1;
    }
    table
};

fn crc32c(mut crc: u32, data: &[u8]) -> u32 {
    for &byte in data {
        crc = (crc >> 8) ^ CRC32C[usize::from(crc as u8 ^ byte)];
    }
    crc
}

const BLOCK: usize = 4096;
pub const ROOT: u32 = 2;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Metadata {
    pub inode: u32,
    pub mode: u16,
    pub size: u64,
    pub uid: u32,
    pub gid: u32,
    // Linux new_encode_dev layout: 12-bit major and 20-bit minor.
    pub rdev: u32,
    pub links: u16,
    pub blocks: u64,
    pub atime: (i64, u32),
    pub mtime: (i64, u32),
    pub ctime: (i64, u32),
}

impl Metadata {
    pub fn is_directory(self) -> bool {
        self.mode & 0xf000 == 0x4000
    }

    pub fn is_file(self) -> bool {
        self.mode & 0xf000 == 0x8000
    }

    pub fn is_symlink(self) -> bool {
        self.mode & 0xf000 == 0xa000
    }

    // Only the suite VFS consumes device numbers. The two kernels build
    // this shared parser with different feature names.
    #[cfg_attr(target_arch = "riscv64", cfg(feature = "disk-suite"))]
    #[cfg_attr(target_arch = "loongarch64", cfg(feature = "la-suite"))]
    pub(crate) fn device(self) -> Option<(u32, u32)> {
        matches!(self.mode & 0xf000, 0x2000 | 0x6000).then_some((
            (self.rdev >> 8) & 0xfff,
            (self.rdev & 0xff) | ((self.rdev >> 12) & 0xfff00),
        ))
    }
}

pub struct DirEntry<'a> {
    pub inode: u32,
    #[allow(dead_code)] // Used by the optional runtime VFS.
    pub kind: u8,
    pub name: &'a [u8],
    #[allow(dead_code)] // Used by the optional runtime VFS.
    pub next: u64,
}

#[derive(Clone, Copy)]
struct Inode {
    metadata: Metadata,
    generation: u32,
    flags: u32,
    data: [u8; 60],
}

fn inode_time(raw: &[u8], seconds: usize, extra: usize) -> (i64, u32) {
    let low = i64::from(u32le(raw, seconds) as i32);
    let extra = if 128 + usize::from(u16le(raw, 0x80)) >= extra + 4 {
        u32le(raw, extra)
    } else {
        0
    };
    (low + (i64::from(extra & 3) << 32), extra >> 2)
}

#[derive(Clone, Copy, Default)]
#[allow(dead_code)] // Only the suite VFS serializes the Linux accounting fields.
pub struct SpaceUsage {
    pub blocks: u64,
    pub free_blocks: u64,
    pub available_blocks: u64,
    pub inodes: u64,
    pub free_inodes: u64,
    pub fsid: u64,
}

#[derive(Clone, Copy)]
struct MountInfo {
    volume: Partition,
    blocks: u64,
    space_usage: Option<SpaceUsage>,
    inodes: u32,
    inodes_per_group: u32,
    descriptor_size: usize,
    metadata_csum: bool,
    checksum_seed: u32,
}

pub struct Ext4<'a, R> {
    disk: &'a mut R,
    mount: MountInfo,
}

/// Validated inode and layout for page-in on the lifetime of this immutable
/// volume. Holding it requires neither an fd nor a borrow of the disk queue.
#[allow(dead_code)] // Used by the disk-suite pagers.
#[derive(Clone, Copy)]
pub(crate) struct MappedFile {
    mount: MountInfo,
    inode: Inode,
}

#[allow(dead_code)] // Used by the disk-suite pagers.
impl MappedFile {
    pub(crate) fn size(&self) -> u64 {
        self.metadata().size
    }

    pub(crate) fn metadata(&self) -> Metadata {
        self.inode.metadata
    }

    pub(crate) fn read_at(
        &self,
        disk: &mut impl ReadAt,
        offset: u64,
        out: &mut [u8],
    ) -> Result<usize, Error> {
        Ext4 {
            disk,
            mount: self.mount,
        }
        .read_data(&self.inode, offset, out)
    }

    // 文件末尾可以不足一页。只把实际读到的前缀视为文件内容，其余部分显式
    // 清零，保证页映射与分段 read 使用同一文件终点。
    pub(crate) fn read_page(
        &self,
        disk: &mut impl ReadAt,
        offset: u64,
        page: &mut [u8; BLOCK],
    ) -> Result<(), Error> {
        if offset >= self.size() || !offset.is_multiple_of(BLOCK as u64) {
            return Err(Error::InvalidPath);
        }
        let done = self.read_at(disk, offset, page)?;
        page[done..].fill(0);
        Ok(())
    }
}

/// Owns a reader and its verified primary EXT4 geometry. Writable secondary
/// partitions are disjoint from the primary. Borrowing the reader through
/// reader_mut invalidates the cached geometry before the next filesystem access.
#[cfg(any(target_arch = "riscv64", test))]
#[allow(dead_code)] // The mounted view is used by the RV suite profile.
pub(crate) struct MountedVolume<R> {
    reader: R,
    geometry: Option<MountInfo>,
}

#[cfg(any(target_arch = "riscv64", test))]
#[allow(dead_code)] // The mounted view is used by the RV suite profile.
impl<R: ReadAt> MountedVolume<R> {
    pub(crate) const fn new(reader: R) -> Self {
        Self {
            reader,
            geometry: None,
        }
    }

    #[cfg(test)]
    pub(crate) fn reader_mut(&mut self) -> &mut R {
        self.geometry = None;
        &mut self.reader
    }

    #[allow(dead_code)] // Mounted access is used by the RV suite profile.
    pub(crate) fn remount(&mut self) -> Result<Ext4<'_, R>, Error> {
        self.geometry = None;
        let fs = Ext4::open_quiet(&mut self.reader)?;
        self.geometry = Some(fs.mount);
        Ok(fs)
    }

    #[allow(dead_code)] // Mounted access is used by the RV suite profile.
    pub(crate) fn filesystem(&mut self) -> Result<Ext4<'_, R>, Error> {
        match self.geometry {
            Some(mount) => Ok(Ext4 {
                disk: &mut self.reader,
                mount,
            }),
            None => self.remount(),
        }
    }
}

impl<'a, R: ReadAt> Ext4<'a, R> {
    pub fn open(disk: &'a mut R) -> Result<Self, Error> {
        Self::mount(disk, true)
    }

    #[allow(dead_code)] // Runtime VFS avoids interleaving mount logs with user output.
    pub fn open_quiet(disk: &'a mut R) -> Result<Self, Error> {
        Self::mount(disk, false)
    }

    fn mount(disk: &'a mut R, verbose: bool) -> Result<Self, Error> {
        let mut sb = [0; 1024];
        let mut volume = Partition {
            offset: 0,
            bytes: disk.size_bytes(),
            kind: 0,
        };
        volume.read_at(disk, 1024, &mut sb)?;
        if u16le(&sb, 0x38) != 0xef53 {
            // A normal MBR disk can contain the test EXT4 volume in p1 and
            // a separate filesystem in p2. The old bare input remains valid.
            volume = Partition::read(disk, 1)?
                .filter(|entry| entry.kind == 0x83)
                .ok_or(Error::BadMagic)?;
            volume.read_at(disk, 1024, &mut sb)?;
            if u16le(&sb, 0x38) != 0xef53 {
                return Err(Error::BadMagic);
            }
        }
        let compat = u32le(&sb, 0x5c);
        let incompat = u32le(&sb, 0x60);
        let ro_compat = u32le(&sb, 0x64);
        // No recovery/orphan replay; never serve a dirty journal's stale data.
        if u16le(&sb, 0x3a) != 1 || incompat & 4 != 0 || u32le(&sb, 0xe8) != 0 {
            return Err(Error::DirtyFilesystem);
        }
        // Only the observed, understood feature set is admitted. In particular
        // reject meta_bg, bigalloc, inline_data, encryption and checksum_seed.
        if compat & !0x3c != 0
            || incompat & !0x2c2 != 0
            || ro_compat & !0x46b != 0
            || incompat & 0x42 != 0x42
        {
            return Err(Error::UnsupportedFeatures);
        }
        if u32le(&sb, 0x18) != 2
            || u32le(&sb, 0x14) != 0
            || u16le(&sb, 0x58) != 256
            || u32le(&sb, 0x4c) != 1
        {
            return Err(Error::UnsupportedLayout);
        }
        let descriptor_size = if incompat & 0x80 != 0 {
            usize::from(u16le(&sb, 0xfe))
        } else {
            32
        };
        if ![32, 64].contains(&descriptor_size) || (incompat & 0x80 != 0 && descriptor_size != 64) {
            return Err(Error::UnsupportedLayout);
        }
        let metadata_csum = ro_compat & 0x400 != 0;
        if metadata_csum && (sb[0x175] != 1 || crc32c(!0, &sb[..0x3fc]) != u32le(&sb, 0x3fc)) {
            return Err(Error::Checksum);
        }
        let wide = incompat & 0x80 != 0;
        let blocks = block_count(&sb, 4, 0x150, wide);
        let inodes = u32le(&sb, 0);
        let inodes_per_group = u32le(&sb, 0x28);
        let blocks_per_group = u32le(&sb, 0x20);
        if blocks == 0
            || blocks > volume.bytes / 4096
            || inodes == 0
            || inodes_per_group == 0
            || inodes_per_group > 32768
            || blocks_per_group == 0
            || blocks_per_group > 32768
        {
            return Err(Error::CorruptMetadata);
        }
        let groups = blocks.div_ceil(u64::from(blocks_per_group));
        if u64::from(inodes).div_ceil(u64::from(inodes_per_group)) > groups
            || 4096 + groups * descriptor_size as u64 > blocks * 4096
        {
            return Err(Error::CorruptMetadata);
        }
        if verbose {
            crate::println!(
                "[ext4] offset={} block_size=4096 inode_size=256 descriptor_size={} blocks={}",
                volume.offset,
                descriptor_size,
                blocks
            );
            crate::println!(
                "[ext4] compat={:#x} incompat={:#x} ro_compat={:#x} metadata_csum={}",
                compat,
                incompat,
                ro_compat,
                metadata_csum
            );
        }
        // With bigalloc excluded, the recorded overhead is in filesystem blocks.
        // Older volumes with a zero/unset cache use the raw total (minixdf style).
        let overhead = u64::from(u32le(&sb, 0x248));
        let free_blocks = block_count(&sb, 0x0c, 0x158, wide);
        let reserved = block_count(&sb, 0x08, 0x154, wide);
        let free_inodes = u32le(&sb, 0x10);
        let fsid = u64::from_le_bytes(sb[0x68..0x70].try_into().unwrap())
            ^ u64::from_le_bytes(sb[0x70..0x78].try_into().unwrap());
        // A bad accounting snapshot makes statfs fail, while independently
        // validated file data on a read-only volume remains accessible.
        let space_usage = blocks
            .checked_sub(overhead)
            .filter(|&usable| free_blocks <= usable && reserved <= blocks && free_inodes <= inodes)
            .map(|blocks| SpaceUsage {
                blocks,
                free_blocks,
                available_blocks: free_blocks.saturating_sub(reserved),
                inodes: u64::from(inodes),
                free_inodes: u64::from(free_inodes),
                fsid,
            });
        Ok(Self {
            disk,
            mount: MountInfo {
                volume,
                blocks,
                space_usage,
                inodes,
                inodes_per_group,
                descriptor_size,
                metadata_csum,
                checksum_seed: crc32c(!0, &sb[0x68..0x78]),
            },
        })
    }

    #[allow(dead_code)] // Queried by the optional runtime VFS.
    pub fn space_usage(&self) -> Result<SpaceUsage, Error> {
        self.mount.space_usage.ok_or(Error::CorruptMetadata)
    }

    fn read(&mut self, offset: u64, output: &mut [u8]) -> Result<(), Error> {
        if offset
            .checked_add(output.len() as u64)
            .is_none_or(|end| end > self.mount.blocks * 4096)
        {
            return Err(Error::CorruptMetadata);
        }
        self.mount.volume.read_at(self.disk, offset, output)
    }

    #[allow(dead_code)] // The disk suite's procfs mount table.
    pub(crate) fn is_partitioned(&self) -> bool {
        self.mount.volume.offset != 0
    }

    #[allow(dead_code)] // The disk suite's optional mounted filesystem.
    pub(crate) fn other_partition(&mut self, index: usize) -> Result<Option<Partition>, Error> {
        Ok(Partition::read(self.disk, index)?.filter(|entry| !entry.overlaps(self.mount.volume)))
    }

    #[allow(dead_code)] // The disk suite's optional mounted filesystem.
    pub(crate) fn storage(&mut self) -> &mut R {
        self.disk
    }

    fn inode_seed(&self, inode: &Inode) -> u32 {
        crc32c(
            crc32c(
                self.mount.checksum_seed,
                &inode.metadata.inode.to_le_bytes(),
            ),
            &inode.generation.to_le_bytes(),
        )
    }

    fn inode(&mut self, number: u32) -> Result<Inode, Error> {
        if number == 0 || number > self.mount.inodes {
            return Err(Error::BadInode);
        }
        let group = (number - 1) / self.mount.inodes_per_group;
        let index = (number - 1) % self.mount.inodes_per_group;
        let mut descriptor = [0; 64];
        self.read(
            4096 + u64::from(group) * self.mount.descriptor_size as u64,
            &mut descriptor[..self.mount.descriptor_size],
        )?;
        if self.mount.metadata_csum {
            let expected = u16le(&descriptor, 0x1e);
            descriptor[0x1e..0x20].fill(0);
            let actual = crc32c(
                crc32c(self.mount.checksum_seed, &group.to_le_bytes()),
                &descriptor[..self.mount.descriptor_size],
            );
            if actual as u16 != expected {
                return Err(Error::Checksum);
            }
        }
        let table = u64::from(u32le(&descriptor, 8))
            | if self.mount.descriptor_size == 64 {
                u64::from(u32le(&descriptor, 0x28)) << 32
            } else {
                0
            };
        let table_blocks = (u64::from(self.mount.inodes_per_group) * 256).div_ceil(4096);
        if table == 0
            || table
                .checked_add(table_blocks)
                .is_none_or(|end| end > self.mount.blocks)
        {
            return Err(Error::CorruptMetadata);
        }
        let mut raw = [0; 256];
        self.read(table * 4096 + u64::from(index) * 256, &mut raw)?;
        let generation = u32le(&raw, 0x64);
        if self.mount.metadata_csum {
            let has_high = u16le(&raw, 0x80) >= 4;
            let expected = u32::from(u16le(&raw, 0x7c))
                | if has_high {
                    u32::from(u16le(&raw, 0x82)) << 16
                } else {
                    0
                };
            raw[0x7c..0x7e].fill(0);
            if has_high {
                raw[0x82..0x84].fill(0);
            }
            let seed = crc32c(
                crc32c(self.mount.checksum_seed, &number.to_le_bytes()),
                &generation.to_le_bytes(),
            );
            let checksum = crc32c(seed, &raw);
            if (if has_high {
                checksum
            } else {
                checksum & 0xffff
            }) != expected
            {
                return Err(Error::Checksum);
            }
        }
        let flags = u32le(&raw, 0x20);
        // Extents, directory index, and flags with no effect on reading.
        if flags & !(0x80000 | 0x1000 | 0xf8) != 0 {
            return Err(Error::UnsupportedInode);
        }
        let mode = u16le(&raw, 0);
        let blocks = u64::from(u32le(&raw, 0x1c)) | (u64::from(u16le(&raw, 0x74)) << 32);
        let data: [u8; 60] = raw[0x28..0x64].try_into().unwrap();
        Ok(Inode {
            metadata: Metadata {
                inode: number,
                mode,
                size: u64::from(u32le(&raw, 4)) | (u64::from(u32le(&raw, 0x6c)) << 32),
                uid: u32::from(u16le(&raw, 2)) | (u32::from(u16le(&raw, 0x78)) << 16),
                gid: u32::from(u16le(&raw, 0x18)) | (u32::from(u16le(&raw, 0x7a)) << 16),
                rdev: if matches!(mode & 0xf000, 0x2000 | 0x6000) {
                    // EXT4 uses the first word for legacy 8:8 device IDs
                    // and the second word for the generic Linux encoding.
                    let old = u32le(&data, 0);
                    if old == 0 { u32le(&data, 4) } else { old }
                } else {
                    0
                },
                links: u16le(&raw, 0x1a),
                blocks,
                atime: inode_time(&raw, 0x08, 0x8c),
                mtime: inode_time(&raw, 0x10, 0x88),
                ctime: inode_time(&raw, 0x0c, 0x84),
            },
            generation,
            flags,
            data,
        })
    }

    fn physical_block(&mut self, inode: &Inode, logical: u32) -> Result<Option<u64>, Error> {
        self.physical_run(inode, logical).map(|(block, _)| block)
    }

    /// Resolve `logical` and the number of contiguous blocks sharing the same
    /// physical run (or hole/unwritten run) in the validated extent leaf.
    fn physical_run(&mut self, inode: &Inode, logical: u32) -> Result<(Option<u64>, u32), Error> {
        if inode.flags & 0x80000 == 0 {
            return Err(Error::UnsupportedLayout);
        }
        let mut disk_node = [0; BLOCK];
        let mut depth = u16le(&inode.data, 6);
        if depth > 5 {
            return Err(Error::UnsupportedLayout);
        }
        let mut child = None;
        loop {
            let node = if let Some(block) = child {
                self.read(block * BLOCK as u64, &mut disk_node)?;
                &disk_node[..]
            } else {
                &inode.data[..]
            };
            let count = usize::from(u16le(node, 2));
            let max = usize::from(u16le(node, 4));
            let tail = 12 + max * 12;
            let checksum = child.is_some() && self.mount.metadata_csum;
            if u16le(node, 0) != 0xf30a
                || u16le(node, 6) != depth
                || count > max
                || max == 0
                || tail + if checksum { 4 } else { 0 } > node.len()
                || (count == 0 && (depth != 0 || child.is_some()))
            {
                return Err(Error::CorruptMetadata);
            }
            if checksum && crc32c(self.inode_seed(inode), &node[..tail]) != u32le(node, tail) {
                return Err(Error::Checksum);
            }
            let mut previous_end = 0u64;
            let mut found = None;
            let mut run_blocks = 1u32;
            let mut matched_leaf = false;
            let mut next_extent_start = None;
            let target = u64::from(logical);
            for i in 0..count {
                let pos = 12 + i * 12;
                let first = u64::from(u32le(node, pos));
                if first < previous_end {
                    return Err(Error::CorruptMetadata);
                }
                if depth != 0 {
                    let block =
                        u64::from(u32le(node, pos + 4)) | (u64::from(u16le(node, pos + 8)) << 32);
                    if block == 0 || block >= self.mount.blocks {
                        return Err(Error::CorruptMetadata);
                    }
                    previous_end = first + 1;
                    if first <= target {
                        found = Some(block);
                    }
                } else {
                    let raw_length = u64::from(u16le(node, pos + 4));
                    let unwritten = raw_length > 32768;
                    let length = if unwritten {
                        raw_length - 32768
                    } else {
                        raw_length
                    };
                    let block =
                        u64::from(u32le(node, pos + 8)) | (u64::from(u16le(node, pos + 6)) << 32);
                    if length == 0
                        || first + length > u64::from(u32::MAX) + 1
                        || block == 0
                        || block + length > self.mount.blocks
                    {
                        return Err(Error::CorruptMetadata);
                    }
                    previous_end = first + length;
                    if (first..previous_end).contains(&target) {
                        matched_leaf = true;
                        run_blocks = (previous_end - target).min(u64::from(u32::MAX)) as u32;
                        if !unwritten {
                            found = Some(block + target - first);
                        }
                    } else if first > target && next_extent_start.is_none() {
                        next_extent_start = Some(first);
                    }
                }
            }
            if depth == 0 {
                if !matched_leaf && let Some(next_first) = next_extent_start {
                    run_blocks = (next_first - target).min(u64::from(u32::MAX)) as u32;
                }
                return Ok((found, run_blocks.max(1)));
            }
            if found.is_none() {
                return Ok((None, 1));
            }
            child = found;
            depth -= 1;
        }
    }

    fn directory_limit(
        &self,
        inode: &Inode,
        logical: u32,
        data: &[u8; BLOCK],
    ) -> Result<usize, Error> {
        if logical == 0 && inode.flags & 0x1000 != 0 {
            // One-level HTree root contains dot entries and a leaf index.
            let limit = usize::from(u16le(data, 32));
            let count = usize::from(u16le(data, 34));
            let tail = 32 + limit * 8;
            if u16le(data, 4) != 12
                || usize::from(u16le(data, 16)) != BLOCK - 12
                || u32le(data, 24) != 0
                || data[29] != 8
                || data[31] != 0
                || limit != (BLOCK - 32 - if self.mount.metadata_csum { 8 } else { 0 }) / 8
                || count == 0
                || count > limit
            {
                return Err(Error::CorruptMetadata);
            }
            if self.mount.metadata_csum {
                let prefix = crc32c(self.inode_seed(inode), &data[..32 + count * 8]);
                let reserved = crc32c(prefix, &data[tail..tail + 4]);
                if crc32c(reserved, &[0; 4]) != u32le(data, tail + 4) {
                    return Err(Error::Checksum);
                }
            }
            if data[30] != 0 {
                return Err(Error::UnsupportedLayout);
            }
            let leaves = inode.metadata.size / BLOCK as u64 - 1;
            let mut seen = 0u64;
            for entry in 0..count {
                let block = u64::from(u32le(data, 36 + entry * 8) & 0x0fff_ffff);
                if block == 0 || block > leaves || seen & (1 << (block - 1)) != 0 {
                    return Err(Error::CorruptMetadata);
                }
                seen |= 1 << (block - 1);
            }
            if count as u64 != leaves {
                return Err(Error::CorruptMetadata);
            }
            return Ok(BLOCK);
        }
        if !self.mount.metadata_csum {
            return Ok(BLOCK);
        }
        let tail = &data[BLOCK - 12..];
        if u32le(tail, 0) != 0 || u16le(tail, 4) != 12 || tail[6] != 0 || tail[7] != 0xde {
            return Err(Error::CorruptMetadata);
        }
        if crc32c(self.inode_seed(inode), &data[..BLOCK - 12]) != u32le(tail, 8) {
            return Err(Error::Checksum);
        }
        Ok(BLOCK - 12)
    }

    // 这里的 offset 是目录文件内的字节位置。目录记录可变长，跳过一个名字
    // 仍要按盘面记录长度推进，不能用已经返回的文件个数推算重读位置。
    fn walk_directory(
        &mut self,
        inode: &Inode,
        mut offset: u64,
        mut visit: impl FnMut(DirEntry<'_>) -> bool,
    ) -> Result<u64, Error> {
        if !inode.metadata.is_directory() {
            return Err(Error::NotDirectory);
        }
        let size = inode.metadata.size;
        if size == 0 || !size.is_multiple_of(BLOCK as u64) || size > BLOCK as u64 * 64 {
            return Err(Error::UnsupportedLayout);
        }
        if offset > size {
            return Err(Error::InvalidPath);
        }
        let mut data = [0; BLOCK];
        for logical in (offset / BLOCK as u64) as u32..(size / BLOCK as u64) as u32 {
            let physical = self
                .physical_block(inode, logical)?
                .ok_or(Error::CorruptMetadata)?;
            self.read(physical * BLOCK as u64, &mut data)?;
            let limit = self.directory_limit(inode, logical, &data)?;
            let start = u64::from(logical) * BLOCK as u64;
            let mut cursor = 0;
            while cursor < limit {
                if limit - cursor < 8 {
                    return Err(Error::CorruptMetadata);
                }
                let number = u32le(&data, cursor);
                let record = usize::from(u16le(&data, cursor + 4));
                let length = usize::from(data[cursor + 6]);
                let kind = data[cursor + 7];
                if record < 8
                    || !record.is_multiple_of(4)
                    || record > limit - cursor
                    || length > record - 8
                    || number > self.mount.inodes
                {
                    return Err(Error::CorruptMetadata);
                }
                let next = if cursor + record < limit {
                    start + (cursor + record) as u64
                } else {
                    start + BLOCK as u64
                };
                if number != 0 {
                    let name = &data[cursor + 8..cursor + 8 + length];
                    if name.is_empty() || name.contains(&0) || name.contains(&b'/') || kind > 7 {
                        return Err(Error::CorruptMetadata);
                    }
                    if start + cursor as u64 >= offset
                        && !visit(DirEntry {
                            inode: number,
                            kind,
                            name,
                            next,
                        })
                    {
                        return Ok(start + cursor as u64);
                    }
                }
                cursor += record;
            }
            offset = start + BLOCK as u64;
        }
        Ok(size)
    }

    fn find(&mut self, directory: &Inode, name: &[u8]) -> Result<u32, Error> {
        let mut found = None;
        // Continue checking the full block(s) through a matching entry.
        self.walk_directory(directory, 0, |entry| {
            if entry.name == name {
                found = Some(entry.inode);
            }
            true
        })?;
        found.ok_or(Error::NotFound)
    }

    pub fn resolve(&mut self, base: u32, path: &str, follow: bool) -> Result<Metadata, Error> {
        // 相对路径从指定目录开始。最后一级是否跟随符号链接由具体文件操作决定。
        if path.is_empty() || path.len() > 4096 || path.contains('\0') {
            return Err(Error::InvalidPath);
        }
        let mut pending = [0; 4096];
        let mut length = path.len();
        pending[..length].copy_from_slice(path.as_bytes());
        let mut directory = if path.starts_with('/') { ROOT } else { base };
        let mut cursor = 0;
        let mut links = 0;
        let mut target = [0; 4096];
        loop {
            let mut end = cursor;
            while end < length && pending[end] != b'/' {
                end += 1;
            }
            if end == cursor {
                if cursor == length {
                    let metadata = self.metadata(directory)?;
                    return metadata
                        .is_directory()
                        .then_some(metadata)
                        .ok_or(Error::NotDirectory);
                }
                cursor += 1;
                continue;
            }
            let name = &pending[cursor..end];
            if name.len() > 255 {
                return Err(Error::InvalidPath);
            }
            let parent = self.inode(directory)?;
            let number = self.find(&parent, name)?;
            let node = self.inode(number)?;
            if node.metadata.is_symlink() && (follow || end < length) {
                links += 1;
                if links > 40 {
                    return Err(Error::SymlinkLoop);
                }
                let space = target.len() - (length - end);
                let size = self.link_data(&node, &mut target[..space])?;
                pending.copy_within(end..length, size);
                pending[..size].copy_from_slice(&target[..size]);
                length = size + length - end;
                cursor = 0;
                if pending[0] == b'/' {
                    directory = ROOT;
                }
                continue;
            }
            if end == length {
                return Ok(node.metadata);
            }
            directory = number;
            cursor = end + 1;
        }
    }

    #[allow(dead_code)] // Used by the optional writable workspace.
    pub fn inode_limit(&self) -> u32 {
        self.mount.inodes
    }

    #[allow(dead_code)]
    pub fn child(&mut self, parent: u32, name: &[u8]) -> Result<Metadata, Error> {
        let directory = self.inode(parent)?;
        let number = self.find(&directory, name)?;
        self.metadata(number)
    }

    #[allow(dead_code)]
    pub fn read_link(&mut self, inode: u32, output: &mut [u8]) -> Result<usize, Error> {
        let node = self.inode(inode)?;
        self.link_data(&node, output)
    }

    fn link_data(&mut self, node: &Inode, output: &mut [u8]) -> Result<usize, Error> {
        if !node.metadata.is_symlink() {
            return Err(Error::InvalidPath);
        }
        let size = usize::try_from(node.metadata.size).map_err(|_| Error::InvalidPath)?;
        if size == 0 || size > output.len() {
            return Err(Error::InvalidPath);
        }
        if node.flags & 0x80000 == 0 && size <= node.data.len() {
            output[..size].copy_from_slice(&node.data[..size]);
        } else {
            self.read_data(node, 0, &mut output[..size])?;
        }
        if output[..size].contains(&0) {
            return Err(Error::InvalidPath);
        }
        Ok(size)
    }

    pub fn metadata(&mut self, inode: u32) -> Result<Metadata, Error> {
        Ok(self.inode(inode)?.metadata)
    }

    #[allow(dead_code)] // Used by the disk-suite pagers.
    pub(crate) fn mapped_file(&mut self, inode: u32) -> Result<MappedFile, Error> {
        let inode = self.inode(inode)?;
        if !inode.metadata.is_file() {
            return Err(Error::NotRegularFile);
        }
        Ok(MappedFile {
            mount: self.mount,
            inode,
        })
    }

    #[allow(dead_code)] // Consumed by VFS callers and host tests.
    pub fn read_directory(
        &mut self,
        inode: u32,
        offset: u64,
        visit: impl FnMut(DirEntry<'_>) -> bool,
    ) -> Result<u64, Error> {
        let directory = self.inode(inode)?;
        self.walk_directory(&directory, offset, visit)
    }

    #[allow(dead_code)] // Consumed by VFS callers and host tests.
    pub fn read_file_at(
        &mut self,
        inode: u32,
        offset: u64,
        output: &mut [u8],
    ) -> Result<usize, Error> {
        let node = self.inode(inode)?;
        if !node.metadata.is_file() {
            return Err(Error::NotRegularFile);
        }
        self.read_data(&node, offset, output)
    }

    fn read_data(&mut self, inode: &Inode, offset: u64, output: &mut [u8]) -> Result<usize, Error> {
        // 按文件长度裁剪请求，越过文件尾时返回零字节。文件内部的空洞仍计入读取长度。
        let count = inode
            .metadata
            .size
            .saturating_sub(offset)
            .min(output.len() as u64) as usize;
        let mut done = 0;
        while done < count {
            let position = offset + done as u64;
            let block =
                u32::try_from(position / BLOCK as u64).map_err(|_| Error::UnsupportedLayout)?;
            let within = (position % BLOCK as u64) as usize;
            let (physical, run_blocks) = self.physical_run(inode, block)?;
            let run_bytes = usize::try_from(u64::from(run_blocks) * BLOCK as u64)
                .unwrap_or(usize::MAX)
                .saturating_sub(within);
            let span = run_bytes.min(count - done);
            let part = &mut output[done..done + span];
            if let Some(physical) = physical {
                self.read(physical * BLOCK as u64 + within as u64, part)?;
            } else {
                part.fill(0);
            }
            done += span;
        }
        Ok(count)
    }

    pub fn read_file(&mut self, path: &str, output: &mut [u8]) -> Result<(u32, usize), Error> {
        if !path.starts_with('/')
            || path.ends_with('/')
            || path[1..]
                .split('/')
                .any(|part| part.is_empty() || part == "." || part == "..")
        {
            return Err(Error::InvalidPath);
        }
        let metadata = self.resolve(ROOT, path, true)?;
        if !metadata.is_file() {
            return Err(Error::NotRegularFile);
        }
        if metadata.size > output.len() as u64 {
            return Err(Error::BufferTooSmall);
        }
        let count = self.read_file_at(metadata.inode, 0, output)?;
        Ok((metadata.inode, count))
    }
}

#[cfg(test)]
mod checksum_tests {
    use super::crc32c;

    #[test]
    fn crc32c_known_vector_and_incremental_seed() {
        assert_eq!(!crc32c(!0, b"123456789"), 0xe306_9283);
        let seed = crc32c(!0, b"1234");
        assert_eq!(!crc32c(seed, b"56789"), 0xe306_9283);
    }
}
