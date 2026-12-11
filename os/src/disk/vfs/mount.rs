// SPDX-License-Identifier: GPL-3.0-only
//! Mounts of RAM-backed tmpfs and VFAT on the primary VirtIO disk.
use super::{
    EBUSY, EINVAL, ENODEV, ENOTDIR, EROFS, Ext4, FIRST_INODE, FileState, MAX_PATH, Object, ReadAt,
    Result, User, errno, ext4, fat, procfs, rtc,
};

const MS_RDONLY: usize = 1;
const MS_REMOUNT: usize = 32;
const TMPFS_FLAGS: usize = MS_RDONLY | 2 | 4 | MS_REMOUNT | 32768;
const TMPFS_MOUNTS: usize = 8;

#[derive(Clone, Copy)]
pub(super) struct Tmpfs {
    pub(super) root: u32,
    pub(super) covered: u32,
    pub(super) read_only: bool,
}

impl FileState {
    pub(super) fn tmpfs_for(&self, inode: u32) -> Option<&Tmpfs> {
        if inode < FIRST_INODE || self.tmpfs.is_empty() {
            return None;
        }
        self.tmpfs_root(self.ram.borrow().mount_root(inode))
    }

    pub(super) fn tmpfs_root(&self, inode: u32) -> Option<&Tmpfs> {
        self.tmpfs.iter().find(|mount| mount.root == inode)
    }

    pub(super) fn check_tmpfs_writable(&self, inode: u32) -> Result<()> {
        if self.tmpfs_for(inode).is_some_and(|mount| mount.read_only) {
            return Err(EROFS);
        }
        Ok(())
    }

    pub(super) fn filesystem_id(&self, inode: u32) -> u32 {
        if fat::contains(inode) {
            fat::FIRST
        } else if procfs::is_proc(inode) {
            procfs::ROOT
        } else if inode >= FIRST_INODE {
            self.ram.borrow().mount_root(inode)
        } else {
            0
        }
    }

    pub(super) fn stat_device(&self, inode: u32) -> u32 {
        self.tmpfs_for(inode)
            .map_or(0, |mount| mount.root - FIRST_INODE + 1)
    }

    fn attach_tmpfs<U: User>(
        &mut self,
        covered: u32,
        flags: usize,
        options: &str,
    ) -> Result<usize> {
        if self.tmpfs.len() == TMPFS_MOUNTS {
            return Err(-28); // ENOSPC
        }
        self.tmpfs.try_reserve(1).map_err(|_| -12isize)?;
        let mut mode = 0o1777;
        let (mut uid, mut gid) = (0, 0);
        for option in options.split(',').filter(|option| !option.is_empty()) {
            let (key, value) = option.split_once('=').ok_or(EINVAL)?;
            match key {
                "mode" => {
                    mode = u16::from_str_radix(value, 8).map_err(|_| EINVAL)?;
                    if mode & !0o7777 != 0 {
                        return Err(EINVAL);
                    }
                }
                "uid" => uid = value.parse::<u32>().map_err(|_| EINVAL)?,
                "gid" => gid = value.parse::<u32>().map_err(|_| EINVAL)?,
                _ => return Err(EINVAL),
            }
        }
        if uid == u32::MAX || gid == u32::MAX {
            return Err(EINVAL);
        }
        let now = U::realtime();
        let mut ram = self.ram.borrow_mut();
        let root = ram.add_mount(mode, now)?;
        ram.chown(root, uid, gid, now)?;
        self.tmpfs.push(Tmpfs {
            root,
            covered,
            read_only: flags & MS_RDONLY != 0,
        });
        Ok(0)
    }

    fn remount_tmpfs(&mut self, root: u32, read_only: bool) -> Result<usize> {
        let mount = self
            .tmpfs
            .iter_mut()
            .find(|mount| mount.root == root)
            .ok_or(EINVAL)?;
        let ram = self.ram.borrow();
        if read_only
            && !mount.read_only
            && (ram.mount_has_mappings(root, true)
                || self.files.iter().flatten().any(|file| {
                    matches!(file.object, Object::Node(inode)
                        if file.flags & 3 != 0 && ram.mount_root(inode) == root)
                }))
        {
            return Err(EBUSY);
        }
        mount.read_only = read_only;
        Ok(0)
    }

    pub(super) fn tmpfs_parent<R: ReadAt>(
        &self,
        fs: &mut Ext4<'_, R>,
        mount: &Tmpfs,
    ) -> Result<u32> {
        if fat::contains(mount.covered) {
            self.mounted_parent(fs, mount.covered)
        } else {
            Ok(self.lookup_underlying(fs, mount.covered, b"..")?.inode)
        }
    }

    // Keep the mount pathname buffer off the general syscall dispatch frame.
    #[inline(never)]
    pub(super) fn mount<U: User, R: ReadAt>(
        &mut self,
        fs: &mut Ext4<'_, R>,
        source: usize,
        target: usize,
        kind: usize,
        flags: usize,
        options: usize,
    ) -> Result<usize> {
        const ACCEPTED: usize = TMPFS_FLAGS | 8 | 1024 | 2048 | 4096 | 2097152;
        if flags & !ACCEPTED != 0 {
            return Err(EINVAL);
        }
        let mut path = [0; MAX_PATH];
        if flags & MS_REMOUNT != 0 {
            if flags & !TMPFS_FLAGS != 0 {
                return Err(EINVAL);
            }
            let cwd = self.processes[self.active].cwd;
            let target = self.resolve(fs, cwd, U::path(target, &mut path)?, true)?;
            if options != 0 && !U::path(options, &mut path)?.is_empty() {
                return Err(EINVAL);
            }
            return self.remount_tmpfs(target.inode, flags & MS_RDONLY != 0);
        }
        let tmpfs = match U::path(kind, &mut path)? {
            "tmpfs" => true,
            "vfat" => false,
            _ => return Err(ENODEV),
        };
        let mut fat_device = None;
        if tmpfs {
            if flags & !TMPFS_FLAGS != 0 {
                return Err(EINVAL);
            }
        } else {
            // Preserve the original VFAT flag set.
            if flags & 32768 != 0 {
                return Err(EINVAL);
            }
            if self.mount.get_mut().covered != 0 {
                return Err(EBUSY);
            }
            // Probe the actual partition before resolving the target, as for
            // the existing VFAT interface.
            let source = U::path(source, &mut path)?;
            let Some([index @ b'1'..=b'4']) = source.strip_prefix("/dev/vda").map(str::as_bytes)
            else {
                return Err(ENODEV);
            };
            let number = index - b'0';
            let partition = fs
                .other_partition(usize::from(number))
                .map_err(errno)?
                .ok_or(ENODEV)?;
            fat_device = Some((number, partition));
        }
        let cwd = self.processes[self.active].cwd;
        let target = self.resolve(fs, cwd, U::path(target, &mut path)?, true)?;
        if !target.is_directory() {
            return Err(ENOTDIR);
        }
        if matches!(target.inode, ext4::ROOT | rtc::DEV | fat::FIRST)
            || procfs::is_proc(target.inode)
            || self.tmpfs_root(target.inode).is_some()
        {
            return Err(EBUSY);
        }
        let options = if options == 0 {
            ""
        } else {
            U::path(options, &mut path)?
        };
        let Some((number, partition)) = fat_device else {
            // tmpfs is a nodev filesystem. The source argument need not name a device.
            return self.attach_tmpfs::<U>(target.inode, flags, options);
        };
        let writable = match options {
            "" => false,
            "rw" if flags & MS_RDONLY == 0 => true,
            _ => return Err(EINVAL),
        };
        if writable && !fs.storage().can_write() {
            return Err(EROFS);
        }
        self.mount
            .get_mut()
            .attach(target.inode, number, partition, writable, fs.storage())?;
        Ok(0)
    }

    #[inline(never)]
    pub(super) fn unmount<U: User, R: ReadAt>(
        &mut self,
        fs: &mut Ext4<'_, R>,
        target: usize,
        flags: usize,
    ) -> Result<usize> {
        if flags != 0 {
            return Err(EINVAL);
        }
        let mut path = [0; MAX_PATH];
        let cwd = self.processes[self.active].cwd;
        let target = self.resolve(fs, cwd, U::path(target, &mut path)?, true)?;
        if let Some(slot) = self
            .tmpfs
            .iter()
            .position(|mount| mount.root == target.inode)
        {
            let root = target.inode;
            let inside = |inode| self.ram.borrow().mount_root(inode) == root;
            if self.mount_busy(inside)
                || self.ram.borrow().mount_has_mappings(root, false)
                || self.tmpfs.iter().any(|mount| inside(mount.covered))
                || inside(self.mount.borrow().covered)
            {
                return Err(EBUSY);
            }
            self.notify_unmount_fs(root);
            self.ram.borrow_mut().remove_mount(root);
            self.tmpfs.remove(slot);
            return Ok(0);
        }
        if target.inode != fat::FIRST {
            return Err(EINVAL);
        }
        if self.mount_busy(fat::contains)
            || self.tmpfs.iter().any(|mount| fat::contains(mount.covered))
        {
            return Err(EBUSY);
        }
        self.notify_unmount_fs(fat::FIRST);
        self.mount.get_mut().flush(fs.storage())?;
        self.mount.get_mut().clear();
        Ok(0)
    }

    fn mount_busy(&self, inside: impl Fn(u32) -> bool) -> bool {
        let process_inside = self
            .processes
            .iter()
            .any(|table| table.pid != 0 && (inside(table.cwd) || inside(table.root)));
        let open_inside = self
            .files
            .iter()
            .flatten()
            .any(|file| file.object.inode().is_some_and(&inside));
        process_inside
            || open_inside
            || self.pipes.has_fifo(&inside)
            || self.proc.keeps_image(inside)
    }

    #[inline(never)]
    pub(super) fn read_mounts<R: ReadAt>(
        &self,
        fs: &mut Ext4<'_, R>,
        offset: u64,
        output: &mut [u8],
    ) -> Result<usize> {
        let mut view = MountTable {
            offset,
            output,
            len: 0,
        };
        view.append(if fs.is_partitioned() {
            b"/dev/vda1"
        } else {
            b"/dev/vda"
        });
        view.append(b" / ext4 ro 0 0\nproc /proc proc ro 0 0\n");
        let mount = self.mount.borrow();
        if mount.covered != 0 && view.len < view.output.len() {
            let mut path = [0; MAX_PATH];
            let start = self.directory_path(fs, mount.covered, &mut path, false)?;
            view.append(b"/dev/vda");
            view.append(&[b'0' + mount.partition_number, b' ']);
            view.append_path(&path[start..MAX_PATH - 1]);
            view.append(if mount.writable() {
                b" vfat rw 0 0\n"
            } else {
                b" vfat ro 0 0\n"
            });
        }
        for mount in &self.tmpfs {
            if view.len == view.output.len() {
                break;
            }
            let mut path = [0; MAX_PATH];
            let start = self.directory_path(fs, mount.covered, &mut path, false)?;
            view.append(b"tmpfs ");
            view.append_path(&path[start..MAX_PATH - 1]);
            view.append(if mount.read_only {
                b" tmpfs ro 0 0\n"
            } else {
                b" tmpfs rw 0 0\n"
            });
        }
        Ok(view.len)
    }

    pub(super) fn mounted_parent<R: ReadAt>(
        &self,
        fs: &mut Ext4<'_, R>,
        inode: u32,
    ) -> Result<u32> {
        let mount = self.mount.borrow();
        if inode == fat::FIRST {
            Ok(self.lookup_underlying(fs, mount.covered, b"..")?.inode)
        } else {
            mount.parent(inode)
        }
    }
}

struct MountTable<'a> {
    offset: u64,
    output: &'a mut [u8],
    len: usize,
}

impl MountTable<'_> {
    fn append_path(&mut self, path: &[u8]) {
        for byte in path {
            self.append(match byte {
                b' ' => b"\\040",
                b'\t' => b"\\011",
                b'\n' => b"\\012",
                b'\\' => b"\\134",
                other => core::slice::from_ref(other),
            });
        }
    }

    fn append(&mut self, bytes: &[u8]) {
        let skip = self.offset.min(bytes.len() as u64) as usize;
        self.offset -= skip as u64;
        let count = (bytes.len() - skip).min(self.output.len() - self.len);
        self.output[self.len..self.len + count].copy_from_slice(&bytes[skip..skip + count]);
        self.len += count;
    }
}
