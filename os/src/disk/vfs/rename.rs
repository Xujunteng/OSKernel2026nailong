// SPDX-License-Identifier: GPL-3.0-only
//! Rename entries within the per-run RAM namespace.
use super::{
    EEXIST, EINVAL, EISDIR, ENOENT, ENOTDIR, ENOTEMPTY, EROFS, Ext4, FIRST_INODE, FileState,
    MAX_PATH, ReadAt, Result, User,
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
        const RENAME_EXCHANGE: usize = 2;
        if !matches!(flags, 0 | RENAME_NOREPLACE | RENAME_EXCHANGE) {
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
        self.check_unmounted(source.inode)?;
        if source.inode < FIRST_INODE {
            return Err(EROFS);
        }
        {
            let ram = self.ram.borrow();
            if ram.is_immutable(source.inode)
                || ram.is_append(source.inode)
                || (old_parent >= FIRST_INODE && ram.is_append(old_parent))
            {
                return Err(-1); // EPERM
            }
        }
        let source_entry = self.ram_entry(old_parent, old_name)?;
        let path = U::path(new_ptr, &mut buffer)?;
        let (parent, name) = self.parent_and_name(fs, new_fd, path, true, false)?;
        if self.filesystem_id(old_parent) != self.filesystem_id(parent) {
            return Err(-18); // EXDEV
        }
        let target = match self.lookup(fs, parent, name) {
            Ok(target) => Some(target),
            Err(ENOENT) => None,
            Err(error) => return Err(error),
        };
        if flags == RENAME_EXCHANGE {
            let target = target.ok_or(ENOENT)?;
            if !target.is_directory() && path.ends_with('/') {
                return Err(ENOTDIR);
            }
            self.check_unmounted(target.inode)?;
            if target.inode < FIRST_INODE {
                return Err(EROFS);
            }
            {
                let ram = self.ram.borrow();
                if ram.is_immutable(target.inode)
                    || ram.is_append(target.inode)
                    || (parent >= FIRST_INODE && ram.is_append(parent))
                {
                    return Err(-1); // EPERM
                }
            }
            if directory {
                self.ram
                    .borrow()
                    .check_rename_parent(source.inode, parent)?;
            }
            if target.is_directory() {
                self.ram
                    .borrow()
                    .check_rename_parent(target.inode, old_parent)?;
            }
            let target_entry = self.ram_entry(parent, name)?;
            self.ram.borrow_mut().exchange(source_entry, target_entry);
            return Ok(0);
        }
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
            self.check_unmounted(target.inode)?;
            if target.inode < FIRST_INODE {
                return Err(EROFS);
            }
            {
                let ram = self.ram.borrow();
                if ram.is_immutable(target.inode)
                    || ram.is_append(target.inode)
                    || (parent >= FIRST_INODE && ram.is_append(parent))
                {
                    return Err(-1); // EPERM
                }
            }
            if directory && self.ram.borrow().children(target.inode, 0).next().is_some() {
                return Err(ENOTEMPTY);
            }
            replaced = Some((self.ram_entry(parent, name)?, target.inode));
        } else if !directory && path.ends_with('/') {
            return Err(ENOTDIR);
        }
        if directory {
            self.ram
                .borrow()
                .check_rename_parent(source.inode, parent)?;
        }
        self.ram.borrow_mut().rename(
            source_entry,
            parent,
            name,
            replaced.map(|(entry, _)| entry),
        )?;
        if let Some((entry, inode)) = replaced {
            self.collect_dentry(Some(entry), inode);
        }
        Ok(0)
    }
}
