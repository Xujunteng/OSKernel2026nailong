// SPDX-License-Identifier: GPL-3.0-only
//! Additional names for files in the writable RAM namespace.
use super::{
    EBADF, EEXIST, EINVAL, ENOENT, EROFS, Ext4, FIRST_INODE, FileState, MAX_PATH, ReadAt, Result,
    User, fat,
};

impl FileState {
    pub(super) fn link_at<U: User, R: ReadAt>(
        &mut self,
        fs: &mut Ext4<'_, R>,
        old_fd: usize,
        old_ptr: usize,
        new_fd: usize,
        new_ptr: usize,
        flags: u32,
    ) -> Result<usize> {
        const AT_SYMLINK_FOLLOW: u32 = 0x400;
        const AT_EMPTY_PATH: u32 = 0x1000;
        if flags & !(AT_SYMLINK_FOLLOW | AT_EMPTY_PATH) != 0 {
            return Err(EINVAL);
        }
        let mut buffer = [0; MAX_PATH];
        let old = U::path(old_ptr, &mut buffer)?;
        let source = if old.is_empty() && flags & AT_EMPTY_PATH != 0 {
            self.open_file(old_fd)?.1.object.inode().ok_or(EBADF)?;
            self.fd_metadata(fs, old_fd)?
        } else {
            let base = self.base(fs, old_fd, old)?;
            self.resolve(fs, base, old, flags & AT_SYMLINK_FOLLOW != 0)?
        };
        let empty_source = old.is_empty();
        let new = U::path(new_ptr, &mut buffer)?;
        let (parent, name) = self.path_parent(fs, new_fd, new, true)?;
        if source.mount != parent.mount {
            return Err(super::EXDEV);
        }
        self.check_mount_write(parent.mount)?;
        let dir = parent.meta;
        let parent = parent.inode;
        if self.filesystem_id(source.inode) != self.filesystem_id(parent) {
            return Err(-18); // EXDEV
        }
        self.check_writable_parent(parent, true)?;
        self.require(dir, super::Access::Filesystem, 3)?;
        if empty_source
            && !self
                .credentials
                .capable(crate::linux_credentials::CAP_DAC_READ_SEARCH)
            && source.uid != self.credentials.uid.fs
        {
            return Err(ENOENT);
        }
        if fat::contains(parent) || source.is_directory() {
            return Err(-1); // EPERM
        }
        if source.inode < FIRST_INODE
            && !super::overlay::contains(source.inode)
            && !super::ext2::contains(source.inode)
        {
            return Err(EROFS);
        }
        match self.lookup(fs, parent, name) {
            Ok(_) => return Err(EEXIST),
            Err(ENOENT) if new.ends_with('/') => return Err(ENOENT),
            Err(ENOENT) => (),
            Err(error) => return Err(error),
        }
        if super::overlay::contains(source.inode) {
            self.overlay_link(fs, source.inode, parent, name, U::realtime())?;
        } else if super::ext2::contains(source.inode) {
            {
                let mut disk = self.ext2_media()?;
                let flags = self
                    .ext2_mount
                    .borrow()
                    .fs_flags(&mut disk, source.inode)
                    .unwrap_or(0);
                if flags & (super::ram::FS_IMMUTABLE_FL | super::ram::FS_APPEND_FL) != 0 {
                    return Err(-1); // EPERM
                }
            }
            self.ext2_mount.borrow_mut().link(
                &mut self.ext2_media()?,
                source.inode,
                parent,
                name,
                U::realtime().map_or(0, |t| t.0),
            )?;
        } else {
            self.ram
                .borrow_mut()
                .link(source.inode, parent, name, U::realtime())?;
        }
        self.notify_node_event(
            source.inode,
            parent,
            Some(name),
            super::inotify::IN_CREATE,
            0,
            false,
            false,
        );
        self.notify_ram_inode(source.inode, super::inotify::IN_ATTRIB, false);
        Ok(0)
    }
}
