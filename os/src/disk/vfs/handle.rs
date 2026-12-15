// SPDX-License-Identifier: GPL-3.0-only
//! Linux name_to_handle_at(2) and open_by_handle_at(2) file handles.
use super::{
    AT_FDCWD, Access, EFAULT, EINVAL, EISDIR, ELOOP, ENOENT, ENOTDIR, EROFS, Ext4, FIRST_INODE,
    FileState, O_CLOEXEC, O_CREAT, O_DIRECTORY, O_EXCL, O_NOATIME, O_NOFOLLOW, O_PATH, O_TRUNC,
    Object, OpenName, PathRef, ReadAt, ResolveOptions, Result, User, fat, fifo, mount, overlay,
    procfs, rtc,
};

const AT_SYMLINK_FOLLOW: usize = 0x400;
const AT_EMPTY_PATH: usize = 0x1000;
const MAX_HANDLE_SZ: u32 = 128;
const HANDLE_BYTES: u32 = 16;
const HANDLE_TYPE: i32 = 1;
const EOVERFLOW: isize = -75;
const EOPNOTSUPP: isize = -95;
const ESTALE: isize = -116;

impl FileState {
    pub(super) fn name_to_handle_at<U: User, R: ReadAt>(
        &self,
        fs: &mut Ext4<'_, R>,
        dirfd: usize,
        path_ptr: usize,
        handle_ptr: usize,
        mount_id_ptr: usize,
        flags: usize,
    ) -> Result<usize> {
        if flags & !(AT_SYMLINK_FOLLOW | AT_EMPTY_PATH) != 0 {
            return Err(EINVAL);
        }
        if handle_ptr == 0 || mount_id_ptr == 0 {
            return Err(EFAULT);
        }
        let mut header = [0u8; 8];
        U::load(handle_ptr, &mut header)?;
        let handle_bytes = u32::from_le_bytes(header[0..4].try_into().unwrap());
        if handle_bytes > MAX_HANDLE_SZ {
            return Err(EINVAL);
        }
        let dirfd = dirfd as i32 as isize as usize;
        let node = super::with_user_path::<U, _, isize>(path_ptr, |path| {
            if path.is_empty() {
                if flags & AT_EMPTY_PATH == 0 {
                    return Err(ENOENT);
                }
                return self.empty_path_metadata(fs, dirfd);
            }
            let base = self.base(fs, dirfd, path)?;
            self.resolve_entry(
                fs,
                base,
                path,
                flags & AT_SYMLINK_FOLLOW != 0,
                ResolveOptions::NONE,
                None,
                None,
                None,
            )
        })?;
        if procfs::is_proc(node.inode) {
            return Err(EOPNOTSUPP);
        }
        if !U::check(mount_id_ptr, 4, true) {
            return Err(EFAULT);
        }
        if handle_bytes < HANDLE_BYTES {
            U::store(handle_ptr, &HANDLE_BYTES.to_le_bytes())?;
            return Err(EOVERFLOW);
        }
        let generation = if node.inode >= FIRST_INODE {
            self.ram.borrow().node_generation(node.inode)?
        } else {
            0
        };
        let mut out = [0u8; 8 + HANDLE_BYTES as usize];
        out[0..4].copy_from_slice(&HANDLE_BYTES.to_le_bytes());
        out[4..8].copy_from_slice(&HANDLE_TYPE.to_le_bytes());
        out[8..12].copy_from_slice(&node.mount.to_le_bytes());
        out[12..16].copy_from_slice(&node.inode.to_le_bytes());
        out[16..20].copy_from_slice(&generation.to_le_bytes());
        out[20..24].copy_from_slice(&0u32.to_le_bytes());
        U::store(handle_ptr, &out)?;
        U::store(mount_id_ptr, &(node.mount as i32).to_le_bytes())?;
        Ok(0)
    }

    pub(super) fn open_by_handle_at<U: User, R: ReadAt>(
        &mut self,
        fs: &mut Ext4<'_, R>,
        mount_fd: usize,
        handle_ptr: usize,
        flags: usize,
    ) -> Result<usize> {
        use crate::linux_credentials::CAP_DAC_READ_SEARCH;
        if !self.credentials.capable(CAP_DAC_READ_SEARCH) {
            return Err(-1); // EPERM
        }
        let known = Self::known_open_flags();
        if flags & !known != 0 || (flags & O_PATH == 0 && flags & 3 == 3) {
            return Err(EINVAL);
        }
        if handle_ptr == 0 {
            return Err(EFAULT);
        }
        let mount_fd = mount_fd as i32 as isize as usize;
        let mount_file_mount = if mount_fd as isize != AT_FDCWD {
            let (_, mount_file) = self.open_file(mount_fd)?;
            match mount_file.object {
                Object::Node(_) => Some(mount_file.mount),
                _ => None,
            }
        } else {
            Some(self.processes[self.active].cwd.mount)
        };
        let mut header = [0u8; 8];
        U::load(handle_ptr, &mut header)?;
        let handle_bytes = u32::from_le_bytes(header[0..4].try_into().unwrap());
        let handle_type = i32::from_le_bytes(header[4..8].try_into().unwrap());
        if handle_bytes > MAX_HANDLE_SZ {
            return Err(EINVAL);
        }
        if handle_bytes != HANDLE_BYTES || handle_type != HANDLE_TYPE {
            return Err(EINVAL);
        }
        let mut raw = [0u8; HANDLE_BYTES as usize];
        U::load(handle_ptr.checked_add(8).ok_or(EFAULT)?, &mut raw)?;
        let mount_id = u32::from_le_bytes(raw[0..4].try_into().unwrap());
        let inode = u32::from_le_bytes(raw[4..8].try_into().unwrap());
        let generation = u32::from_le_bytes(raw[8..12].try_into().unwrap());

        if mount_file_mount.is_none_or(|m| m != mount_id) {
            return Err(ESTALE);
        }

        if inode >= FIRST_INODE {
            let ram = self.ram.borrow();
            let current_gen = ram.node_generation(inode).map_err(|_| ESTALE)?;
            if current_gen != generation || ram.unlinked(inode) {
                return Err(ESTALE);
            }
        }
        let meta = self.metadata(fs, inode).map_err(|_| ESTALE)?;
        if procfs::is_proc(inode) {
            return Err(ESTALE);
        }

        let path_only = flags & O_PATH != 0;
        let fd = self.next_open_fd::<U>()?;
        if path_only {
            if flags & O_DIRECTORY != 0 && !meta.is_directory() {
                return Err(ENOTDIR);
            }
            let slot = self.install(
                fd,
                Object::Node(inode),
                flags & (O_PATH | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC),
            );
            self.files[slot].as_mut().unwrap().mount = mount_id;
            self.open_names[slot] = OpenName::EMPTY;
            return Ok(fd);
        }
        if meta.is_symlink() {
            return Err(ELOOP);
        }
        if flags & O_DIRECTORY != 0 && !meta.is_directory() {
            return Err(ENOTDIR);
        }
        if meta.is_directory() && flags & (3 | O_TRUNC) != 0 {
            return Err(EISDIR);
        }
        let mut mask = match flags & 3 {
            0 => 4,
            1 => 2,
            _ => 6,
        };
        if flags & O_TRUNC != 0 && meta.is_file() {
            mask |= 2;
        }
        self.require(meta, Access::Filesystem, mask)?;
        if flags & O_NOATIME != 0 && !self.owns_or_capable(meta.uid) {
            return Err(-1);
        }
        let status = flags & !(O_CREAT | O_EXCL | O_TRUNC);
        if meta.mode & 0o170000 == fifo::S_IFIFO {
            return match self.open_fifo(
                PathRef {
                    inode,
                    mount: mount_id,
                },
                fd,
                status,
                0,
            ) {
                Ok(fd) => Ok(fd),
                Err(super::pipe::IoError::Errno(e)) => Err(e),
                Err(super::pipe::IoError::WouldBlock) => Err(super::EAGAIN),
            };
        }
        if let Some(number) = meta.device() {
            if self.mount_flags(mount_id) & mount::MS_NODEV != 0 {
                return Err(-13);
            }
            let device = self.open_device(meta, number)?;
            if (self.blocks.path(device).is_some()
                || super::loopdev::is_loop(device)
                || super::ramdisk::is_device(device))
                && flags & 3 != 0
                && self.blocks.overlaps_mount(device)
            {
                return Err(super::EBUSY);
            }
            if !rtc::is_memory_device(device)
                && !self.blocks.writable(device)
                && !self.loops.writable(device)
                && !(super::ramdisk::is_device(device) && self.ramdisk.borrow().writable())
                && flags & (3 | O_TRUNC) != 0
            {
                return Err(EROFS);
            }
            let slot = self.install(fd, Object::Node(inode), status);
            self.files[slot].as_mut().unwrap().device = Some(device);
            self.files[slot].as_mut().unwrap().mount = mount_id;
            return Ok(fd);
        }
        if flags & (3 | O_TRUNC) != 0 {
            self.check_mount_write(mount_id)?;
            self.check_tmpfs_writable(inode)?;
            if inode >= FIRST_INODE {
                let fs_flags = self.ram.borrow().fs_flags(inode).unwrap_or(0);
                if fs_flags & super::ram::FS_IMMUTABLE_FL != 0 {
                    return Err(-1);
                }
                if fs_flags & super::ram::FS_APPEND_FL != 0
                    && ((flags & 3 != 0 && flags & super::O_APPEND == 0) || flags & O_TRUNC != 0)
                {
                    return Err(-1);
                }
            } else if !fat::contains(inode) && !overlay::contains(inode) {
                return Err(EROFS);
            }
            if meta.is_file() {
                self.check_exec_write_access(inode)?;
            }
        }
        if flags & O_TRUNC != 0 && meta.is_file() {
            self.resize_node::<U, R>(fs, inode, 0)?;
        }
        let slot = self.install(fd, Object::Node(inode), status);
        self.files[slot].as_mut().unwrap().mount = mount_id;
        Ok(fd)
    }
}
