// SPDX-License-Identifier: GPL-3.0-only
//! A read-only VFAT mount on the suite's primary VirtIO disk.
use super::{
    EBUSY, EINVAL, ENODEV, ENOTDIR, Ext4, FileState, MAX_PATH, Object, ReadAt, Result, User, errno,
    ext4, fat, procfs, rtc,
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
        // Supported policy flags only. The underlying device is read-only.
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
        if options != 0 && !U::path(options, &mut path)?.is_empty() {
            return Err(EINVAL);
        }
        let source = U::path(source, &mut path)?;
        let Some([index @ b'1'..=b'4']) = source.strip_prefix("/dev/vda").map(str::as_bytes) else {
            return Err(ENODEV);
        };
        let partition = usize::from(index - b'0');
        let partition = fs
            .other_partition(partition)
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
        self.mount
            .get_mut()
            .attach(target.inode, partition, fs.storage())?;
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
        if cwd_inside || open_inside {
            return Err(EBUSY);
        }
        self.mount.get_mut().clear();
        Ok(0)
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
