// SPDX-License-Identifier: GPL-3.0-only
//! Publish a completed process core in the volatile file workspace.
use super::{AT_FDCWD, EINVAL, ENOENT, EROFS, Ext4, FIRST_INODE, FileState, ReadAt, Result};

impl FileState {
    pub(crate) fn write_core<R: ReadAt>(
        &mut self,
        fs: &mut Ext4<'_, R>,
        bytes: &[u8],
    ) -> Result<()> {
        if bytes.is_empty() {
            return Err(EINVAL);
        }
        let (dir, name) = self.parent_and_name(fs, AT_FDCWD as usize, "core", false, false)?;
        let dir = dir.inode;
        if self.rtc.is_some_and(|devices| devices.directory == dir) {
            return Err(EROFS);
        }
        let parent = self.metadata(fs, dir)?;
        // Suite processes have UID/GID 0. Require write and search permission
        // in the applicable class even for this kernel-initiated write.
        let access = if parent.uid == 0 {
            parent.mode >> 6
        } else if parent.gid == 0 {
            parent.mode >> 3
        } else {
            parent.mode
        };
        if access & 3 != 3 {
            return Err(-13);
        }
        let replaced = match self.lookup(fs, dir, name) {
            Ok(meta) if meta.inode < FIRST_INODE => return Err(EROFS),
            Ok(meta) if meta.mode == 0o100600 && meta.links == 1 && meta.uid == 0 => {
                Some((self.ram_entry(dir, name)?, meta.inode))
            }
            Ok(_) => return Err(-13),
            Err(ENOENT) => None,
            Err(error) => return Err(error),
        };

        // An empty component cannot be opened by a pathname. The VFS stays
        // exclusively borrowed until rename publishes the complete file.
        let staged = self.ram.borrow_mut().add(dir, b"", 0o100600, None)?;
        let result = {
            let mut ram = self.ram.borrow_mut();
            ram.write(staged, 0, bytes).and_then(|_| {
                ram.rename(
                    super::ram::Entry::node(staged),
                    dir,
                    name,
                    replaced.map(|(entry, _)| entry),
                )
            })
        };
        if let Err(error) = result {
            self.ram
                .borrow_mut()
                .detach(super::ram::Entry::node(staged))?;
            self.collect(staged);
            return Err(error);
        }
        if let Some((entry, inode)) = replaced {
            self.collect_dentry(Some(entry), inode);
        }
        Ok(())
    }
}
