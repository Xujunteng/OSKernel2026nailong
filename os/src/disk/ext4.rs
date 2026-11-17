//! Reused from team C: Xujunteng/OSKernel2026nailong@881fa4f5b7d1fdeb55b04516b2e002cdc16c8f4b, kernel/src/ext4.rs.
//! GPL-3.0-only; adapted 2026-11-17 for ch5 identity-mapped kernel RAM.
//! Small read-only EXT4 subset, independently implemented from Linux's on-disk
//! format documentation. Bare filesystem; 4 KiB blocks, 256-byte inodes,
//! linear directories and inode-resident extent leaves. No journal replay.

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
}

pub trait ReadAt {
    fn size_bytes(&self) -> u64;
    fn read_at(&mut self, offset: u64, output: &mut [u8]) -> Result<(), Error>;
}

fn u16le(data: &[u8], offset: usize) -> u16 {
    u16::from_le_bytes([data[offset], data[offset + 1]])
}

fn u32le(data: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(data[offset..offset + 4].try_into().unwrap())
}

fn crc32c(mut crc: u32, data: &[u8]) -> u32 {
    for byte in data {
        crc ^= u32::from(*byte);
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0x82f6_3b78 & 0u32.wrapping_sub(crc & 1));
        }
    }
    crc
}

struct Inode {
    number: u32,
    mode: u16,
    size: u64,
    generation: u32,
    extents: [u8; 60],
}

pub struct Ext4<'a, R> {
    disk: &'a mut R,
    blocks: u64,
    inodes: u32,
    inodes_per_group: u32,
    descriptor_size: usize,
    metadata_csum: bool,
    checksum_seed: u32,
}

impl<'a, R: ReadAt> Ext4<'a, R> {
    pub fn open(disk: &'a mut R) -> Result<Self, Error> {
        let mut sb = [0; 1024];
        disk.read_at(1024, &mut sb)?;
        if u16le(&sb, 0x38) != 0xef53 {
            return Err(Error::BadMagic);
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
        let blocks = u64::from(u32le(&sb, 4))
            | if incompat & 0x80 != 0 {
                u64::from(u32le(&sb, 0x150)) << 32
            } else {
                0
            };
        let inodes = u32le(&sb, 0);
        let inodes_per_group = u32le(&sb, 0x28);
        let blocks_per_group = u32le(&sb, 0x20);
        if blocks == 0
            || blocks > disk.size_bytes() / 4096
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
        crate::println!(
            "[ext4] offset=0 block_size=4096 inode_size=256 descriptor_size={} blocks={}",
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
        Ok(Self {
            disk,
            blocks,
            inodes,
            inodes_per_group,
            descriptor_size,
            metadata_csum,
            checksum_seed: crc32c(!0, &sb[0x68..0x78]),
        })
    }

    fn read(&mut self, offset: u64, output: &mut [u8]) -> Result<(), Error> {
        if offset
            .checked_add(output.len() as u64)
            .is_none_or(|end| end > self.blocks * 4096)
        {
            return Err(Error::CorruptMetadata);
        }
        self.disk.read_at(offset, output)
    }

    fn inode_seed(&self, inode: &Inode) -> u32 {
        crc32c(
            crc32c(self.checksum_seed, &inode.number.to_le_bytes()),
            &inode.generation.to_le_bytes(),
        )
    }

    fn inode(&mut self, number: u32) -> Result<Inode, Error> {
        if number == 0 || number > self.inodes {
            return Err(Error::BadInode);
        }
        let group = (number - 1) / self.inodes_per_group;
        let index = (number - 1) % self.inodes_per_group;
        let mut descriptor = [0; 64];
        self.read(
            4096 + u64::from(group) * self.descriptor_size as u64,
            &mut descriptor[..self.descriptor_size],
        )?;
        if self.metadata_csum {
            let expected = u16le(&descriptor, 0x1e);
            descriptor[0x1e..0x20].fill(0);
            let actual = crc32c(
                crc32c(self.checksum_seed, &group.to_le_bytes()),
                &descriptor[..self.descriptor_size],
            );
            if actual as u16 != expected {
                return Err(Error::Checksum);
            }
        }
        let table = u64::from(u32le(&descriptor, 8))
            | if self.descriptor_size == 64 {
                u64::from(u32le(&descriptor, 0x28)) << 32
            } else {
                0
            };
        let table_blocks = (u64::from(self.inodes_per_group) * 256).div_ceil(4096);
        if table == 0
            || table
                .checked_add(table_blocks)
                .is_none_or(|end| end > self.blocks)
        {
            return Err(Error::CorruptMetadata);
        }
        let mut raw = [0; 256];
        self.read(table * 4096 + u64::from(index) * 256, &mut raw)?;
        let generation = u32le(&raw, 0x64);
        if self.metadata_csum {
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
                crc32c(self.checksum_seed, &number.to_le_bytes()),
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
        // Indexed directories, symlinks, inline/encrypted data are deliberately
        // unsupported here; do not mistake their payload for a linear extent.
        if u32le(&raw, 0x20) != 0x80000 {
            return Err(Error::UnsupportedInode);
        }
        let mut extents = [0; 60];
        extents.copy_from_slice(&raw[0x28..0x64]);
        Ok(Inode {
            number,
            mode: u16le(&raw, 0),
            size: u64::from(u32le(&raw, 4)) | (u64::from(u32le(&raw, 0x6c)) << 32),
            generation,
            extents,
        })
    }

    fn physical_block(&self, inode: &Inode, logical: u32) -> Result<u64, Error> {
        let extents = &inode.extents;
        if u16le(extents, 0) != 0xf30a {
            return Err(Error::CorruptMetadata);
        }
        if u16le(extents, 6) != 0 {
            return Err(Error::UnsupportedLayout);
        }
        let count = usize::from(u16le(extents, 2));
        let max = usize::from(u16le(extents, 4));
        if count == 0 || count > max || max > 4 {
            return Err(Error::CorruptMetadata);
        }
        let mut previous_end = 0u64;
        let mut found = None;
        for index in 0..count {
            let pos = 12 + index * 12;
            let first = u64::from(u32le(extents, pos));
            let length = u64::from(u16le(extents, pos + 4));
            if length == 0 || length > 32768 {
                return Err(Error::UnsupportedLayout);
            }
            let physical =
                u64::from(u32le(extents, pos + 8)) | (u64::from(u16le(extents, pos + 6)) << 32);
            if first < previous_end
                || first + length > u64::from(u32::MAX) + 1
                || physical == 0
                || physical + length > self.blocks
            {
                return Err(Error::CorruptMetadata);
            }
            previous_end = first + length;
            if (first..first + length).contains(&u64::from(logical)) {
                found = Some(physical + u64::from(logical) - first);
            }
        }
        // This sample has neither holes nor unwritten extents.
        found.ok_or(Error::UnsupportedLayout)
    }

    fn find(&mut self, directory: &Inode, name: &[u8]) -> Result<u32, Error> {
        if directory.mode & 0xf000 != 0x4000 {
            return Err(Error::NotDirectory);
        }
        if directory.size == 0 || !directory.size.is_multiple_of(4096) || directory.size > 4096 * 64
        {
            return Err(Error::UnsupportedLayout);
        }
        let mut data = [0; 4096];
        for logical in 0..(directory.size / 4096) as u32 {
            let physical = self.physical_block(directory, logical)?;
            self.read(physical * 4096, &mut data)?;
            let limit = if self.metadata_csum {
                let tail = &data[4084..];
                if u32le(tail, 0) != 0 || u16le(tail, 4) != 12 || tail[6] != 0 || tail[7] != 0xde {
                    return Err(Error::CorruptMetadata);
                }
                if crc32c(self.inode_seed(directory), &data[..4084]) != u32le(tail, 8) {
                    return Err(Error::Checksum);
                }
                4084
            } else {
                4096
            };
            let mut cursor = 0;
            let mut matched = None;
            while cursor < limit {
                if limit - cursor < 8 {
                    return Err(Error::CorruptMetadata);
                }
                let number = u32le(&data, cursor);
                let record = usize::from(u16le(&data, cursor + 4));
                let length = usize::from(data[cursor + 6]);
                if record < 8
                    || !record.is_multiple_of(4)
                    || record > limit - cursor
                    || length > record - 8
                    || number > self.inodes
                {
                    return Err(Error::CorruptMetadata);
                }
                if number != 0 && &data[cursor + 8..cursor + 8 + length] == name {
                    matched = Some(number);
                }
                cursor += record;
            }
            if let Some(number) = matched {
                return Ok(number);
            }
        }
        Err(Error::NotFound)
    }

    pub fn read_file(&mut self, path: &str, output: &mut [u8]) -> Result<(u32, usize), Error> {
        if !path.starts_with('/') || path.ends_with('/') || path.len() > 4096 {
            return Err(Error::InvalidPath);
        }
        let mut inode = self.inode(2)?;
        for component in path[1..].split('/') {
            if component.is_empty()
                || component == "."
                || component == ".."
                || component.len() > 255
                || component.contains('\0')
            {
                return Err(Error::InvalidPath);
            }
            let number = self.find(&inode, component.as_bytes())?;
            inode = self.inode(number)?;
        }
        if inode.mode & 0xf000 != 0x8000 {
            return Err(Error::NotRegularFile);
        }
        if inode.size > output.len() as u64 {
            return Err(Error::BufferTooSmall);
        }
        let size = inode.size as usize;
        let mut data = [0; 4096];
        for (logical, chunk) in output[..size].chunks_mut(4096).enumerate() {
            let logical = u32::try_from(logical).map_err(|_| Error::UnsupportedLayout)?;
            let physical = self.physical_block(&inode, logical)?;
            self.read(physical * 4096, &mut data)?;
            chunk.copy_from_slice(&data[..chunk.len()]);
        }
        Ok((inode.number, size))
    }
}
