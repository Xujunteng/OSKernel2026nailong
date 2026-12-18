// SPDX-License-Identifier: GPL-3.0-only
//! VFS identities are reserved here, but exposed only for registered volumes.
use super::{Metadata, ReadAt, rtc};
#[cfg(target_arch = "riscv64")]
use crate::disk::{BlockHandle as Disk, block, open_block};
#[cfg(target_arch = "loongarch64")]
use crate::la_disk::{Disk, block, open_block};
#[cfg(test)]
use crate::{BlockImage as Disk, block};
use core::cell::RefCell;

pub(super) const COUNT: usize = 10;
pub(super) const FIRST: u32 = super::ramdisk::FIRST - COUNT as u32;
const PATHS: [&[u8]; COUNT] = [
    b"/dev/vda",
    b"/dev/vda1",
    b"/dev/vda2",
    b"/dev/vda3",
    b"/dev/vda4",
    b"/dev/vdb",
    b"/dev/vdb1",
    b"/dev/vdb2",
    b"/dev/vdb3",
    b"/dev/vdb4",
];
pub(super) use block::DeviceNumber;
type Volume = block::Volume<Disk>;
pub(super) struct Blocks {
    pub(super) mounted: Option<u32>,
    pub(super) ext2_mounted: Option<u32>,
    pub(super) root: u32,
    slots: [Option<RefCell<Volume>>; COUNT],
}
impl Blocks {
    pub(super) const fn new() -> Self {
        Self {
            mounted: None,
            ext2_mounted: None,
            root: FIRST,
            slots: [const { None }; COUNT],
        }
    }
    pub(super) fn discover(&mut self) {
        #[cfg(not(test))]
        for (base, unit) in [(0, block::Unit::Primary), (5, block::Unit::Auxiliary)] {
            for part in 0..5 {
                match open_block(unit, part) {
                    Ok(volume) => self.slots[base + part] = Some(RefCell::new(volume)),
                    Err(_) if part == 0 => break,
                    Err(_) => continue,
                }
            }
        }
    }
    pub(super) fn media_for(&self, dev: Option<u32>) -> Result<core::cell::RefMut<'_, Volume>> {
        Ok(self.volume(dev.ok_or(ENXIO)?).ok_or(ENXIO)?.borrow_mut())
    }
    pub(super) fn overlaps_mount(&self, dev: u32) -> bool {
        [self.mounted, self.ext2_mounted]
            .into_iter()
            .flatten()
            .any(|mounted| {
                if super::loopdev::is_loop(mounted)
                    || super::loopdev::is_loop(dev)
                    || super::ramdisk::is_device(mounted)
                    || super::ramdisk::is_device(dev)
                {
                    return mounted == dev;
                }
                let a = dev - FIRST;
                let b = mounted - FIRST;
                a / 5 == b / 5 && (a == b || a.is_multiple_of(5) || b.is_multiple_of(5))
            })
    }
    pub(super) fn has_primary_part2(&self) -> bool {
        self.slots[2].is_some()
    }
    fn volume(&self, inode: u32) -> Option<&RefCell<Volume>> {
        self.slots.get(inode.checked_sub(FIRST)? as usize)?.as_ref()
    }
    pub(super) fn path(&self, inode: u32) -> Option<&'static [u8]> {
        self.volume(inode)?;
        Some(PATHS[(inode - FIRST) as usize])
    }
    pub(super) fn entries(&self, out: &mut [Option<rtc::DeviceEntry>]) {
        for (i, slot) in out.iter_mut().enumerate() {
            let inode = FIRST + i as u32;
            *slot = self.path(inode).map(|path| (inode, 6, &path[5..]));
        }
    }
    pub(super) fn find(&self, number: (u32, u32)) -> Option<u32> {
        self.slots
            .iter()
            .position(|slot| {
                slot.as_ref().is_some_and(|v| {
                    let n = v.borrow().info().number;
                    (n.major, n.minor) == number
                })
            })
            .map(|i| FIRST + i as u32)
    }
    pub(super) fn writable(&self, inode: u32) -> bool {
        inode >= FIRST + 5 && self.volume(inode).is_some_and(|v| v.borrow().can_write())
    }
    pub(super) fn number(&self, dev: u32) -> Option<DeviceNumber> {
        Some(self.volume(dev)?.borrow().info().number)
    }
    pub(super) fn metadata(&self, inode: u32) -> Option<Metadata> {
        let number = self.number(inode)?;
        Some(Metadata {
            mode: if self.writable(inode) {
                0o060600
            } else {
                0o060400
            },
            rdev: number.encoded(),
            ..rtc::metadata(inode)
        })
    }
}

#[cfg(test)]
impl super::FileState {
    pub(crate) fn register_image(
        &mut self,
        unit: block::Unit,
        part: usize,
        image: Disk,
    ) -> core::result::Result<(), crate::ext4::Error> {
        let volume = block::Volume::open(image, unit, part)?;
        self.blocks.slots[unit.index() * 5 + part] = Some(RefCell::new(volume));
        Ok(())
    }
}

use super::{EFAULT, EINVAL, EIO, ENXIO, EROFS, MAX_RW_COUNT, Result, User};

impl Blocks {
    pub(super) fn capacity(&self, device: u32) -> Option<u64> {
        Some(self.volume(device)?.borrow().size_bytes())
    }
    pub(super) fn flush(&self, device: u32) -> Result<usize> {
        if self.writable(device) {
            self.volume(device)
                .ok_or(ENXIO)?
                .borrow_mut()
                .flush()
                .map_err(|_| EIO)?;
        }
        Ok(0)
    }
    pub(super) fn ioctl<U: User>(&self, device: u32, cmd: u32, arg: usize) -> Result<usize> {
        let bytes = self.capacity(device).ok_or(ENXIO)?;
        match cmd {
            0x1260 => U::store(arg, &(bytes / 512).to_le_bytes())?, // BLKGETSIZE
            0x80081272 => U::store(arg, &bytes.to_le_bytes())?,     // BLKGETSIZE64
            0x1268 => U::store(arg, &512u32.to_le_bytes())?,        // BLKSSZGET
            0x125e => U::store(arg, &u32::from(!self.writable(device)).to_le_bytes())?, // BLKROGET
            _ => return Err(-25),
        }
        Ok(0)
    }
    pub(super) fn transfer<U: User>(
        &self,
        device: u32,
        position: u64,
        ptr: usize,
        len: usize,
        write: bool,
    ) -> Result<usize> {
        if write && self.overlaps_mount(device) {
            return Err(super::EBUSY);
        }
        if write && !self.writable(device) {
            return Err(EROFS);
        }
        let mut disk = self.volume(device).ok_or(ENXIO)?.borrow_mut();
        if len == 0 {
            return Ok(0);
        }
        if position >= disk.size_bytes() {
            return if write { Err(-28) } else { Ok(0) };
        }
        let len = len
            .min(MAX_RW_COUNT)
            .min((disk.size_bytes() - position) as usize);
        let mut sector = [0; 512];
        let mut done = 0;
        while done < len {
            let offset = position + done as u64;
            let start = (offset % 512) as usize;
            let count = (512 - start).min(len - done);
            let mut step = || -> Result<()> {
                let addr = ptr.checked_add(done).ok_or(EFAULT)?;
                addr.checked_add(count).ok_or(EFAULT)?;
                if write {
                    if count != 512 {
                        disk.read_at(offset - start as u64, &mut sector)
                            .map_err(|_| EIO)?;
                    }
                    U::load(addr, &mut sector[start..start + count])?;
                    disk.write_sector(offset / 512, &sector).map_err(|_| EIO)
                } else {
                    disk.read_at(offset, &mut sector[..count])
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
    pub(super) fn seek(&self, device: u32, current: u64, delta: i64, whence: usize) -> Result<u64> {
        let size = self.capacity(device).ok_or(ENXIO)?;
        let base = match whence {
            0 => 0,
            1 => current,
            2 => size,
            _ => return Err(EINVAL),
        };
        base.checked_add_signed(delta)
            .filter(|&n| n <= size && n <= i64::MAX as u64)
            .ok_or(EINVAL)
    }
}

pub(super) enum FatMedia<'a> {
    Block(core::cell::RefMut<'a, Volume>),
    Loop(super::loopdev::LoopDisk),
    RamDisk(super::ramdisk::RamDiskMedia<'a>),
}

pub(crate) trait FileMedia: ReadAt {
    fn file_cache(&self) -> Option<super::ram::LoopCache> {
        None
    }
}

#[cfg(test)]
impl FileMedia for crate::Image {}
#[cfg(test)]
impl FileMedia for crate::BlockImage {}

impl FileMedia for FatMedia<'_> {
    fn file_cache(&self) -> Option<super::ram::LoopCache> {
        match self {
            Self::Loop(disk) => Some(disk.file_cache()),
            _ => None,
        }
    }
}

impl ReadAt for FatMedia<'_> {
    fn size_bytes(&self) -> u64 {
        match self {
            Self::Block(disk) => disk.size_bytes(),
            Self::Loop(disk) => disk.size_bytes(),
            Self::RamDisk(disk) => disk.size_bytes(),
        }
    }

    fn read_at(
        &mut self,
        offset: u64,
        output: &mut [u8],
    ) -> core::result::Result<(), super::ext4::Error> {
        match self {
            Self::Block(disk) => disk.read_at(offset, output),
            Self::Loop(disk) => disk.read_at(offset, output),
            Self::RamDisk(disk) => disk.read_at(offset, output),
        }
    }

    fn can_write(&self) -> bool {
        match self {
            Self::Block(disk) => disk.can_write(),
            Self::Loop(disk) => disk.can_write(),
            Self::RamDisk(disk) => disk.can_write(),
        }
    }

    fn write_sector(
        &mut self,
        sector: u64,
        data: &[u8; 512],
    ) -> core::result::Result<(), super::ext4::Error> {
        match self {
            Self::Block(disk) => disk.write_sector(sector, data),
            Self::Loop(disk) => disk.write_sector(sector, data),
            Self::RamDisk(disk) => disk.write_sector(sector, data),
        }
    }

    fn flush(&mut self) -> core::result::Result<(), super::ext4::Error> {
        match self {
            Self::Block(disk) => disk.flush(),
            Self::Loop(disk) => disk.flush(),
            Self::RamDisk(disk) => disk.flush(),
        }
    }
}
