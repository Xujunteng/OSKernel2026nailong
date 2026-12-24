// SPDX-License-Identifier: GPL-3.0-only
//! Extended attributes (xattr) syscalls for RAM/tmpfs inodes.
use super::{
    AT_FDCWD, Access, EBADF, EFAULT, EINVAL, ERANGE, EROFS, Ext4, FIRST_INODE, FileState, MAX_PATH,
    Metadata, O_PATH, Object, ReadAt, Result, User,
};
use alloc::vec::Vec;

const EPERM: isize = -1;
const E2BIG: isize = -7;
const ENOMEM: isize = -12;
const ENODATA: isize = -61;
const EOPNOTSUPP: isize = -95;

const XATTR_CREATE: u32 = 1;
const XATTR_REPLACE: u32 = 2;
const XATTR_NAME_MAX: usize = 255;
const XATTR_SIZE_MAX: usize = 65536;
const XATTR_LIST_MAX: usize = 65536;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Namespace {
    User,
    Trusted,
    Security,
}

fn classify_xattr_name(name: &[u8]) -> Result<Namespace> {
    let Some(dot) = name.iter().position(|&b| b == b'.') else {
        return Err(EOPNOTSUPP);
    };
    let (prefix, rest) = name.split_at(dot + 1);
    let ns = match prefix {
        b"user." => Namespace::User,
        b"trusted." => Namespace::Trusted,
        b"security." => Namespace::Security,
        _ => return Err(EOPNOTSUPP),
    };
    if rest.is_empty() {
        return Err(EINVAL);
    }
    Ok(ns)
}

impl FileState {
    fn check_xattr_permission(&self, meta: Metadata, ns: Namespace, write: bool) -> Result<()> {
        match ns {
            Namespace::User => {
                if self.is_cgroup(meta.inode) {
                    return Err(EOPNOTSUPP);
                }
                if !meta.is_file() && !meta.is_directory() {
                    return Err(if write { EPERM } else { ENODATA });
                }
                if write {
                    if meta.is_directory()
                        && meta.mode & 0o1000 != 0
                        && !self.owns_or_capable(meta.uid)
                    {
                        return Err(EPERM);
                    }
                    self.require(meta, Access::Filesystem, 2)?;
                } else {
                    self.require(meta, Access::Filesystem, 4)?;
                }
            }
            Namespace::Trusted => {
                if !self
                    .credentials
                    .capable(crate::linux_credentials::CAP_SYS_ADMIN)
                {
                    return Err(if write { EPERM } else { ENODATA });
                }
            }
            Namespace::Security => {
                if write
                    && !self
                        .credentials
                        .capable(crate::linux_credentials::CAP_SYS_ADMIN)
                {
                    return Err(EPERM);
                }
            }
        }
        Ok(())
    }
}

#[derive(Clone, Copy)]
enum XattrTarget {
    Path(usize),
    Link(usize),
    Fd(usize),
}

fn load_xattr_name<U: User>(ptr: usize, buf: &mut [u8; XATTR_NAME_MAX + 2]) -> Result<&[u8]> {
    if ptr == 0 {
        return Err(EFAULT);
    }
    let mut len = 0usize;
    while len < buf.len() {
        let mut byte = [0u8; 1];
        U::load(ptr + len, &mut byte)?;
        if byte[0] == 0 {
            if len == 0 {
                return Err(ERANGE);
            }
            if len > XATTR_NAME_MAX {
                return Err(ERANGE);
            }
            return Ok(&buf[..len]);
        }
        buf[len] = byte[0];
        len += 1;
    }
    Err(ERANGE)
}

impl FileState {
    // 按 fd 操作已有打开对象时不再解析一遍原路径。仅用于路径定位的 O_PATH
    // 描述符还要单独判断，持有节点标识不等于可以读写它的扩展属性。
    fn xattr_target<U: User, R: ReadAt>(
        &self,
        fs: &mut Ext4<'_, R>,
        target: XattrTarget,
    ) -> Result<super::Located> {
        match target {
            XattrTarget::Fd(fd) => {
                let (_, file) = self.open_file(fd as i32 as isize as usize)?;
                if file.flags & O_PATH != 0 {
                    return Err(EBADF);
                }
                match file.object {
                    Object::Node(_)
                    | Object::Fifo(_)
                    | Object::PipeRead(_)
                    | Object::PipeWrite(_)
                    | Object::UnixStream(_)
                    | Object::UnixSocket(_) => self.fd_metadata(fs, fd as i32 as isize as usize),
                    #[cfg(any(target_arch = "riscv64", target_arch = "loongarch64"))]
                    Object::Socket(_) => self.fd_metadata(fs, fd as i32 as isize as usize),
                    _ => Err(EOPNOTSUPP),
                }
            }
            XattrTarget::Path(ptr) | XattrTarget::Link(ptr) => {
                let follow = matches!(target, XattrTarget::Path(_));
                let mut path_buf = [0u8; MAX_PATH];
                let path = U::path(ptr, &mut path_buf)?;
                let base = self.base(fs, AT_FDCWD as usize, path)?;
                self.resolve(fs, base, path, follow)
            }
        }
    }

    #[inline(never)]
    pub(super) fn xattr_syscall<U: User, R: ReadAt>(
        &mut self,
        fs: &mut Ext4<'_, R>,
        id: usize,
        [raw_target, arg1, arg2, arg3, arg4, _]: [usize; 6],
    ) -> Result<usize> {
        let target = match (id - 5) % 3 {
            0 => XattrTarget::Path(raw_target),
            1 => XattrTarget::Link(raw_target),
            _ => XattrTarget::Fd(raw_target),
        };
        match id {
            5..=7 => self.do_setxattr::<U, R>(fs, target, arg1, arg2, arg3, arg4 as u32),
            8..=10 => self.do_getxattr::<U, R>(fs, target, arg1, arg2, arg3),
            11..=13 => self.do_listxattr::<U, R>(fs, target, arg1, arg2),
            14..=16 => self.do_removexattr::<U, R>(fs, target, arg1),
            _ => Err(super::ENOSYS),
        }
    }

    fn do_setxattr<U: User, R: ReadAt>(
        &mut self,
        fs: &mut Ext4<'_, R>,
        target: XattrTarget,
        name_ptr: usize,
        value_ptr: usize,
        size: usize,
        flags: u32,
    ) -> Result<usize> {
        if flags & !(XATTR_CREATE | XATTR_REPLACE) != 0 || flags == (XATTR_CREATE | XATTR_REPLACE) {
            return Err(EINVAL);
        }
        if size > XATTR_SIZE_MAX {
            return Err(E2BIG);
        }
        let mut name_buf = [0u8; XATTR_NAME_MAX + 2];
        let name = load_xattr_name::<U>(name_ptr, &mut name_buf)?;
        let mut value = Vec::new();
        if size != 0 {
            if value_ptr == 0 {
                return Err(EFAULT);
            }
            value.try_reserve_exact(size).map_err(|_| ENOMEM)?;
            value.resize(size, 0);
            U::load(value_ptr, &mut value)?;
        }
        let meta = self.xattr_target::<U, R>(fs, target)?;
        if super::procfs::is_proc(meta.inode) || super::fat::contains(meta.inode) {
            self.check_mount_write(meta.mount)?;
            return Err(EOPNOTSUPP);
        }
        let ns = classify_xattr_name(name)?;
        self.check_mount_write(meta.mount)?;
        if super::ext2::contains(meta.inode) {
            if !self.ext2_mount.borrow().writable() {
                return Err(EROFS);
            }
            if ns == Namespace::User && !self.ext2_mount.borrow().user_xattr() {
                return Err(EOPNOTSUPP);
            }
            self.check_xattr_permission(meta.meta, ns, true)?;
            self.ext2_mount.borrow_mut().set_xattr(
                &mut self.ext2_media()?,
                meta.inode,
                name,
                &value,
                flags == XATTR_CREATE,
                flags == XATTR_REPLACE,
                U::realtime().map_or(0, |t| t.0),
            )?;
            self.notify_ram_inode(meta.inode, super::inotify::IN_ATTRIB, meta.is_directory());
            return Ok(0);
        }
        self.check_xattr_permission(meta.meta, ns, true)?;
        let target_ram = if super::overlay::contains(meta.inode) {
            if meta.is_directory() {
                self.overlay_ensure_upper_dir(fs, meta.inode, U::realtime())?
            } else {
                self.overlay_copy_up_file(fs, meta.inode, false, U::realtime())?
            }
        } else {
            self.check_tmpfs_writable(meta.inode)?;
            if meta.inode < FIRST_INODE {
                return Err(if !meta.is_file() && !meta.is_directory() {
                    EOPNOTSUPP
                } else {
                    EROFS
                });
            }
            meta.inode
        };
        if super::ext2::contains(target_ram) {
            if ns == Namespace::User && !self.ext2_mount.borrow().user_xattr() {
                return Err(EOPNOTSUPP);
            }
            self.ext2_mount.borrow_mut().set_xattr(
                &mut self.ext2_media()?,
                target_ram,
                name,
                &value,
                flags == XATTR_CREATE,
                flags == XATTR_REPLACE,
                U::realtime().map_or(0, |t| t.0),
            )?;
        } else {
            self.ram.borrow_mut().set_xattr(
                target_ram,
                name,
                &value,
                flags == XATTR_CREATE,
                flags == XATTR_REPLACE,
                U::realtime(),
            )?;
        }
        self.notify_ram_inode(meta.inode, super::inotify::IN_ATTRIB, meta.is_directory());
        Ok(0)
    }

    fn do_getxattr<U: User, R: ReadAt>(
        &self,
        fs: &mut Ext4<'_, R>,
        target: XattrTarget,
        name_ptr: usize,
        value_ptr: usize,
        size: usize,
    ) -> Result<usize> {
        let mut name_buf = [0u8; XATTR_NAME_MAX + 2];
        let name = load_xattr_name::<U>(name_ptr, &mut name_buf)?;
        let meta = self.xattr_target::<U, R>(fs, target)?;
        let real_inode = if super::overlay::contains(meta.inode) {
            if name.starts_with(b"trusted.overlay.") {
                return Err(ENODATA);
            }
            self.overlay_real_inode(meta.inode)?
        } else {
            meta.inode
        };
        if super::procfs::is_proc(real_inode) || super::fat::contains(real_inode) {
            return Err(EOPNOTSUPP);
        }
        let ns = classify_xattr_name(name)?;
        if super::ext2::contains(real_inode) {
            if ns == Namespace::User && !self.ext2_mount.borrow().user_xattr() {
                return Err(EOPNOTSUPP);
            }
            self.check_xattr_permission(meta.meta, ns, false)?;
            let clamped = size.min(XATTR_SIZE_MAX);
            let data =
                self.ext2_mount
                    .borrow()
                    .get_xattr(&mut self.ext2_media()?, real_inode, name)?;
            let len = data.len();
            if size == 0 {
                return Ok(len);
            }
            if len > clamped {
                return Err(ERANGE);
            }
            if len != 0 {
                if value_ptr == 0 {
                    return Err(EFAULT);
                }
                U::store(value_ptr, &data)?;
            }
            return Ok(len);
        }
        self.check_xattr_permission(meta.meta, ns, false)?;
        if real_inode < FIRST_INODE {
            return Err(EOPNOTSUPP);
        }
        let clamped = size.min(XATTR_SIZE_MAX);
        let ram = self.ram.borrow();
        let data = ram.get_xattr(real_inode, name)?;
        let len = data.len();
        if size == 0 {
            return Ok(len);
        }
        if len > clamped {
            return Err(ERANGE);
        }
        if len != 0 {
            if value_ptr == 0 {
                return Err(EFAULT);
            }
            let mut copy = Vec::new();
            copy.try_reserve_exact(len).map_err(|_| ENOMEM)?;
            copy.extend_from_slice(data);
            drop(ram);
            U::store(value_ptr, &copy)?;
        }
        Ok(len)
    }

    fn do_listxattr<U: User, R: ReadAt>(
        &self,
        fs: &mut Ext4<'_, R>,
        target: XattrTarget,
        list_ptr: usize,
        size: usize,
    ) -> Result<usize> {
        let meta = self.xattr_target::<U, R>(fs, target)?;
        let is_overlay = super::overlay::contains(meta.inode);
        let real_inode = if is_overlay {
            self.overlay_real_inode(meta.inode)?
        } else {
            meta.inode
        };
        if super::procfs::is_proc(real_inode) || super::fat::contains(real_inode) {
            return Err(EOPNOTSUPP);
        }
        if super::ext2::contains(real_inode) {
            let allow_user =
                (meta.is_file() || meta.is_directory()) && self.ext2_mount.borrow().user_xattr();
            let allow_trusted = self
                .credentials
                .capable(crate::linux_credentials::CAP_SYS_ADMIN);
            let include = |name: &[u8]| {
                (allow_user || !name.starts_with(b"user."))
                    && (allow_trusted || !name.starts_with(b"trusted."))
                    && (!is_overlay || !name.starts_with(b"trusted.overlay."))
            };
            let clamped = size.min(XATTR_LIST_MAX);
            if size == 0 {
                return self.ext2_mount.borrow().list_xattr(
                    &mut self.ext2_media()?,
                    real_inode,
                    include,
                    None,
                );
            }
            let total = self.ext2_mount.borrow().list_xattr(
                &mut self.ext2_media()?,
                real_inode,
                include,
                None,
            )?;
            if total > XATTR_LIST_MAX {
                return Err(E2BIG);
            }
            if total > clamped {
                return Err(ERANGE);
            }
            if total != 0 {
                if list_ptr == 0 {
                    return Err(EFAULT);
                }
                let mut buf = Vec::new();
                buf.try_reserve_exact(total).map_err(|_| ENOMEM)?;
                buf.resize(total, 0);
                self.ext2_mount.borrow().list_xattr(
                    &mut self.ext2_media()?,
                    real_inode,
                    include,
                    Some(&mut buf),
                )?;
                U::store(list_ptr, &buf)?;
            }
            return Ok(total);
        }
        if real_inode < FIRST_INODE {
            if !meta.is_file() && !meta.is_directory() {
                return Ok(0);
            }
            return Err(EOPNOTSUPP);
        }
        let allow_user = meta.is_file() || meta.is_directory();
        let allow_trusted = self
            .credentials
            .capable(crate::linux_credentials::CAP_SYS_ADMIN);
        let include = |name: &[u8]| {
            (allow_user || !name.starts_with(b"user."))
                && (allow_trusted || !name.starts_with(b"trusted."))
                && (!is_overlay || !name.starts_with(b"trusted.overlay."))
        };
        let clamped = size.min(XATTR_LIST_MAX);
        if size == 0 {
            return self.ram.borrow().list_xattr(real_inode, include, None);
        }
        let total = self.ram.borrow().list_xattr(real_inode, include, None)?;
        if total > XATTR_LIST_MAX {
            return Err(E2BIG);
        }
        if total > clamped {
            return Err(ERANGE);
        }
        if total != 0 {
            if list_ptr == 0 {
                return Err(EFAULT);
            }
            let mut buf = Vec::new();
            buf.try_reserve_exact(total).map_err(|_| ENOMEM)?;
            buf.resize(total, 0);
            self.ram
                .borrow()
                .list_xattr(real_inode, include, Some(&mut buf))?;
            U::store(list_ptr, &buf)?;
        }
        Ok(total)
    }

    fn do_removexattr<U: User, R: ReadAt>(
        &mut self,
        fs: &mut Ext4<'_, R>,
        target: XattrTarget,
        name_ptr: usize,
    ) -> Result<usize> {
        let mut name_buf = [0u8; XATTR_NAME_MAX + 2];
        let name = load_xattr_name::<U>(name_ptr, &mut name_buf)?;
        let meta = self.xattr_target::<U, R>(fs, target)?;
        if super::procfs::is_proc(meta.inode) || super::fat::contains(meta.inode) {
            self.check_mount_write(meta.mount)?;
            return Err(EOPNOTSUPP);
        }
        let ns = classify_xattr_name(name)?;
        self.check_mount_write(meta.mount)?;
        if super::ext2::contains(meta.inode) {
            if !self.ext2_mount.borrow().writable() {
                return Err(EROFS);
            }
            if ns == Namespace::User && !self.ext2_mount.borrow().user_xattr() {
                return Err(EOPNOTSUPP);
            }
            self.check_xattr_permission(meta.meta, ns, true)?;
            self.ext2_mount.borrow_mut().remove_xattr(
                &mut self.ext2_media()?,
                meta.inode,
                name,
                U::realtime().map_or(0, |t| t.0),
            )?;
            self.notify_ram_inode(meta.inode, super::inotify::IN_ATTRIB, meta.is_directory());
            return Ok(0);
        }
        self.check_xattr_permission(meta.meta, ns, true)?;
        let target_ram = if super::overlay::contains(meta.inode) {
            if meta.is_directory() {
                self.overlay_ensure_upper_dir(fs, meta.inode, U::realtime())?
            } else {
                self.overlay_copy_up_file(fs, meta.inode, false, U::realtime())?
            }
        } else {
            self.check_tmpfs_writable(meta.inode)?;
            if meta.inode < FIRST_INODE {
                return Err(if !meta.is_file() && !meta.is_directory() {
                    EOPNOTSUPP
                } else {
                    EROFS
                });
            }
            meta.inode
        };
        if super::ext2::contains(target_ram) {
            if ns == Namespace::User && !self.ext2_mount.borrow().user_xattr() {
                return Err(EOPNOTSUPP);
            }
            self.ext2_mount.borrow_mut().remove_xattr(
                &mut self.ext2_media()?,
                target_ram,
                name,
                U::realtime().map_or(0, |t| t.0),
            )?;
        } else {
            self.ram
                .borrow_mut()
                .remove_xattr(target_ram, name, U::realtime())?;
        }
        self.notify_ram_inode(meta.inode, super::inotify::IN_ATTRIB, meta.is_directory());
        Ok(0)
    }
}
