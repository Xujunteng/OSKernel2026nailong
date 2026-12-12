// SPDX-License-Identifier: GPL-3.0-only
//! Linux chmod and chown for the RAM workspace.
use super::{
    EBADF, EFAULT, EINVAL, EROFS, Ext4, FIRST_INODE, FileState, O_PATH, ReadAt, Result, User, fat,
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
        self.check_tmpfs_writable(node.inode)?;
        if node.inode < FIRST_INODE {
            // FAT has synthetic, mount-wide ownership and permission masks.
            if fat::contains(node.inode) && self.mount.borrow().writable() {
                return Err(EOPNOTSUPP);
            }
            return Err(EROFS);
        }
        let now = U::realtime();
        use crate::linux_credentials::{CAP_CHOWN, CAP_FSETID};
        if matches!(id, 54 | 55) {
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
            self.ram.borrow_mut().chown(node.inode, uid, gid, now)?;
        } else {
            if node.is_symlink() {
                return Err(EOPNOTSUPP);
            }
            if !self.owns_or_capable(node.uid) {
                return Err(-1);
            }
            let mut mode = if id == 52 { path } else { third };
            if !self.in_group(node.gid) && !self.credentials.capable(CAP_FSETID) {
                mode &= !0o2000;
            }
            self.ram.borrow_mut().chmod(node.inode, mode as u16, now)?;
        }
        self.notify_ram_inode(node.inode, super::inotify::IN_ATTRIB, node.is_directory());
        Ok(0)
    }
}
