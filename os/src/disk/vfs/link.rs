// SPDX-License-Identifier: GPL-3.0-only
//! Additional names for files in the writable RAM namespace.
use super::{
    EBADF, EEXIST, EINVAL, ENOENT, EROFS, Ext4, FIRST_INODE, FileState, MAX_PATH, Object, ReadAt,
    Result, User, fat,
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
            let Object::Node(inode) = self.open_file(old_fd)?.1.object else {
                return Err(EBADF);
            };
            self.metadata(fs, inode)?
        } else {
            let base = self.base(fs, old_fd, old)?;
            self.resolve(fs, base, old, flags & AT_SYMLINK_FOLLOW != 0)?
        };
        let new = U::path(new_ptr, &mut buffer)?;
        let (parent, name) = self.parent_and_name(fs, new_fd, new, true, true)?;
        if fat::contains(source.inode) != fat::contains(parent) {
            return Err(-18); // EXDEV
        }
        if fat::contains(parent) || source.is_directory() {
            return Err(-1); // EPERM
        }
        if source.inode < FIRST_INODE {
            return Err(EROFS);
        }
        match self.lookup(fs, parent, name) {
            Ok(_) => return Err(EEXIST),
            Err(ENOENT) if new.ends_with('/') => return Err(ENOENT),
            Err(ENOENT) => (),
            Err(error) => return Err(error),
        }
        self.ram
            .borrow_mut()
            .link(source.inode, parent, name, U::realtime())?;
        Ok(0)
    }
}
