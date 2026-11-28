// SPDX-License-Identifier: GPL-3.0-only
//! Read-only RTC character device in the disk suite's pathname namespace.
use super::{EIO, FileState, Metadata, Result, User, ext4, procfs};
#[cfg(any(target_arch = "loongarch64", test))]
use super::{Ext4, ReadAt, errno};

pub(super) const DEV: u32 = procfs::FIRST - 1;
pub(super) const RTC0: u32 = DEV - 1;
pub(super) const MAJOR: u32 = 254; // Local character-device assignment, minor 0.
const RTC_RD_TIME: u32 = 0x8024_7009; // _IOR('p', 9, struct rtc_time)
const ENOTTY: isize = -25;

#[derive(Clone, Copy)]
pub(super) struct Rtc {
    directory: u32,
    read_time: fn() -> Option<[u8; 36]>,
}

impl Rtc {
    /// Overlay one device in an existing /dev, or supply the missing directory.
    pub(super) fn entry(self, parent: u32) -> Option<(u32, u8, &'static [u8])> {
        if parent == self.directory {
            Some((RTC0, 2, b"rtc0"))
        } else if parent == ext4::ROOT && self.directory == DEV {
            Some((DEV, 4, b"dev"))
        } else {
            None
        }
    }
}

impl FileState {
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
            }),
            Ok(_) => None, // Preserve an existing non-directory.
            Err(ext4::Error::NotFound) => Some(Rtc {
                directory: DEV,
                read_time,
            }),
            Err(error) => return Err(errno(error)),
        };
        Ok(())
    }

    pub(super) fn ioctl<U: User>(&self, fd: usize, request: usize, arg: usize) -> Result<usize> {
        let (_, file) = self.open_file(fd)?;
        // Linux's command is unsigned int. musl may sign-extend its int when
        // placing RTC_RD_TIME in a 64-bit syscall register.
        if !matches!(file.object, super::Object::Node(RTC0)) || request as u32 != RTC_RD_TIME {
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
        mode: if directory { 0o40555 } else { 0o20444 },
        size: 0,
        uid: 0,
        gid: 0,
        links: if directory { 2 } else { 1 },
        blocks: 0,
        atime: (0, 0),
        mtime: (0, 0),
        ctime: (0, 0),
    }
}
