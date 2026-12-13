// SPDX-License-Identifier: GPL-3.0-only
//! Contexts are owned by open descriptions, never by a process fd number.
use super::{EFAULT, EINVAL, ENODEV, ENOMEM, FileState, Metadata, O_CLOEXEC, Object, Result, User};

pub(super) struct FsContext {
    slot: usize,
}

pub(super) fn metadata(slot: usize) -> Metadata {
    Metadata {
        inode: super::overlay::FIRST_INODE - 1 - slot as u32,
        mode: 0o600,
        size: 0,
        uid: 0,
        gid: 0,
        rdev: 0,
        links: 1,
        blocks: 0,
        atime: (0, 0),
        mtime: (0, 0),
        ctime: (0, 0),
    }
}

impl FileState {
    pub(super) fn fsopen<U: User>(&mut self, name: usize, flags: u32) -> Result<usize> {
        if flags & !1 != 0 {
            return Err(EINVAL);
        }
        if name == 0 {
            return Err(EFAULT);
        }
        if U::path(name, &mut [0; 256])? != "tmpfs" {
            return Err(ENODEV);
        }
        self.contexts.try_reserve(1).map_err(|_| ENOMEM)?;
        let fd = self.next_open_fd::<U>()?;
        let slot = self.install(
            fd,
            Object::FsContext,
            2 | if flags == 1 { O_CLOEXEC } else { 0 },
        );
        self.contexts.push(FsContext { slot });
        Ok(fd)
    }

    pub(super) fn close_context(&mut self, slot: usize) {
        self.contexts.retain(|ctx| ctx.slot != slot);
    }
}
