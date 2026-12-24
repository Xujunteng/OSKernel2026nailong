// SPDX-License-Identifier: GPL-3.0-only
//! Stable block identities and bounded views of discovered VirtIO disks.
use super::ext4::{Error, Partition, ReadAt};

const SECTOR_BYTES: u64 = 512;
const VIRTIO_BLOCK_MAJOR: u32 = 252;
const MINORS_PER_DISK: u32 = 16;

#[derive(Clone, Copy, Debug)]
pub(crate) enum Unit {
    Primary,
    Auxiliary,
}

impl Unit {
    pub(crate) const fn index(self) -> usize {
        match self {
            Self::Primary => 0,
            Self::Auxiliary => 1,
        }
    }
}

/// One registered device number, shared by the block node and its mounts.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct DeviceNumber {
    pub major: u32,
    pub minor: u32,
}

impl DeviceNumber {
    /// Linux new_encode_dev, as used in VFS inode rdev.
    pub(crate) const fn encoded(self) -> u32 {
        (self.major << 8) | (self.minor & 0xff) | ((self.minor & !0xff) << 12)
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct BlockInfo {
    pub number: DeviceNumber,
    pub first_sector: u64,
    pub sectors: u64,
    pub writable: bool,
}

/// A whole disk (partition 0) or a validated primary MBR partition.
pub(crate) struct Volume<D> {
    disk: D,
    info: BlockInfo,
}

impl<D: ReadAt> Volume<D> {
    pub(crate) fn open(mut disk: D, unit: Unit, partition: usize) -> Result<Self, Error> {
        let (offset, bytes) = if partition == 0 {
            (0, disk.size_bytes())
        } else {
            let entry = Partition::read(&mut disk, partition)?.ok_or(Error::NotFound)?;
            (entry.offset, entry.bytes)
        };
        if bytes == 0 || !bytes.is_multiple_of(SECTOR_BYTES) {
            return Err(Error::CorruptMetadata);
        }
        let info = BlockInfo {
            number: DeviceNumber {
                major: VIRTIO_BLOCK_MAJOR,
                minor: MINORS_PER_DISK * unit.index() as u32 + partition as u32,
            },
            first_sector: offset / SECTOR_BYTES,
            sectors: bytes / SECTOR_BYTES,
            writable: disk.can_write(),
        };
        Ok(Self { disk, info })
    }

    pub(crate) const fn info(&self) -> BlockInfo {
        self.info
    }
}

impl<D: ReadAt> ReadAt for Volume<D> {
    fn size_bytes(&self) -> u64 {
        self.info.sectors * SECTOR_BYTES
    }

    fn can_write(&self) -> bool {
        self.info.writable
    }

    fn read_at(&mut self, offset: u64, bytes: &mut [u8]) -> Result<(), Error> {
        // 先检查分区相对范围，再加起始扇区偏移。长度溢出也视为越界，避免读到相邻分区。
        if offset
            .checked_add(bytes.len() as u64)
            .is_none_or(|end| end > self.size_bytes())
        {
            return Err(Error::CorruptMetadata);
        }
        self.disk
            .read_at(self.info.first_sector * SECTOR_BYTES + offset, bytes)
    }

    // 先在分区相对坐标下检查扇区号，最后才加设备起点。
    // 只读比赛盘和辅助卷共用这个入口，能读取设备并不代表允许写入。
    fn write_sector(&mut self, sector: u64, data: &[u8; 512]) -> Result<(), Error> {
        if !self.can_write() {
            return Err(Error::Io);
        }
        if sector >= self.info.sectors {
            return Err(Error::CorruptMetadata);
        }
        self.disk
            .write_sector(self.info.first_sector + sector, data)
    }

    fn flush(&mut self) -> Result<(), Error> {
        self.disk.flush()
    }
}

#[cfg(feature = "dual-block-probe")]
pub(crate) fn verify<D: ReadAt>(
    mut primary: Volume<D>,
    mut auxiliary: Volume<D>,
    mut partition: Volume<D>,
) -> Result<(), Error> {
    let part = partition.info();
    if primary.can_write()
        || primary.info().number.encoded() != 252 << 8
        || !auxiliary.can_write()
        || auxiliary.info().sectors != 4096
        || auxiliary.info().number.encoded() != (252 << 8) | 16
        || part.first_sector != 64
        || part.sectors != 128
        || part.number.encoded() != (252 << 8) | 17
    {
        return Err(Error::UnsupportedLayout);
    }
    let mut data = [0; 512];
    primary.read_at(0, &mut data)?;
    let original = data;
    if primary.write_sector(0, &original).is_ok()
        || partition.write_sector(part.sectors, &data).is_ok()
        || partition.read_at(partition.size_bytes(), &mut data).is_ok()
    {
        return Err(Error::CorruptMetadata);
    }
    partition.read_at(0, &mut data)?;
    const BEFORE: [u8; 512] = [0x5a; 512];
    const AFTER: [u8; 512] = [0xa5; 512];
    if data == BEFORE {
        partition.write_sector(0, &AFTER)?;
        partition.flush()?;
    } else if data != AFTER {
        // Only touch a disposable probe image with an expected initial marker.
        return Err(Error::UnsupportedLayout);
    }
    auxiliary.read_at(part.first_sector * SECTOR_BYTES, &mut data)?;
    if data != AFTER {
        return Err(Error::Io);
    }
    primary.read_at(0, &mut data)?;
    if data != original {
        return Err(Error::Io);
    }
    crate::println!(
        "[dual-block] verified primary {}:{} auxiliary {}:{} partition {}:{}",
        primary.info().number.major,
        primary.info().number.minor,
        auxiliary.info().number.major,
        auxiliary.info().number.minor,
        part.number.major,
        part.number.minor,
    );
    Ok(())
}
