// SPDX-License-Identifier: GPL-3.0-only
//! Independent sparse RAM block devices (/dev/ram0..3, Linux `brd` major 1).
//!
//! `/dev/ram0` lazily initializes a valid FAT32 volume for Basic mount/umount tests.
//! `/dev/ram1..3` are blank sparse RAM block devices with zero heap allocation until
//! accessed. When the primary VirtIO disk has no MBR partition 2, the device layer
//! exposes a compatibility symlink `/dev/vda2 -> ram0` without altering or masking
//! any real primary disk partition.
use super::blocks::DeviceNumber;
use super::{
    EBUSY, EFAULT, EINVAL, EIO, EROFS, FileState, MAX_RW_COUNT, Metadata, Result, User, ext4, rtc,
};
use alloc::vec::Vec;
use core::cell::RefMut;

const ENOSPC: isize = -28;
const ENOTTY: isize = -25;

pub(super) const COUNT: usize = 4;
pub(super) const SLOTS: usize = COUNT + 1;
pub(super) const FIRST: u32 = super::loopdev::FIRST - SLOTS as u32;
pub(super) const ALIAS_INODE: u32 = FIRST + COUNT as u32;

/// Standard Linux RAM disk block major (Documentation/admin-guide/devices.txt).
pub(super) const RAMDISK_MAJOR: u32 = 1;

const NAMES: [&[u8]; COUNT] = [b"ram0", b"ram1", b"ram2", b"ram3"];
const PATHS: [&[u8]; COUNT] = [b"/dev/ram0", b"/dev/ram1", b"/dev/ram2", b"/dev/ram3"];

pub(super) const SECTOR_BYTES: usize = 512;
pub(super) const CAPACITY_BYTES: u64 = 64 * 1024 * 1024;
const TOTAL_SECTORS: u32 = (CAPACITY_BYTES / SECTOR_BYTES as u64) as u32;

/// Cap resident non-zero sectors at 512 KiB so the device stays well within
/// LoongArch's 2 MiB kernel heap while providing a 64 MiB sparse FAT32 volume.
const MAX_RESIDENT_SECTORS: usize = 1024;

// FAT32 on-disk geometry (64 MiB, 512 B/sector, 1 sector/cluster -> 129,022 clusters).
const RESERVED_SECTORS: u16 = 32;
const FAT_COPIES: u8 = 2;
const FAT_SECTORS: u32 = 1_009;
const FIRST_DATA_SECTOR: u32 = RESERVED_SECTORS as u32 + FAT_COPIES as u32 * FAT_SECTORS;
const CLUSTER_COUNT: u32 = TOTAL_SECTORS - FIRST_DATA_SECTOR;
const ROOT_CLUSTER: u32 = 2;
const FSINFO_SECTOR: u16 = 1;
const BACKUP_BOOT_SECTOR: u16 = 6;
const VOLUME_SERIAL: u32 = 0x4e4c_3332;

const _: () = {
    assert!(TOTAL_SECTORS == 131_072);
    assert!(FIRST_DATA_SECTOR < TOTAL_SECTORS);
    assert!(CLUSTER_COUNT >= 65_525);
    assert!((CLUSTER_COUNT as u64 + 2) * 4 <= FAT_SECTORS as u64 * SECTOR_BYTES as u64);
};

const BLKROSET: u32 = 0x125d;
const BLKROGET: u32 = 0x125e;
const BLKGETSIZE: u32 = 0x1260;
const BLKFLSBUF: u32 = 0x1261;
const BLKSSZGET: u32 = 0x1268;
const BLKBSZGET: u32 = 0x8008_1270;
const BLKGETSIZE64: u32 = 0x8008_1272;

pub(super) fn index_of(inode: u32) -> Option<usize> {
    (FIRST..FIRST + COUNT as u32)
        .contains(&inode)
        .then(|| (inode - FIRST) as usize)
}

pub(super) fn device_number(inode: u32) -> Option<DeviceNumber> {
    let minor = index_of(inode)? as u32;
    Some(DeviceNumber {
        major: RAMDISK_MAJOR,
        minor,
    })
}

pub(super) fn is_device(inode: u32) -> bool {
    index_of(inode).is_some()
}

pub(super) fn is_alias(inode: u32) -> bool {
    inode == ALIAS_INODE
}

pub(super) fn find_block(number: (u32, u32)) -> Option<u32> {
    if number.0 == RAMDISK_MAJOR && (number.1 as usize) < COUNT {
        Some(FIRST + number.1)
    } else {
        None
    }
}

pub(super) fn path(inode: u32) -> Option<&'static [u8]> {
    if inode == ALIAS_INODE {
        Some(b"/dev/vda2")
    } else {
        index_of(inode).map(|idx| PATHS[idx])
    }
}

pub(super) fn alias_target() -> &'static [u8] {
    b"ram0"
}

pub(super) fn entries(out: &mut [Option<rtc::DeviceEntry>], has_real_vda2: bool) {
    debug_assert_eq!(out.len(), SLOTS);
    for (idx, slot) in out[..COUNT].iter_mut().enumerate() {
        *slot = Some((FIRST + idx as u32, 6, NAMES[idx]));
    }
    out[COUNT] = (!has_real_vda2).then_some((ALIAS_INODE, 10, b"vda2"));
}

pub(super) fn metadata(inode: u32, read_only: bool, has_real_vda2: bool) -> Option<Metadata> {
    if let Some(number) = device_number(inode) {
        Some(Metadata {
            mode: if read_only { 0o060400 } else { 0o060600 },
            rdev: number.encoded(),
            ..rtc::metadata(inode)
        })
    } else if inode == ALIAS_INODE && !has_real_vda2 {
        Some(Metadata {
            mode: 0o120777,
            size: alias_target().len() as u64,
            rdev: 0,
            ..rtc::metadata(inode)
        })
    } else {
        None
    }
}

pub(super) fn seek(current: u64, delta: i64, whence: usize) -> Result<u64> {
    let base = match whence {
        0 => 0,
        1 => current,
        2 => CAPACITY_BYTES,
        _ => return Err(EINVAL),
    };
    base.checked_add_signed(delta)
        .filter(|&n| n <= CAPACITY_BYTES && n <= i64::MAX as u64)
        .ok_or(EINVAL)
}

pub(super) struct RamDisk {
    auto_fat32: bool,
    initialized: bool,
    read_only: bool,
    index: Vec<(u32, u16)>,
    pool: Vec<[u8; SECTOR_BYTES]>,
    free: Vec<u16>,
}

impl RamDisk {
    pub(super) const fn new(auto_fat32: bool) -> Self {
        Self {
            auto_fat32,
            initialized: false,
            read_only: false,
            index: Vec::new(),
            pool: Vec::new(),
            free: Vec::new(),
        }
    }

    pub(super) fn reset(&mut self) {
        self.initialized = false;
        self.read_only = false;
        self.index.clear();
        self.pool.clear();
        self.free.clear();
    }

    pub(super) fn read_only(&self) -> bool {
        self.read_only
    }

    pub(super) fn writable(&self) -> bool {
        !self.read_only
    }

    #[cfg(test)]
    pub(super) fn resident_sectors(&self) -> usize {
        self.index.len()
    }

    fn ensure_formatted(&mut self) -> core::result::Result<(), ext4::Error> {
        if !self.auto_fat32 || self.initialized {
            return Ok(());
        }
        self.format_fat32()?;
        self.initialized = true;
        Ok(())
    }

    fn format_fat32(&mut self) -> core::result::Result<(), ext4::Error> {
        // Sector 0 & backup sector 6: FAT32 Boot Sector / BPB.
        let mut bpb = [0u8; SECTOR_BYTES];
        bpb[0..3].copy_from_slice(&[0xeb, 0x58, 0x90]);
        bpb[3..11].copy_from_slice(b"NAILONG ");
        bpb[11..13].copy_from_slice(&(SECTOR_BYTES as u16).to_le_bytes());
        bpb[13] = 1; // BPB_SecPerClus
        bpb[14..16].copy_from_slice(&RESERVED_SECTORS.to_le_bytes());
        bpb[16] = FAT_COPIES;
        bpb[21] = 0xf8; // BPB_Media (fixed disk)
        bpb[24..26].copy_from_slice(&63u16.to_le_bytes());
        bpb[26..28].copy_from_slice(&255u16.to_le_bytes());
        bpb[32..36].copy_from_slice(&TOTAL_SECTORS.to_le_bytes());
        bpb[36..40].copy_from_slice(&FAT_SECTORS.to_le_bytes());
        bpb[44..48].copy_from_slice(&ROOT_CLUSTER.to_le_bytes());
        bpb[48..50].copy_from_slice(&FSINFO_SECTOR.to_le_bytes());
        bpb[50..52].copy_from_slice(&BACKUP_BOOT_SECTOR.to_le_bytes());
        bpb[64] = 0x80; // BS_DrvNum
        bpb[66] = 0x29; // BS_BootSig
        bpb[67..71].copy_from_slice(&VOLUME_SERIAL.to_le_bytes());
        bpb[71..82].copy_from_slice(b"NO NAME    ");
        bpb[82..90].copy_from_slice(b"FAT32   ");
        bpb[510..512].copy_from_slice(&[0x55, 0xaa]);

        // Sector 1 & backup sector 7: FAT32 FSInfo.
        let mut fsinfo = [0u8; SECTOR_BYTES];
        fsinfo[0..4].copy_from_slice(&0x4161_5252u32.to_le_bytes());
        fsinfo[484..488].copy_from_slice(&0x6141_7272u32.to_le_bytes());
        fsinfo[488..492].copy_from_slice(&(CLUSTER_COUNT - 1).to_le_bytes());
        fsinfo[492..496].copy_from_slice(&(ROOT_CLUSTER + 1).to_le_bytes());
        fsinfo[508..512].copy_from_slice(&0xaa55_0000u32.to_le_bytes());

        // First sector of FAT1 and FAT2: media descriptor, EOC, and root cluster EOC.
        let mut fat_head = [0u8; SECTOR_BYTES];
        fat_head[0..4].copy_from_slice(&0x0fff_fff8u32.to_le_bytes());
        fat_head[4..8].copy_from_slice(&0x0fff_ffffu32.to_le_bytes());
        fat_head[8..12].copy_from_slice(&0x0fff_ffffu32.to_le_bytes());

        self.store_sector(0, &bpb)?;
        self.store_sector(u32::from(FSINFO_SECTOR), &fsinfo)?;
        self.store_sector(u32::from(BACKUP_BOOT_SECTOR), &bpb)?;
        self.store_sector(u32::from(BACKUP_BOOT_SECTOR + FSINFO_SECTOR), &fsinfo)?;
        for copy in 0..u32::from(FAT_COPIES) {
            self.store_sector(u32::from(RESERVED_SECTORS) + copy * FAT_SECTORS, &fat_head)?;
        }
        Ok(())
    }

    fn load_sector(&self, sector: u32, dst: &mut [u8; SECTOR_BYTES]) {
        match self.index.binary_search_by_key(&sector, |&(s, _)| s) {
            Ok(pos) => {
                let slot = usize::from(self.index[pos].1);
                dst.copy_from_slice(&self.pool[slot]);
            }
            Err(_) => dst.fill(0),
        }
    }

    fn store_sector(
        &mut self,
        sector: u32,
        data: &[u8; SECTOR_BYTES],
    ) -> core::result::Result<(), ext4::Error> {
        if sector >= TOTAL_SECTORS {
            return Err(ext4::Error::CorruptMetadata);
        }
        let all_zero = data.iter().all(|&b| b == 0);
        match self.index.binary_search_by_key(&sector, |&(s, _)| s) {
            Ok(pos) => {
                let slot = self.index[pos].1;
                if all_zero {
                    self.index.remove(pos);
                    if self.free.try_reserve(1).is_ok() {
                        self.free.push(slot);
                    }
                } else {
                    self.pool[usize::from(slot)].copy_from_slice(data);
                }
                Ok(())
            }
            Err(pos) => {
                if all_zero {
                    return Ok(());
                }
                if self.index.len() >= MAX_RESIDENT_SECTORS {
                    return Err(ext4::Error::Io);
                }
                self.index.try_reserve(1).map_err(|_| ext4::Error::Io)?;
                let slot = if let Some(reused) = self.free.pop() {
                    self.pool[usize::from(reused)].copy_from_slice(data);
                    reused
                } else {
                    if self.pool.len() >= MAX_RESIDENT_SECTORS {
                        return Err(ext4::Error::Io);
                    }
                    self.pool.try_reserve(1).map_err(|_| ext4::Error::Io)?;
                    let slot = self.pool.len() as u16;
                    self.pool.push(*data);
                    slot
                };
                self.index.insert(pos, (sector, slot));
                Ok(())
            }
        }
    }

    fn read_bytes(
        &mut self,
        offset: u64,
        output: &mut [u8],
    ) -> core::result::Result<(), ext4::Error> {
        let end = offset
            .checked_add(output.len() as u64)
            .ok_or(ext4::Error::CorruptMetadata)?;
        if end > CAPACITY_BYTES {
            return Err(ext4::Error::CorruptMetadata);
        }
        self.ensure_formatted()?;
        let mut done = 0usize;
        let mut sector_buf = [0u8; SECTOR_BYTES];
        while done < output.len() {
            let pos = offset + done as u64;
            let sector = (pos / SECTOR_BYTES as u64) as u32;
            let within = (pos % SECTOR_BYTES as u64) as usize;
            let count = (SECTOR_BYTES - within).min(output.len() - done);
            self.load_sector(sector, &mut sector_buf);
            output[done..done + count].copy_from_slice(&sector_buf[within..within + count]);
            done += count;
        }
        Ok(())
    }

    fn write_sector_checked(
        &mut self,
        sector: u64,
        data: &[u8; SECTOR_BYTES],
    ) -> core::result::Result<(), ext4::Error> {
        if self.read_only {
            return Err(ext4::Error::Io);
        }
        if sector >= u64::from(TOTAL_SECTORS) {
            return Err(ext4::Error::CorruptMetadata);
        }
        self.ensure_formatted()?;
        self.store_sector(sector as u32, data)
    }
}

pub(super) struct RamDisks {
    disks: [RamDisk; COUNT],
}

impl RamDisks {
    pub(super) const fn new() -> Self {
        Self {
            disks: [
                RamDisk::new(true),
                RamDisk::new(false),
                RamDisk::new(false),
                RamDisk::new(false),
            ],
        }
    }

    pub(super) fn reset(&mut self) {
        for disk in &mut self.disks {
            disk.reset();
        }
    }

    pub(super) fn read_only(&self, inode: u32) -> bool {
        index_of(inode).is_some_and(|idx| self.disks[idx].read_only())
    }

    pub(super) fn writable(&self, inode: u32) -> bool {
        index_of(inode).is_some_and(|idx| self.disks[idx].writable())
    }

    #[cfg(test)]
    pub(super) fn resident_sectors(&self, idx: usize) -> usize {
        self.disks[idx].resident_sectors()
    }
}

pub(super) struct RamDiskMedia<'a> {
    disks: RefMut<'a, RamDisks>,
    index: usize,
}

impl<'a> RamDiskMedia<'a> {
    pub(super) fn new(disks: RefMut<'a, RamDisks>, inode: u32) -> Option<Self> {
        let index = index_of(inode)?;
        Some(Self { disks, index })
    }
}

impl ext4::ReadAt for RamDiskMedia<'_> {
    fn size_bytes(&self) -> u64 {
        CAPACITY_BYTES
    }

    fn read_at(&mut self, offset: u64, output: &mut [u8]) -> core::result::Result<(), ext4::Error> {
        self.disks.disks[self.index].read_bytes(offset, output)
    }

    fn can_write(&self) -> bool {
        self.disks.disks[self.index].writable()
    }

    fn write_sector(
        &mut self,
        sector: u64,
        data: &[u8; 512],
    ) -> core::result::Result<(), ext4::Error> {
        self.disks.disks[self.index].write_sector_checked(sector, data)
    }

    fn flush(&mut self) -> core::result::Result<(), ext4::Error> {
        Ok(())
    }
}

impl FileState {
    pub(super) fn ramdisk_ioctl<U: User>(
        &mut self,
        dev: u32,
        cmd: u32,
        arg: usize,
    ) -> Result<usize> {
        let idx = index_of(dev).ok_or(super::ENXIO)?;
        match cmd {
            BLKGETSIZE => {
                U::store(arg, &(CAPACITY_BYTES / SECTOR_BYTES as u64).to_le_bytes())?;
                Ok(0)
            }
            BLKGETSIZE64 => {
                U::store(arg, &CAPACITY_BYTES.to_le_bytes())?;
                Ok(0)
            }
            BLKSSZGET => {
                U::store(arg, &(SECTOR_BYTES as u32).to_le_bytes())?;
                Ok(0)
            }
            BLKBSZGET => {
                U::store(arg, &(super::ram::BLOCK as u64).to_le_bytes())?;
                Ok(0)
            }
            BLKROGET => {
                let ro = u32::from(self.ramdisk.borrow().disks[idx].read_only);
                U::store(arg, &ro.to_le_bytes())?;
                Ok(0)
            }
            BLKROSET => {
                let mut raw = [0u8; 4];
                U::load(arg, &mut raw)?;
                self.ramdisk.borrow_mut().disks[idx].read_only = i32::from_le_bytes(raw) != 0;
                Ok(0)
            }
            BLKFLSBUF => Ok(0),
            _ => Err(ENOTTY),
        }
    }

    pub(super) fn ramdisk_transfer<U: User>(
        &self,
        dev: u32,
        position: u64,
        ptr: usize,
        len: usize,
        write: bool,
    ) -> Result<usize> {
        let idx = index_of(dev).ok_or(super::ENXIO)?;
        if write && self.blocks.overlaps_mount(dev) {
            return Err(EBUSY);
        }
        let mut disks = self.ramdisk.borrow_mut();
        let disk = &mut disks.disks[idx];
        if write && disk.read_only {
            return Err(EROFS);
        }
        if len == 0 {
            return Ok(0);
        }
        if position >= CAPACITY_BYTES {
            return if write { Err(ENOSPC) } else { Ok(0) };
        }
        let len = len
            .min(MAX_RW_COUNT)
            .min((CAPACITY_BYTES - position) as usize);
        let mut sector = [0u8; SECTOR_BYTES];
        let mut done = 0usize;
        while done < len {
            let offset = position + done as u64;
            let start = (offset % SECTOR_BYTES as u64) as usize;
            let count = (SECTOR_BYTES - start).min(len - done);
            let mut step = || -> Result<()> {
                let addr = ptr.checked_add(done).ok_or(EFAULT)?;
                addr.checked_add(count).ok_or(EFAULT)?;
                if write {
                    if count != SECTOR_BYTES {
                        disk.read_bytes(offset - start as u64, &mut sector)
                            .map_err(|_| EIO)?;
                    }
                    U::load(addr, &mut sector[start..start + count])?;
                    disk.write_sector_checked(offset / SECTOR_BYTES as u64, &sector)
                        .map_err(|_| ENOSPC)
                } else {
                    disk.read_bytes(offset, &mut sector[..count])
                        .map_err(|_| EIO)?;
                    U::store(addr, &sector[..count])
                }
            };
            if let Err(error) = step() {
                return if done == 0 { Err(error) } else { Ok(done) };
            }
            done += count;
        }
        Ok(done)
    }

    #[cfg(test)]
    pub(crate) fn ramdisk_resident_sectors(&self) -> usize {
        self.ramdisk.borrow().resident_sectors(0)
    }
}
