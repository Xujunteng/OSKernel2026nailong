// SPDX-License-Identifier: GPL-3.0-only
//! Named pipe inodes and suspended open handshakes.
use super::{
    EEXIST, EINVAL, ENOENT, Ext4, FileState, IoError, IoResult, MAX_PATH, O_NONBLOCK, Object,
    ReadAt, Result, User, pipe::FifoEnd,
};

pub(super) const S_IFIFO: u16 = 0o010000;

pub(super) struct PendingOpen {
    pub(super) mount: u32,
    tid: usize,
    pid: usize,
    end: FifoEnd,
    flags: usize,
}

impl FileState {
    pub(super) fn mknod<U: User, R: ReadAt>(
        &mut self,
        fs: &mut Ext4<'_, R>,
        fd: usize,
        ptr: usize,
        mode: u16,
        device: u32,
    ) -> Result<usize> {
        let kind = match mode & 0o170000 {
            S_IFIFO => S_IFIFO,
            0 | 0o100000 => 0o100000,
            kind @ (0o020000 | 0o060000 | 0o140000) => kind,
            _ => return Err(EINVAL),
        };
        let mut buffer = [0; MAX_PATH];
        let path = U::path(ptr, &mut buffer)?;
        let (parent, name) = self.parent_and_name(fs, fd, path, false, true)?;
        let parent = parent.inode;
        if super::fat::contains(parent) && kind != 0o100000 {
            return Err(-1); // EPERM: VFAT does not support special files.
        }
        match self.lookup(fs, parent, name) {
            Ok(_) => return Err(EEXIST),
            Err(ENOENT) => (),
            Err(error) => return Err(error),
        }
        // Linux vfs_mknod() exempts character device 0:0 (WHITEOUT_DEV) from CAP_MKNOD.
        let is_whiteout = kind == 0o020000 && device == 0;
        if matches!(kind, 0o020000 | 0o060000)
            && !is_whiteout
            && !self
                .credentials
                .capable(crate::linux_credentials::CAP_MKNOD)
        {
            return Err(-1);
        }
        let inode = if super::fat::contains(parent) {
            self.mount
                .borrow_mut()
                .create(&mut self.fat_media()?, parent, name)?
        } else if super::ext2::contains(parent) {
            let (mode, gid) = self.creation(self.metadata(fs, parent)?, kind | mode & 0o7777);
            let rdev = if matches!(kind, 0o020000 | 0o060000) {
                device
            } else {
                0
            };
            self.ext2_mount.borrow_mut().mknod(
                &mut self.ext2_media()?,
                parent,
                name,
                mode,
                rdev,
                self.credentials.uid.fs,
                gid,
                U::realtime().map_or(0, |t| t.0),
            )?
        } else {
            let (mode, gid) = self.creation(self.metadata(fs, parent)?, kind | mode & 0o7777);
            let rdev = if matches!(kind, 0o020000 | 0o060000) {
                device
            } else {
                0
            };
            let inode = if super::overlay::contains(parent) {
                self.overlay_mknod(fs, parent, name, mode, rdev, U::realtime())?
            } else {
                self.ram
                    .borrow_mut()
                    .add_device(parent, name, mode, rdev, U::realtime())?
            };
            self.assign_owner(inode, gid);
            inode
        };
        self.notify_node_event(
            inode,
            parent,
            Some(name),
            super::inotify::IN_CREATE,
            0,
            false,
            false,
        );
        Ok(0)
    }

    pub(super) fn open_fifo(
        &mut self,
        path: super::PathRef,
        fd: usize,
        flags: usize,
        tid: usize,
    ) -> IoResult {
        let access = flags & 3;
        let nonblock = flags & O_NONBLOCK != 0;
        if access != 2 && !nonblock {
            self.fifo_opens.try_reserve(1).map_err(|_| -12isize)?;
        }
        let (end, ready) =
            self.pipes
                .open_fifo(path.inode, access, nonblock, self.initial_pipe_capacity())?;
        if ready {
            let slot = self.install(fd, Object::Fifo(end), flags);
            self.files[slot].as_mut().unwrap().mount = path.mount;
            return Ok(fd);
        }
        self.fifo_opens.push(PendingOpen {
            mount: path.mount,
            tid,
            pid: self.processes[self.active].pid,
            end,
            flags,
        });
        Err(IoError::WouldBlock)
    }

    pub(super) fn retry_fifo_open<U: User>(&mut self, tid: usize) -> Option<IoResult> {
        let index = self.fifo_opens.iter().position(|open| open.tid == tid)?;
        if !self.pipes.fifo_connected(self.fifo_opens[index].end) {
            return Some(Err(IoError::WouldBlock));
        }
        let open = self.fifo_opens.swap_remove(index);
        Some(match self.next_open_fd::<U>() {
            Ok(fd) => {
                let slot = self.install(fd, Object::Fifo(open.end), open.flags);
                self.files[slot].as_mut().unwrap().mount = open.mount;
                Ok(fd)
            }
            Err(error) => {
                self.close_fifo(open.end);
                self.release_detached(open.mount);
                Err(error.into())
            }
        })
    }

    pub(crate) fn cancel_fifo_open(&mut self, tid: usize) {
        if let Some(index) = self.fifo_opens.iter().position(|open| open.tid == tid) {
            let open = self.fifo_opens.swap_remove(index);
            self.close_fifo(open.end);
            self.release_detached(open.mount);
        }
    }

    pub(super) fn cancel_fifo_process(&mut self, pid: usize) {
        while let Some(index) = self.fifo_opens.iter().position(|open| open.pid == pid) {
            let open = self.fifo_opens.swap_remove(index);
            self.close_fifo(open.end);
            self.release_detached(open.mount);
        }
    }

    pub(super) fn close_fifo(&mut self, end: FifoEnd) {
        self.pipes.close_fifo(&mut self.ram.borrow_mut(), end);
        self.collect(end.inode);
    }
}
