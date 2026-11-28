// SPDX-License-Identifier: GPL-3.0-only
//! Rename entries within the per-run RAM namespace.
use super::{
    EBUSY, EEXIST, EINVAL, EISDIR, ENOENT, ENOTDIR, ENOTEMPTY, EROFS, Ext4, FIRST_INODE, FileState,
    MAX_PATH, ReadAt, Result, User, fat,
};

impl FileState {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn rename<U: User, R: ReadAt>(
        &mut self,
        fs: &mut Ext4<'_, R>,
        old_fd: usize,
        old_ptr: usize,
        new_fd: usize,
        new_ptr: usize,
        flags: usize,
    ) -> Result<usize> {
        const RENAME_NOREPLACE: usize = 1;
        if flags & !RENAME_NOREPLACE != 0 {
            return Err(EINVAL);
        }
        let mut buffer = [0; MAX_PATH];
        let old_path = U::path(old_ptr, &mut buffer)?;
        let (old_parent, old_name) = self.parent_and_name(fs, old_fd, old_path, true, false)?;
        let source = self.lookup(fs, old_parent, old_name)?;
        let directory = source.is_directory();
        if !directory && old_path.ends_with('/') {
            return Err(ENOTDIR);
        }
        if source.inode == fat::FIRST {
            return Err(EBUSY);
        }
        if source.inode < FIRST_INODE {
            return Err(EROFS);
        }
        let path = U::path(new_ptr, &mut buffer)?;
        let (parent, name) = self.parent_and_name(fs, new_fd, path, true, false)?;
        let target = match self.lookup(fs, parent, name) {
            Ok(target) => Some(target),
            Err(ENOENT) => None,
            Err(error) => return Err(error),
        };
        let mut replaced = None;
        if let Some(target) = target {
            if flags == RENAME_NOREPLACE {
                return Err(EEXIST);
            }
            if !target.is_directory() && path.ends_with('/') {
                return Err(ENOTDIR);
            }
            if target.inode == source.inode {
                return Ok(0);
            }
            if target.is_directory() != directory {
                return Err(if directory { ENOTDIR } else { EISDIR });
            }
            if target.inode == fat::FIRST {
                return Err(EBUSY);
            }
            if target.inode < FIRST_INODE {
                return Err(EROFS);
            }
            if directory && self.ram.children(target.inode, 0).next().is_some() {
                return Err(ENOTEMPTY);
            }
            replaced = Some(target.inode);
        } else if !directory && path.ends_with('/') {
            return Err(ENOTDIR);
        }
        if directory {
            let mut ancestor = parent;
            while ancestor >= FIRST_INODE {
                if ancestor == source.inode {
                    return Err(EINVAL);
                }
                ancestor = self.ram.parent(ancestor)?;
            }
        }
        self.ram.rename(source.inode, parent, name, replaced)?;
        if let Some(inode) = replaced {
            self.collect(inode);
        }
        Ok(0)
    }
}
