// SPDX-License-Identifier: GPL-3.0-only
//! A VFAT mount on the suite's primary VirtIO disk.
use super::{
    EBUSY, EINVAL, ENODEV, ENOTDIR, EROFS, Ext4, FileState, MAX_PATH, Object, ReadAt, Result, User,
    errno, ext4, fat, procfs, rtc,
};

impl FileState {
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
        // Existing callers can mount read-only without specifying any options.
        const ACCEPTED: usize = 1 | 2 | 4 | 8 | 1024 | 2048 | 4096 | 2097152;
        if flags & !ACCEPTED != 0 {
            return Err(EINVAL);
        }
        if self.mount.get_mut().covered != 0 {
            return Err(EBUSY);
        }
        let mut path = [0; MAX_PATH];
        if U::path(kind, &mut path)? != "vfat" {
            return Err(ENODEV);
        }
        let writable = if options == 0 {
            false
        } else {
            match U::path(options, &mut path)? {
                "" => false,
                "rw" if flags & 1 == 0 => true,
                _ => return Err(EINVAL),
            }
        };
        let source = U::path(source, &mut path)?;
        let Some([index @ b'1'..=b'4']) = source.strip_prefix("/dev/vda").map(str::as_bytes) else {
            return Err(ENODEV);
        };
        let number = index - b'0';
        let partition = fs
            .other_partition(usize::from(number))
            .map_err(errno)?
            .ok_or(ENODEV)?;
        let cwd = self.processes[self.active].cwd;
        let target = self.resolve(fs, cwd, U::path(target, &mut path)?, true)?;
        if !target.is_directory() {
            return Err(ENOTDIR);
        }
        if target.inode == ext4::ROOT || procfs::is_proc(target.inode) || target.inode == rtc::DEV {
            return Err(EBUSY);
        }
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
        if target.inode != fat::FIRST {
            return Err(EINVAL);
        }
        let cwd_inside = self
            .processes
            .iter()
            .any(|table| table.pid != 0 && fat::contains(table.cwd));
        let open_inside = self
            .files
            .iter()
            .flatten()
            .any(|file| matches!(file.object, Object::Node(inode) if fat::contains(inode)));
        if cwd_inside || open_inside || self.proc.keeps_image(fat::contains) {
            return Err(EBUSY);
        }
        self.mount.get_mut().flush(fs.storage())?;
        self.mount.get_mut().clear();
        Ok(0)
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
            for byte in &path[start..MAX_PATH - 1] {
                view.append(match byte {
                    b' ' => b"\\040",
                    b'\t' => b"\\011",
                    b'\n' => b"\\012",
                    b'\\' => b"\\134",
                    other => core::slice::from_ref(other),
                });
            }
            view.append(if mount.writable() {
                b" vfat rw 0 0\n"
            } else {
                b" vfat ro 0 0\n"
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
    fn append(&mut self, bytes: &[u8]) {
        let skip = self.offset.min(bytes.len() as u64) as usize;
        self.offset -= skip as u64;
        let count = (bytes.len() - skip).min(self.output.len() - self.len);
        self.output[self.len..self.len + count].copy_from_slice(&bytes[skip..skip + count]);
        self.len += count;
    }
}
