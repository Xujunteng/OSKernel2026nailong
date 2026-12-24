// SPDX-License-Identifier: GPL-3.0-only
//! Character devices in the disk suite's pathname namespace.
use super::{EIO, FileState, Metadata, Result, User, ext4, procfs};
#[cfg(any(target_arch = "loongarch64", test))]
use super::{Ext4, ReadAt, errno};

pub(super) const DEV: u32 = procfs::FIRST - 1;
pub(super) const RTC0: u32 = DEV - 1;
pub(super) const NULL: u32 = RTC0 - 1;
pub(super) const ZERO: u32 = NULL - 1;
pub(super) const URANDOM: u32 = ZERO - 1;
pub(super) const DEVICE_SLOTS: usize = 4;

pub(crate) type EntropySource = fn(&mut [u8]) -> Result<usize>;

pub(super) fn is_memory_device(inode: u32) -> bool {
    matches!(inode, NULL | ZERO)
}
pub(super) const MAJOR: u32 = 254; // Local character-device assignment, minor 0.
const RTC_RD_TIME: u32 = 0x8024_7009; // _IOR('p', 9, struct rtc_time)
const ENOTTY: isize = -25;

#[derive(Clone, Copy)]
pub(super) struct Rtc {
    pub(super) directory: u32,
    pub(super) read_time: fn() -> Option<[u8; 36]>,
    pub(super) entropy: Option<EntropySource>,
}

pub(super) type DeviceEntry = (u32, u8, &'static [u8]);

impl Rtc {
    // Overlay character devices in an existing /dev or supply the directory.
    pub(super) fn entries(self, parent: u32) -> [Option<DeviceEntry>; DEVICE_SLOTS] {
        if parent == self.directory {
            [
                Some((RTC0, 2, b"rtc0")),
                Some((NULL, 2, b"null")),
                Some((ZERO, 2, b"zero")),
                self.entropy.map(|_| (URANDOM, 2, b"urandom".as_slice())),
            ]
        } else if parent == ext4::ROOT && self.directory == DEV {
            [Some((DEV, 4, b"dev")), None, None, None]
        } else {
            [None; DEVICE_SLOTS]
        }
    }
}

pub(super) fn device_number(inode: u32) -> Option<(u32, u32)> {
    match inode {
        RTC0 => Some((MAJOR, 0)),
        NULL => Some((1, 3)),
        ZERO => Some((1, 5)),
        URANDOM => Some((1, 9)),
        _ => None,
    }
}

impl FileState {
    // Only /dev/null and /dev/zero are independent of offsets and MMIO.
    // Use the same permission and notification guards on both architectures.
    #[cfg(any(target_arch = "loongarch64", target_arch = "riscv64", test))]
    pub(super) fn resident_device_allowed(
        &self,
        file: &super::OpenFile,
        len: usize,
        write: bool,
    ) -> bool {
        use super::{IO_BYTES, MAX_RW_COUNT, O_ASYNC, O_DIRECT, O_PATH, O_SYNC};
        if !file.device.is_some_and(is_memory_device)
            || file.flags & (O_PATH | O_ASYNC | O_DIRECT | O_SYNC) != 0
            || self.inotifies.has_watches()
            || self.fanotifies.guards_access()
            || self.dnotifies.has_watches()
        {
            return false;
        }
        if write {
            matches!(file.flags & 3, 1 | 2) && len <= MAX_RW_COUNT
        } else {
            file.device == Some(ZERO) && matches!(file.flags & 3, 0 | 2) && len <= IO_BYTES
        }
    }

    /// Call only after preflighting the complete buffer, including write
    /// sources ignored by /dev/null. No user references are needed.
    #[cfg(any(target_arch = "loongarch64", target_arch = "riscv64", test))]
    pub(crate) fn resident_device_fd(&self, fd: usize, len: usize, write: bool) -> bool {
        let Ok(entry) = self.fd(fd) else {
            return false;
        };
        let file = self.files[entry.slot()].as_ref().expect("open description");
        self.resident_device_allowed(file, len, write)
    }

    #[cfg(any(target_arch = "riscv64", target_arch = "loongarch64", test))]
    pub(crate) fn resident_device_io(&self, fd: usize, buf: &mut [u8], write: bool) -> bool {
        if !self.resident_device_fd(fd, buf.len(), write) {
            return false;
        }
        if !write {
            buf.fill(0);
        }
        true
    }

    pub(super) fn open_device(&self, node: Metadata, number: (u32, u32)) -> Result<u32> {
        if node.mode & 0xf000 == 0x6000 {
            return self
                .blocks
                .find(number)
                .or_else(|| super::loopdev::find_block(number))
                .or_else(|| super::ramdisk::find_block(number))
                .ok_or(super::ENXIO);
        }
        if let Some(ctl) = super::loopdev::find_char(number) {
            return Ok(ctl);
        }
        let devices = self.rtc.ok_or(super::ENXIO)?;
        if node.mode & 0xf000 != 0x2000 {
            return Err(super::ENXIO); // Block nodes require a registered block driver.
        }
        match number {
            (1, 3) => Ok(NULL),
            (1, 5) => Ok(ZERO),
            (1, 9) if devices.entropy.is_some() => Ok(URANDOM),
            (MAJOR, 0) => Ok(RTC0),
            _ => Err(super::ENXIO),
        }
    }

    #[cfg(any(target_arch = "loongarch64", test))]
    pub(crate) fn attach_rtc<R: ReadAt>(
        &mut self,
        fs: &mut Ext4<'_, R>,
        read_time: fn() -> Option<[u8; 36]>,
    ) -> Result<()> {
        self.rtc = match fs.resolve(ext4::ROOT, "/dev", true) {
            Ok(dir) if dir.is_directory() => Some(Rtc {
                directory: dir.inode,
                read_time,
                entropy: None,
            }),
            Ok(_) => None, // Preserve an existing non-directory.
            Err(ext4::Error::NotFound) => Some(Rtc {
                directory: DEV,
                read_time,
                entropy: None,
            }),
            Err(error) => return Err(errno(error)),
        };
        Ok(())
    }

    #[cfg(any(target_arch = "loongarch64", target_arch = "riscv64", test))]
    pub(crate) fn attach_entropy(&mut self, source: Option<EntropySource>) {
        if let Some(devices) = &mut self.rtc {
            devices.entropy = source;
        }
    }

    pub(super) fn read_entropy<U: User>(&self, address: usize, len: usize) -> Result<usize> {
        if len == 0 {
            return Ok(0);
        }
        let fill = self
            .rtc
            .and_then(|devices| devices.entropy)
            .ok_or(super::ENODEV)?;
        let mut bytes = [0; 256];
        let limit = len.min(bytes.len());
        let count = fill(&mut bytes[..limit])?;
        if count == 0 || count > limit {
            return Err(EIO);
        }
        U::store(address, &bytes[..count])?;
        Ok(count)
    }

    pub(super) fn ioctl<U: User, R: super::ReadAt>(
        &mut self,
        fs: &mut super::Ext4<'_, R>,
        fd: usize,
        request: usize,
        arg: usize,
    ) -> Result<usize> {
        const FIONREAD: u32 = 0x541b;
        const FS_IOC_GETFLAGS: u32 = 0x8008_6601;
        const FS_IOC_SETFLAGS: u32 = 0x4008_6602;
        let (_, file) = self.open_file(fd)?;
        if file.flags & super::O_PATH != 0 {
            return Err(super::EBADF);
        }
        let cmd = request as u32;
        if let Some(dev) = file.device {
            if super::loopdev::contains(dev) {
                return self.loop_ioctl::<U>(dev, cmd, arg);
            }
            if super::ramdisk::is_device(dev) {
                return self.ramdisk_ioctl::<U>(dev, cmd, arg);
            }
            if self.blocks.capacity(dev).is_some() {
                return self.blocks.ioctl::<U>(dev, cmd, arg);
            }
        }
        #[cfg(any(target_arch = "riscv64", target_arch = "loongarch64"))]
        if cmd == 0x8913 && matches!(file.object, super::Object::Socket(_)) {
            // SIOCGIFFLAGS: native ifreq is IFNAMSIZ plus a 24-byte union.
            // IPv4 sockets always belong to the original network namespace.
            let mut req = [0u8; 40];
            U::load(arg, &mut req)?;
            if &req[..3] != b"lo\0" {
                return Err(super::ENODEV);
            }
            const IFF_LOOPBACK: u16 = 0x8;
            const IFF_UP: u16 = 0x1;
            const IFF_RUNNING: u16 = 0x40;
            let mut flags = IFF_LOOPBACK;
            if crate::ipv4::loopback_up() {
                flags |= IFF_UP | IFF_RUNNING;
            }
            req[16..18].copy_from_slice(&flags.to_ne_bytes());
            U::store(arg, &req)?;
            return Ok(0);
        }
        if cmd == FIONREAD {
            let queued = match file.object {
                super::Object::PipeRead(index) | super::Object::PipeWrite(index) => {
                    Some(self.pipes.queued(index))
                }
                super::Object::Fifo(end) => Some(self.pipes.queued(end.queue)),
                super::Object::UnixStream(stream) => Some(self.pipes.queued(stream.receive)),
                super::Object::UnixSocket(id) => self.unix.head(id),
                super::Object::Inotify(index) => Some(self.inotifies.queued_bytes(index)),
                super::Object::Fanotify(index) => Some(self.fanotifies.queued_bytes(index)),
                _ => None,
            };
            if let Some(count) = queued {
                let value = count.min(i32::MAX as usize) as i32;
                U::store(arg, &value.to_le_bytes())?;
                return Ok(0);
            }
        }
        if matches!(cmd, FS_IOC_GETFLAGS | FS_IOC_SETFLAGS) {
            if file.flags & super::O_PATH != 0 {
                return Err(super::EBADF);
            }
            let super::Object::Node(inode) = file.object else {
                return Err(ENOTTY);
            };
            if self.is_cgroup(inode)
                || file.device.is_some()
                || super::procfs::is_proc(inode)
                || super::fat::contains(inode)
            {
                return Err(ENOTTY);
            }
            let meta = self.metadata(fs, inode)?;
            if !meta.is_file() && !meta.is_directory() {
                return Err(ENOTTY);
            }
            if cmd == FS_IOC_GETFLAGS {
                let flags = if inode >= super::FIRST_INODE {
                    self.ram.borrow().fs_flags(inode)?
                } else if super::ext2::contains(inode) {
                    self.ext2_mount
                        .borrow()
                        .fs_flags(&mut self.ext2_media()?, inode)?
                } else {
                    0
                };
                U::store(arg, &flags.to_le_bytes())?;
                return Ok(0);
            }
            self.check_mount_write(file.mount)?;
            self.check_tmpfs_writable(inode)?;
            let mut raw = [0u8; 4];
            U::load(arg, &mut raw)?;
            let flags = u32::from_le_bytes(raw);
            if super::ext2::contains(inode) {
                if !self.ext2_mount.borrow().writable() {
                    return Err(super::EROFS);
                }
                self.ext2_mount.borrow_mut().set_fs_flags(
                    &mut self.ext2_media()?,
                    inode,
                    flags,
                    U::realtime().map_or(0, |t| t.0),
                )?;
                return Ok(0);
            }
            if inode < super::FIRST_INODE {
                return Err(super::EROFS);
            }
            self.ram
                .borrow_mut()
                .set_fs_flags(inode, flags, U::realtime())?;
            return Ok(0);
        }
        // Linux's command is unsigned int. musl may sign-extend its int when
        // placing RTC_RD_TIME in a 64-bit syscall register.
        if file.device != Some(RTC0) || cmd != RTC_RD_TIME {
            return Err(ENOTTY);
        }
        let device = self.rtc.ok_or(ENOTTY)?;
        let time = (device.read_time)().ok_or(EIO)?;
        U::store(arg, &time)?;
        Ok(0)
    }
}

pub(super) fn metadata(inode: u32) -> Metadata {
    let directory = inode == DEV;
    Metadata {
        inode,
        mode: match inode {
            DEV => 0o40555,
            NULL | ZERO => 0o20666,
            _ => 0o20444,
        },
        size: 0,
        uid: 0,
        gid: 0,
        rdev: device_number(inode).map_or(0, |(major, minor)| major << 8 | minor),
        links: if directory { 2 } else { 1 },
        blocks: 0,
        atime: (0, 0),
        mtime: (0, 0),
        ctime: (0, 0),
    }
}

/// Encode the RTC_RD_TIME calendar from an already sampled UTC clock.
#[cfg(any(target_arch = "riscv64", test))]
pub(crate) fn calendar_from_epoch(seconds: u64) -> Option<[u8; 36]> {
    let mut bytes = [0; 36];
    for (out, value) in bytes
        .as_chunks_mut::<4>()
        .0
        .iter_mut()
        .zip(utc_calendar(seconds)?)
    {
        out.copy_from_slice(&value.to_le_bytes());
    }
    Some(bytes)
}

pub(super) fn leap(year: u32) -> bool {
    year.is_multiple_of(4) && (!year.is_multiple_of(100) || year.is_multiple_of(400))
}

pub(super) fn month_lengths(year: u32) -> [u32; 12] {
    [
        31,
        28 + u32::from(leap(year)),
        31,
        30,
        31,
        30,
        31,
        31,
        30,
        31,
        30,
        31,
    ]
}

pub(super) fn utc_calendar(seconds: u64) -> Option<[u32; 9]> {
    let days_since_epoch = seconds / 86_400;
    let clock = seconds % 86_400;
    let mut day_of_year = days_since_epoch;
    let mut year = 1970u32;
    // The RV counter is in u64 nanoseconds, through 2554. Bound the calendar
    // conversion as well so an invalid source cannot hold a syscall open.
    if days_since_epoch > 600 * 366 {
        return None;
    }
    loop {
        let days = 365 + u64::from(leap(year));
        if day_of_year < days {
            break;
        }
        day_of_year -= days;
        year += 1;
    }
    let mut day = day_of_year;
    let month = month_lengths(year)
        .into_iter()
        .map(u64::from)
        .position(|days| {
            if day < days {
                true
            } else {
                day -= days;
                false
            }
        })?;
    Some([
        (clock % 60) as u32,
        (clock / 60 % 60) as u32,
        (clock / 3600) as u32,
        day as u32 + 1,
        month as u32,
        year - 1900,
        ((days_since_epoch + 4) % 7) as u32,
        day_of_year as u32 + 1,
        0,
    ])
}

#[cfg(test)]
mod tests {
    use super::calendar_from_epoch;

    #[test]
    fn encodes_the_utc_leap_day_for_rtc_read_time() {
        let time = calendar_from_epoch(951_827_696).unwrap();
        assert_eq!(
            core::array::from_fn::<_, 9, _>(|i| u32::from_le_bytes(time.as_chunks::<4>().0[i])),
            [56, 34, 12, 29, 1, 100, 2, 60, 0],
        );
    }
}
