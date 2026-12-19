// SPDX-License-Identifier: GPL-3.0-only
//! Linux utimensat for the volatile workspace.
use super::{
    AT_FDCWD, EFAULT, EINVAL, ENOSYS, EROFS, Ext4, FIRST_INODE, FileState, ReadAt, Result, User,
};

const NOW: i64 = (1 << 30) - 1;
const OMIT: i64 = (1 << 30) - 2;
const NS_PER_SECOND: i64 = 1_000_000_000;

impl FileState {
    pub(super) fn set_times<U: User, R: ReadAt>(
        &mut self,
        fs: &mut Ext4<'_, R>,
        fd: usize,
        path: usize,
        times: usize,
        flags: usize,
    ) -> Result<usize> {
        const AT_SYMLINK_NOFOLLOW: usize = 0x100;
        const AT_EMPTY_PATH: usize = 0x1000;
        let mut values = [(0, NOW); 2];
        if times != 0 {
            let mut bytes = [0; 32];
            U::load(times, &mut bytes)?;
            for ((seconds, nanos), input) in values.iter_mut().zip(bytes.as_chunks::<16>().0) {
                *seconds = i64::from_le_bytes(input[..8].try_into().unwrap());
                *nanos = i64::from_le_bytes(input[8..].try_into().unwrap());
            }
            if values.iter().all(|&(_, nanos)| nanos == OMIT) {
                return Ok(0);
            }
        }
        let node = if path == 0 {
            if fd as isize == AT_FDCWD {
                return Err(EFAULT);
            }
            if flags != 0 {
                return Err(EINVAL);
            }
            self.fd_metadata(fs, fd)?
        } else {
            if flags & !(AT_SYMLINK_NOFOLLOW | AT_EMPTY_PATH) != 0 {
                return Err(EINVAL);
            }
            self.metadata_at::<U, R>(fs, fd, path, flags)?
        };
        for (_, nanos) in values {
            if !matches!(nanos, NOW | OMIT) && !(0..NS_PER_SECOND).contains(&nanos) {
                return Err(EINVAL);
            }
        }
        self.check_mount_write(node.mount)?;
        let overlay = super::overlay::contains(node.inode);
        let on_fat = super::fat::contains(node.inode);
        let on_ext2 = super::ext2::contains(node.inode);
        if !overlay && !on_fat && !on_ext2 {
            self.check_tmpfs_writable(node.inode)?;
            if node.inode < FIRST_INODE {
                return Err(EROFS);
            }
        }
        if on_fat && !self.mount.borrow().writable() {
            return Err(EROFS);
        }
        if on_ext2 && !self.ext2_mount.borrow().writable() {
            return Err(EROFS);
        }
        let all_now = times == 0 || values.iter().all(|&(_, nanos)| matches!(nanos, NOW | OMIT));
        if !self.owns_or_capable(node.uid) {
            if !all_now {
                return Err(-1); // EPERM
            }
            self.require(node.meta, super::Access::Filesystem, 2)?;
        }
        // Ctime also needs a real wall clock even when both times are explicit.
        let now = U::realtime()
            .filter(|&(_, nanos)| i64::from(nanos) < NS_PER_SECOND)
            .ok_or(ENOSYS)?;
        if on_ext2 {
            {
                let mut disk = self.ext2_media()?;
                let flags = self
                    .ext2_mount
                    .borrow()
                    .fs_flags(&mut disk, node.inode)
                    .unwrap_or(0);
                if flags & super::ram::FS_IMMUTABLE_FL != 0
                    || (flags & super::ram::FS_APPEND_FL != 0 && !all_now)
                {
                    return Err(-1); // EPERM
                }
            }
            let atime = match values[0] {
                (_, NOW) => Some(now.0),
                (_, OMIT) => None,
                (sec, _) => Some(sec),
            };
            let mtime = match values[1] {
                (_, NOW) => Some(now.0),
                (_, OMIT) => None,
                (sec, _) => Some(sec),
            };
            self.ext2_mount.borrow_mut().set_times(
                &mut self.ext2_media()?,
                node.inode,
                atime,
                mtime,
                now.0,
            )?;
            self.notify_ram_inode(node.inode, super::inotify::IN_ATTRIB, node.is_directory());
            return Ok(0);
        }
        if on_fat {
            let mtime = match values[1] {
                (_, NOW) => Some(now.0),
                (_, OMIT) => None,
                (sec, _) => Some(sec),
            };
            if let Some(sec) = mtime {
                self.mount
                    .borrow_mut()
                    .set_mtime(&mut self.fat_media()?, node.inode, sec)?;
            }
            return Ok(0);
        }
        let target_ram = if overlay {
            if node.is_directory() {
                self.overlay_ensure_upper_dir(fs, node.inode, Some(now))?
            } else {
                self.overlay_copy_up_file(fs, node.inode, false, Some(now))?
            }
        } else {
            node.inode
        };
        if super::ext2::contains(target_ram) {
            let atime = match values[0] {
                (_, NOW) => Some(now.0),
                (_, OMIT) => None,
                (sec, _) => Some(sec),
            };
            let mtime = match values[1] {
                (_, NOW) => Some(now.0),
                (_, OMIT) => None,
                (sec, _) => Some(sec),
            };
            self.ext2_mount.borrow_mut().set_times(
                &mut self.ext2_media()?,
                target_ram,
                atime,
                mtime,
                now.0,
            )?;
        } else {
            let updates = values.map(|(seconds, nanos)| match nanos {
                NOW => Some(now),
                OMIT => None,
                _ => Some((seconds, nanos as u32)),
            });
            self.ram.borrow_mut().set_times(target_ram, updates, now)?;
        }
        self.notify_ram_inode(node.inode, super::inotify::IN_ATTRIB, node.is_directory());
        Ok(0)
    }
}

impl FileState {
    pub(super) fn file_accessed<U: User>(
        &self,
        file: super::OpenFile,
        inode: u32,
        directory: bool,
    ) {
        self.file_accessed_at(file, inode, directory, U::realtime);
    }

    pub(super) fn file_accessed_at(
        &self,
        file: super::OpenFile,
        inode: u32,
        directory: bool,
        timestamp: impl FnOnce() -> Option<(i64, u32)>,
    ) {
        use super::mount::{MS_NOATIME, MS_NODIRATIME, MS_RDONLY, MS_RELATIME};
        if file.flags & super::O_NOATIME != 0 {
            return;
        }
        let flags = self.mount_flags(file.mount);
        if flags & (MS_NOATIME | MS_RDONLY) != 0 || directory && flags & MS_NODIRATIME != 0 {
            return;
        }
        // Reading a lower file must never cause copy-up.
        let real = if super::overlay::contains(inode) {
            if self.overlay_check_writable(inode).is_err() {
                return;
            }
            let Ok(real) = self.overlay_real_inode(inode) else {
                return;
            };
            real
        } else {
            inode
        };
        if real >= FIRST_INODE && self.check_tmpfs_writable(real).is_ok() {
            let mut ram = self.ram.borrow_mut();
            if ram.has_noatime(real) {
                return;
            }
            if let Some(now) = timestamp() {
                ram.accessed(real, now, flags & MS_RELATIME != 0);
            }
        }
    }
}
