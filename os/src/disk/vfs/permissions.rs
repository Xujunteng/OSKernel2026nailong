// SPDX-License-Identifier: GPL-3.0-only
//! Linux chmod and chown for the RAM workspace.
use super::{
    EBADF, EFAULT, EINVAL, EROFS, Ext4, FIRST_INODE, FileState, O_PATH, ReadAt, Result, User, fat,
    overlay,
};

const AT_SYMLINK_NOFOLLOW: usize = 0x100;
const AT_EMPTY_PATH: usize = 0x1000;
const EOPNOTSUPP: isize = -95;

impl FileState {
    pub(super) fn change_permissions<U: User, R: ReadAt>(
        &mut self,
        fs: &mut Ext4<'_, R>,
        id: usize,
        [fd, path, third, fourth, fifth, _]: [usize; 6],
    ) -> Result<usize> {
        let fd = fd as i32 as isize as usize;
        let node = if matches!(id, 52 | 55) {
            if self.open_file(fd)?.1.flags & O_PATH != 0 {
                return Err(EBADF);
            }
            self.fd_metadata(fs, fd)?
        } else {
            let flags = match id {
                54 => fifth as u32 as usize,
                452 => fourth as u32 as usize,
                _ => 0, // The original fchmodat syscall has three arguments.
            };
            if flags & !(AT_SYMLINK_NOFOLLOW | AT_EMPTY_PATH) != 0 {
                return Err(EINVAL);
            }
            if path == 0 {
                if flags & AT_EMPTY_PATH == 0 {
                    return Err(EFAULT);
                }
                self.empty_path_metadata(fs, fd)?
            } else {
                self.metadata_at::<U, R>(fs, fd, path, flags)?
            }
        };
        let now = U::realtime();
        use crate::linux_credentials::{CAP_CHOWN, CAP_FSETID};
        self.check_mount_write(node.mount)?;
        let owner = if matches!(id, 54 | 55) {
            let (uid, gid) = if id == 54 {
                (third, fourth)
            } else {
                (path, third)
            };
            let (uid, gid) = (uid as u32, gid as u32);
            if !self.credentials.capable(CAP_CHOWN)
                && (node.uid != self.credentials.uid.fs
                    || (uid != u32::MAX && uid != node.uid)
                    || (gid != u32::MAX && gid != node.gid && !self.in_group(gid)))
            {
                return Err(-1);
            }
            Some((uid, gid))
        } else {
            if node.is_symlink() {
                return Err(EOPNOTSUPP);
            }
            if !self.owns_or_capable(node.uid) {
                return Err(-1);
            }
            None
        };
        // Do not copy a lower file into the writable layer on a denied request.
        let target_ram = if overlay::contains(node.inode) {
            if node.is_directory() {
                self.overlay_ensure_upper_dir(fs, node.inode, now)?
            } else {
                self.overlay_copy_up_file(fs, node.inode, false, now)?
            }
        } else {
            self.check_tmpfs_writable(node.inode)?;
            if node.inode < FIRST_INODE {
                if super::ext2::contains(node.inode) {
                    if !self.ext2_mount.borrow().writable() {
                        return Err(EROFS);
                    }
                    {
                        let mut disk = self.ext2_media()?;
                        let flags = self
                            .ext2_mount
                            .borrow()
                            .fs_flags(&mut disk, node.inode)
                            .unwrap_or(0);
                        if flags & (super::ram::FS_IMMUTABLE_FL | super::ram::FS_APPEND_FL) != 0 {
                            return Err(-1); // EPERM
                        }
                    }
                    let sec = now.map_or(0, |t| t.0);
                    if let Some((uid, gid)) = owner {
                        self.ext2_mount.borrow_mut().chown(
                            &mut self.ext2_media()?,
                            node.inode,
                            uid,
                            gid,
                            sec,
                        )?;
                    } else {
                        let mut mode = if id == 52 { path } else { third };
                        if !self.in_group(node.gid) && !self.credentials.capable(CAP_FSETID) {
                            mode &= !0o2000;
                        }
                        self.ext2_mount.borrow_mut().chmod(
                            &mut self.ext2_media()?,
                            node.inode,
                            mode as u16,
                            sec,
                        )?;
                    }
                    self.notify_ram_inode(
                        node.inode,
                        super::inotify::IN_ATTRIB,
                        node.is_directory(),
                    );
                    return Ok(0);
                }
                if fat::contains(node.inode) && self.mount.borrow().writable() {
                    if let Some((uid, gid)) = owner {
                        // Linux VFAT rejects chown to non-mount uid/gid with EPERM.
                        if (uid == u32::MAX || uid == node.uid)
                            && (gid == u32::MAX || gid == node.gid)
                        {
                            return Ok(0);
                        }
                        return Err(-1);
                    }
                    let mode = if id == 52 { path } else { third };
                    let read_only = !node.is_directory() && (mode & 0o222 == 0);
                    self.mount.borrow_mut().set_readonly(
                        &mut self.fat_media()?,
                        node.inode,
                        read_only,
                    )?;
                    return Ok(0);
                }
                return Err(EROFS);
            }
            node.inode
        };
        if super::ext2::contains(target_ram) {
            let sec = now.map_or(0, |t| t.0);
            if let Some((uid, gid)) = owner {
                self.ext2_mount.borrow_mut().chown(
                    &mut self.ext2_media()?,
                    target_ram,
                    uid,
                    gid,
                    sec,
                )?;
            } else {
                let mut mode = if id == 52 { path } else { third };
                if !self.in_group(node.gid) && !self.credentials.capable(CAP_FSETID) {
                    mode &= !0o2000;
                }
                self.ext2_mount.borrow_mut().chmod(
                    &mut self.ext2_media()?,
                    target_ram,
                    mode as u16,
                    sec,
                )?;
            }
        } else if let Some((uid, gid)) = owner {
            self.ram.borrow_mut().chown(target_ram, uid, gid, now)?;
        } else {
            let mut mode = if id == 52 { path } else { third };
            if !self.in_group(node.gid) && !self.credentials.capable(CAP_FSETID) {
                mode &= !0o2000;
            }
            self.ram.borrow_mut().chmod(target_ram, mode as u16, now)?;
        }
        self.notify_ram_inode(node.inode, super::inotify::IN_ATTRIB, node.is_directory());
        Ok(0)
    }
}
