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
        let old_trailing = old_path.ends_with('/');
        let (old_parent, old_name) = self.parent_and_name(fs, old_fd, old_path, true, true)?;
        let mut old_name_buf = [0u8; 255];
        let old_name_len = old_name.len().min(old_name_buf.len());
        old_name_buf[..old_name_len].copy_from_slice(&old_name[..old_name_len]);
        let path = U::path(new_ptr, &mut buffer)?;
        let new_trailing = path.ends_with('/');
        let (parent, name) = self.parent_and_name(fs, new_fd, path, true, true)?;
        if old_parent.mount != parent.mount {
            return Err(super::EXDEV);
        }
        let (old_parent, parent) = (old_parent.inode, parent.inode);
        if super::overlay::contains(old_parent) || super::overlay::contains(parent) {
            self.overlay_rename(
                fs,
                old_parent,
                &old_name_buf[..old_name_len],
                old_trailing,
                parent,
                name,
                new_trailing,
                flags,
                U::realtime(),
            )?;
            return Ok(0);
        }
        let source = self.lookup(fs, old_parent, &old_name_buf[..old_name_len])?;
        let directory = source.is_directory();
        if !directory && old_trailing {
            return Err(ENOTDIR);
        }
        self.check_sticky(self.metadata(fs, old_parent)?, source)?;
        self.check_unmounted(source.inode)?;
        if super::fat::contains(old_parent) || super::fat::contains(parent) {
            if !super::fat::contains(old_parent) || !super::fat::contains(parent) {
                return Err(super::EXDEV);
            }
            if flags == RENAME_EXCHANGE {
                return Err(EINVAL);
            }
            let target = match self.lookup(fs, parent, name) {
                Ok(t) => Some(t),
                Err(ENOENT) => None,
                Err(error) => return Err(error),
            };
            if let Some(t) = target {
                if !t.is_directory() && new_trailing {
                    return Err(ENOTDIR);
                }
                self.check_unmounted(t.inode)?;
            } else if !directory && new_trailing {
                return Err(ENOTDIR);
            }
            self.mount.borrow_mut().rename(
                &mut self.fat_media()?,
                old_parent,
                source.inode,
                parent,
                name,
                target.map(|t| t.inode),
                flags == RENAME_NOREPLACE,
                U::realtime().map(|t| t.0),
            )?;
            let cookie = self.inotifies.next_cookie();
            self.notify_node_event(
                source.inode,
                old_parent,
                Some(&old_name_buf[..old_name_len]),
                super::inotify::IN_MOVED_FROM,
                cookie,
                directory,
                false,
            );
            self.notify_node_event(
                source.inode,
                parent,
                Some(name),
                super::inotify::IN_MOVED_TO,
                cookie,
                directory,
                false,
            );
            self.notify_node_event(
                source.inode,
                0,
                None,
                super::inotify::IN_MOVE_SELF,
                0,
                directory,
                false,
            );
            self.dnotify_rename(old_parent, parent);
            if let Some(t) = target {
                self.notify_delete_self(t.inode, directory);
            }
            return Ok(0);
        }
        if super::ext2::contains(old_parent) || super::ext2::contains(parent) {
            if !super::ext2::contains(old_parent) || !super::ext2::contains(parent) {
                return Err(super::EXDEV);
            }
            if flags == RENAME_EXCHANGE {
                return Err(EINVAL);
            }
            {
                let mut disk = self.ext2_media()?;
                let ext2 = self.ext2_mount.borrow();
                let src_flags = ext2.fs_flags(&mut disk, source.inode).unwrap_or(0);
                let old_p_flags = ext2.fs_flags(&mut disk, old_parent).unwrap_or(0);
                if src_flags & (super::ram::FS_IMMUTABLE_FL | super::ram::FS_APPEND_FL) != 0
                    || old_p_flags & super::ram::FS_APPEND_FL != 0
                {
                    return Err(-1); // EPERM
                }
            }
            if old_parent != parent && directory {
                self.require(source, super::Access::Filesystem, 2)?;
            }
            let target = match self.lookup(fs, parent, name) {
                Ok(t) => Some(t),
                Err(ENOENT) => None,
                Err(error) => return Err(error),
            };
            if let Some(t) = target {
                if !t.is_directory() && new_trailing {
                    return Err(ENOTDIR);
                }
                self.check_sticky(self.metadata(fs, parent)?, t)?;
                self.check_unmounted(t.inode)?;
                let mut disk = self.ext2_media()?;
                let ext2 = self.ext2_mount.borrow();
                let dst_flags = ext2.fs_flags(&mut disk, t.inode).unwrap_or(0);
                let new_p_flags = ext2.fs_flags(&mut disk, parent).unwrap_or(0);
                if dst_flags & (super::ram::FS_IMMUTABLE_FL | super::ram::FS_APPEND_FL) != 0
                    || new_p_flags & super::ram::FS_APPEND_FL != 0
                {
                    return Err(-1); // EPERM
                }
            } else if !directory && new_trailing {
                return Err(ENOTDIR);
            }
            let replaced = self.ext2_mount.borrow_mut().rename(
                &mut self.ext2_media()?,
                old_parent,
                &old_name_buf[..old_name_len],
                parent,
                name,
                flags == RENAME_NOREPLACE,
                U::realtime().map_or(0, |t| t.0),
            )?;
            let cookie = self.inotifies.next_cookie();
            self.notify_node_event(
                source.inode,
                old_parent,
                Some(&old_name_buf[..old_name_len]),
                super::inotify::IN_MOVED_FROM,
                cookie,
                directory,
                false,
            );
            self.notify_node_event(
                source.inode,
                parent,
                Some(name),
                super::inotify::IN_MOVED_TO,
                cookie,
                directory,
                false,
            );
            self.notify_node_event(
                source.inode,
                0,
                None,
                super::inotify::IN_MOVE_SELF,
                0,
                directory,
                false,
            );
            self.dnotify_rename(old_parent, parent);
            if let Some((replaced_ino, zero)) = replaced {
                if zero {
                    for r in &mut self.mapping_refs {
                        if r.path.inode == replaced_ino {
                            r.deleted = true;
                        }
                    }
                    self.notify_delete_self(replaced_ino, directory);
                }
                self.collect(replaced_ino);
            }
            return Ok(0);
        }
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
        let source_entry = self.ram_entry(old_parent, &old_name_buf[..old_name_len])?;
        if self.filesystem_id(old_parent) != self.filesystem_id(parent) {
            return Err(-18); // EXDEV
        }
        let target = match self.lookup(fs, parent, name) {
            Ok(target) => Some(target),
            Err(ENOENT) => None,
            Err(error) => return Err(error),
        };
        if old_parent != parent && directory {
            self.require(source, super::Access::Filesystem, 2)?;
        }
        if flags == RENAME_EXCHANGE {
            let target = target.ok_or(ENOENT)?;
            if !target.is_directory() && path.ends_with('/') {
                return Err(ENOTDIR);
            }
            self.check_sticky(self.metadata(fs, parent)?, target)?;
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
                if old_parent != parent {
                    self.require(target, super::Access::Filesystem, 2)?;
                }
                self.ram
                    .borrow()
                    .check_rename_parent(target.inode, old_parent)?;
            }
            let target_entry = self.ram_entry(parent, name)?;
            self.ram.borrow_mut().exchange(source_entry, target_entry);
            self.dnotify_rename(old_parent, parent);
            if old_parent != parent {
                self.dnotify_rename(parent, old_parent);
            }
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
            self.check_sticky(self.metadata(fs, parent)?, target)?;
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
        let now = U::realtime();
        {
            let mut ram = self.ram.borrow_mut();
            ram.rename(source_entry, parent, name, replaced.map(|(entry, _)| entry))?;
            ram.touch_times(source.inode, false, true, now);
            ram.touch_times(old_parent, true, true, now);
            if parent != old_parent {
                ram.touch_times(parent, true, true, now);
            }
        }
        let cookie = self.inotifies.next_cookie();
        self.notify_node_event(
            source.inode,
            old_parent,
            Some(&old_name_buf[..old_name_len]),
            super::inotify::IN_MOVED_FROM,
            cookie,
            directory,
            false,
        );
        self.notify_node_event(
            source.inode,
            parent,
            Some(name),
            super::inotify::IN_MOVED_TO,
            cookie,
            directory,
            false,
        );
        self.notify_node_event(
            source.inode,
            0,
            None,
            super::inotify::IN_MOVE_SELF,
            0,
            directory,
            false,
        );
        self.dnotify_rename(old_parent, parent);
        if let Some((entry, inode)) = replaced {
            let remaining = self.ram.borrow().metadata(inode).map_or(0, |m| m.links);
            if remaining == 0 {
                self.notify_delete_self(inode, directory);
            }
            self.collect_dentry(Some(entry), inode);
        }
        Ok(0)
    }
}
