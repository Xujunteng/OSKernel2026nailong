// SPDX-License-Identifier: GPL-3.0-only
//! Mounts of RAM-backed tmpfs and VFAT on registered VirtIO volumes.
use super::{
    EBUSY, EINVAL, ENODEV, ENOTDIR, EROFS, Ext4, FIRST_INODE, FileState, MAX_PATH, Object, ReadAt,
    Result, User, errno, ext2, ext4, fat, overlay, procfs, rtc,
};
use alloc::vec::Vec;
use core::fmt::Write;
use procfs::ProcOutput;

#[path = "mount_api.rs"]
mod mount_api;
pub(super) use mount_api::mount_bits;

pub(super) const MS_RDONLY: usize = 1;
const MS_NOSUID: usize = 2;
pub(super) const MS_NODEV: usize = 4;
pub(super) const MS_NOEXEC: usize = 8;
const MS_REMOUNT: usize = 32;
const MS_NOSYMFOLLOW: usize = 256;
pub(super) const MS_NOATIME: usize = 1024;
pub(super) const MS_NODIRATIME: usize = 2048;
const MS_BIND: usize = 4096;
const MS_MOVE: usize = 8192;
const MS_REC: usize = 1 << 14;
const MS_SILENT: usize = 1 << 15;
const MS_UNBINDABLE: usize = 1 << 17;
const MS_PRIVATE: usize = 1 << 18;
const MS_SLAVE: usize = 1 << 19;
const MS_SHARED: usize = 1 << 20;
pub(super) const MS_RELATIME: usize = 1 << 21;
pub(super) const MS_STRICTATIME: usize = 1 << 24;
const MS_MGC_MSK: usize = 0xffff_0000;
const MS_MGC_VAL: usize = 0xc0ed_0000;
const MS_PROPAGATION: usize = MS_UNBINDABLE | MS_PRIVATE | MS_SLAVE | MS_SHARED;

/// Mount instance attribute flags (excluding operation flags and MS_SILENT).
const MOUNT_ATTR_FLAGS: usize = MS_RDONLY
    | MS_NOSUID
    | MS_NODEV
    | MS_NOEXEC
    | MS_NOSYMFOLLOW
    | MS_NOATIME
    | MS_NODIRATIME
    | MS_RELATIME
    | MS_STRICTATIME;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MountOp {
    New { attrs: usize },
    Remount { attrs: usize },
    BindRemount { attrs: usize },
    Bind { recursive: bool },
    Move,
    Propagation { flag: usize, recursive: bool },
}

fn parse_mount_op(raw_flags: usize) -> Result<MountOp> {
    let mut flags = raw_flags;
    if flags & MS_MGC_MSK == MS_MGC_VAL {
        flags &= !MS_MGC_MSK;
    }
    flags &= !MS_SILENT;
    if (flags & (MS_NOATIME | MS_RELATIME | MS_STRICTATIME)).count_ones() > 1 {
        return Err(EINVAL);
    }
    if flags & MS_REMOUNT != 0 {
        if flags & (MS_MOVE | MS_PROPAGATION | MS_REC) != 0 {
            return Err(EINVAL);
        }
        if flags & MS_BIND != 0 {
            if flags & !(MS_REMOUNT | MS_BIND | MOUNT_ATTR_FLAGS) != 0 {
                return Err(EINVAL);
            }
            return Ok(MountOp::BindRemount {
                attrs: flags & MOUNT_ATTR_FLAGS,
            });
        }
        if flags & !(MS_REMOUNT | MOUNT_ATTR_FLAGS) != 0 {
            return Err(EINVAL);
        }
        return Ok(MountOp::Remount {
            attrs: flags & MOUNT_ATTR_FLAGS,
        });
    }
    if flags & MS_BIND != 0 {
        if flags & !(MS_BIND | MS_REC) != 0 {
            return Err(EINVAL);
        }
        return Ok(MountOp::Bind {
            recursive: flags & MS_REC != 0,
        });
    }
    if flags & MS_PROPAGATION != 0 {
        if (flags & MS_PROPAGATION).count_ones() != 1 || flags & !(MS_PROPAGATION | MS_REC) != 0 {
            return Err(EINVAL);
        }
        return Ok(MountOp::Propagation {
            flag: flags & MS_PROPAGATION,
            recursive: flags & MS_REC != 0,
        });
    }
    if flags & MS_MOVE != 0 {
        if flags != MS_MOVE {
            return Err(EINVAL);
        }
        return Ok(MountOp::Move);
    }
    if flags & !MOUNT_ATTR_FLAGS != 0 {
        return Err(EINVAL);
    }
    Ok(MountOp::New {
        attrs: flags & MOUNT_ATTR_FLAGS,
    })
}

// No shared peer groups exist in this namespace. Attachments are keyed
// by the parent mount, so a peer seeing the same inode never inherits them.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Propagation {
    Private,
}

pub(super) struct Instance {
    propagation: Propagation,
    pub(super) id: u32,
    fs_root: u32,
    bind: bool,
    pub(super) file_names: Option<(super::OpenName, super::OpenName)>,
    pub(super) root: u32,
    pub(super) covered: super::PathRef,
    flags: usize,
}

impl Instance {
    // Zero is never a mount ID. No dentry covers this instance yet.
    pub(super) fn detached(&self) -> bool {
        self.covered.mount == 0
    }

    pub(super) fn covers(&self, path: super::PathRef, parent: u32, name: &[u8]) -> bool {
        !self.detached()
            && self.covered == path
            && self.file_names.as_ref().is_none_or(|(_, entry)| {
                entry.parent == parent && &entry.name[..entry.len as usize] == name
            })
    }
}

const TMPFS_MOUNTS: usize = 8;

pub(super) struct Tmpfs {
    pub(super) root: u32,
    pub(super) covered: u32,
    pub(super) read_only: bool,
    source: Option<Vec<u8>>,
    mode: u16,
    uid: u32,
    gid: u32,
    size_kib: Option<usize>,
}

pub(super) fn parse_tmpfs_size(value: &str) -> Result<Option<usize>> {
    let bytes = value.as_bytes();
    if bytes.is_empty() {
        return Err(EINVAL);
    }
    let (digits, shift) = match bytes[bytes.len() - 1] {
        b'k' | b'K' => (&value[..value.len() - 1], 10u32),
        b'm' | b'M' => (&value[..value.len() - 1], 20u32),
        b'g' | b'G' => (&value[..value.len() - 1], 30u32),
        _ => (value, 0u32),
    };
    let count = digits.parse::<usize>().map_err(|_| EINVAL)?;
    if count == 0 {
        return Ok(None);
    }
    let bytes = count.checked_mul(1usize << shift).ok_or(EINVAL)?;
    Ok(Some(bytes.div_ceil(super::ram::BLOCK)))
}

struct MountView<'a> {
    root: u32,
    kind: &'static [u8],
    source: &'a [u8],
    read_only: bool,
    tmpfs: Option<&'a Tmpfs>,
    overlay: Option<&'a overlay::OverlayMountSummary>,
}

impl FileState {
    pub(super) fn instance_at_root(&self, path: super::PathRef) -> Option<&Instance> {
        self.instances
            .iter()
            .find(|m| m.id == path.mount && m.root == path.inode)
    }

    pub(super) fn mount_flags(&self, id: u32) -> usize {
        if id == 1
            && let Some(root) = self.instances.first()
            && root.id == 1
        {
            return root.flags;
        }
        self.instances
            .iter()
            .find(|m| m.id == id)
            .map_or(0, |m| m.flags)
    }

    pub(super) fn check_mount_write(&self, id: u32) -> Result<()> {
        if self.mount_flags(id) & MS_RDONLY != 0 {
            Err(EROFS)
        } else {
            Ok(())
        }
    }

    fn bind_remount(&mut self, path: super::PathRef, attrs: usize) -> Result<usize> {
        let instance = self.instance_at_root(path).ok_or(EINVAL)?;
        if !instance.bind {
            return Err(EINVAL);
        }
        self.validate_mount_flags(instance, attrs)?;
        self.instances
            .iter_mut()
            .find(|m| m.id == path.mount)
            .ok_or(EINVAL)?
            .flags = attrs;
        Ok(0)
    }

    fn validate_mount_flags(&self, instance: &Instance, flags: usize) -> Result<()> {
        if (instance.flags ^ flags) & MS_RDONLY == 0 {
            return Ok(());
        }
        if flags & MS_RDONLY == 0 {
            if instance.fs_root == ext4::ROOT && instance.root < FIRST_INODE
                || fat::contains(instance.root) && !self.mount.borrow().writable()
                || ext2::contains(instance.root) && !self.ext2_mount.borrow().writable()
            {
                return Err(EROFS);
            }
            if overlay::contains(instance.root) {
                self.overlay_check_writable(instance.root)?;
            }
            self.check_tmpfs_writable(instance.root)?;
        } else if self.files.iter().flatten().any(|f| {
            f.mount == instance.id
                && f.flags & 3 != 0
                && f.device.is_none()
                && matches!(f.object, Object::Node(_))
        }) || self
            .mapping_refs
            .iter()
            .any(|r| r.path.mount == instance.id && r.writable)
        {
            return Err(EBUSY);
        }
        Ok(())
    }

    pub(super) fn nosymfollow(&self, id: u32) -> bool {
        self.instances
            .iter()
            .any(|m| m.id == id && m.flags & MS_NOSYMFOLLOW != 0)
    }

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
        } else if ext2::contains(inode) {
            ext2::ROOT
        } else if overlay::contains(inode) {
            self.overlay_filesystem_id(inode)
        } else if procfs::is_proc(inode) {
            procfs::ROOT
        } else if inode >= FIRST_INODE {
            self.ram.borrow().mount_root(inode)
        } else {
            0
        }
    }

    pub(super) fn stat_device(&self, inode: u32) -> super::blocks::DeviceNumber {
        use super::blocks::DeviceNumber;
        if overlay::contains(inode) {
            return DeviceNumber {
                major: 0,
                minor: self.overlay_stat_device(inode),
            };
        }
        if let Some(mount) = self.tmpfs_for(inode) {
            return DeviceNumber {
                major: 0,
                minor: mount.root - FIRST_INODE + 1,
            };
        }
        let dev = if fat::contains(inode) {
            self.blocks.mounted
        } else if ext2::contains(inode) {
            self.blocks.ext2_mounted
        } else if procfs::is_proc(inode)
            || inode == 0
            || ((super::fanotify::FIRST_INODE..super::runtime::FIRST_INODE).contains(&inode))
        {
            None
        } else {
            Some(self.blocks.root)
        };
        dev.and_then(|d| {
            if super::ramdisk::is_device(d) {
                super::ramdisk::device_number(d)
            } else if let Some(minor) = super::loopdev::loop_index(d) {
                Some(DeviceNumber {
                    major: 7,
                    minor: minor as u32,
                })
            } else {
                self.blocks.number(d)
            }
        })
        .unwrap_or(DeviceNumber { major: 0, minor: 0 })
    }

    pub(super) fn mount_id(&self, inode: u32) -> u32 {
        match self.filesystem_id(inode) {
            0 => 1,
            procfs::ROOT => 2,
            root => self
                .instances
                .iter()
                .find(|m| !m.bind && m.root == root)
                .map_or(0, |m| m.id),
        }
    }

    fn resolve_block_mount_device<R: ReadAt>(
        &self,
        fs: &mut Ext4<'_, R>,
        source: &str,
    ) -> Result<u32> {
        let node = self
            .resolve(fs, self.paths[self.fs_index].cwd, source, true)
            .map_err(|e| if e == super::ENOENT { ENODEV } else { e })?;
        if node.mode & 0o170000 != 0o060000 {
            return Err(-15); // ENOTBLK
        }
        let num = node.device().ok_or(ENODEV)?;
        let device = self
            .blocks
            .find(num)
            .or_else(|| super::loopdev::find_block(num))
            .or_else(|| super::ramdisk::find_block(num))
            .ok_or(ENODEV)?;
        if self.blocks.overlaps_mount(device) {
            return Err(EBUSY);
        }
        if super::loopdev::is_loop(device) {
            if !self.loops.is_bound(device) {
                return Err(EINVAL);
            }
        } else if !super::ramdisk::is_device(device) {
            let index = device - super::blocks::FIRST;
            if index < 5
                && (index == 0 || fs.other_partition(index as usize).map_err(errno)?.is_none())
            {
                return Err(EBUSY);
            }
        }
        Ok(device)
    }

    fn block_device_writable(&self, device: u32) -> bool {
        if super::loopdev::is_loop(device) {
            self.loops.writable(device)
        } else if super::ramdisk::is_device(device) {
            self.ramdisk.borrow().writable(device)
        } else {
            self.blocks.writable(device)
        }
    }

    fn has_open_block_writer(&self) -> bool {
        self.files.iter().flatten().any(|file| {
            file.flags & 3 != 0
                && file.device.is_some_and(|d| {
                    (self.blocks.path(d).is_some()
                        || super::loopdev::is_loop(d)
                        || super::ramdisk::is_device(d))
                        && self.blocks.overlaps_mount(d)
                })
        })
    }

    pub(super) fn attach_vfat_detached<R: ReadAt>(
        &mut self,
        fs: &mut Ext4<'_, R>,
        source: &str,
        ro: bool,
    ) -> Result<u32> {
        if self.instances.iter().any(|m| m.fs_root == fat::FIRST) || self.blocks.mounted.is_some() {
            return Err(EBUSY);
        }
        let device = self.resolve_block_mount_device(fs, source)?;
        let dev_writable = self.block_device_writable(device);
        let writable = !ro && dev_writable;
        self.blocks.mounted = Some(device);
        if self.has_open_block_writer() {
            self.blocks.mounted = None;
            return Err(EBUSY);
        }
        let result = (|| {
            let mut disk = self.fat_media()?;
            let partition = ext4::Partition::whole(disk.size_bytes());
            self.mount
                .borrow_mut()
                .attach(0, partition, writable, &mut disk)
        })();
        if let Err(err) = result {
            self.blocks.mounted = None;
            return Err(err);
        }
        Ok(fat::FIRST)
    }

    pub(super) fn attach_ext2_detached<R: ReadAt>(
        &mut self,
        fs: &mut Ext4<'_, R>,
        source: &str,
        ro: bool,
        user_xattr: bool,
    ) -> Result<u32> {
        if self.instances.iter().any(|m| m.fs_root == ext2::ROOT)
            || self.blocks.ext2_mounted.is_some()
        {
            return Err(EBUSY);
        }
        let device = self.resolve_block_mount_device(fs, source)?;
        let dev_writable = self.block_device_writable(device);
        let writable = !ro && dev_writable;
        self.blocks.ext2_mounted = Some(device);
        if self.has_open_block_writer() {
            self.blocks.ext2_mounted = None;
            return Err(EBUSY);
        }
        let result = (|| {
            let mut disk = self.ext2_media()?;
            let partition = ext4::Partition::whole(disk.size_bytes());
            let mut mount = self.ext2_mount.borrow_mut();
            mount.open(partition, &mut disk, writable)?;
            mount.covered = 0;
            mount.set_user_xattr(user_xattr);
            Ok(())
        })();
        if let Err(err) = result {
            self.ext2_mount.get_mut().reset();
            self.blocks.ext2_mounted = None;
            return Err(err);
        }
        Ok(ext2::ROOT)
    }

    pub(super) fn reconfigure_mount_ro(&mut self, mount_id: u32, ro: bool) -> Result<()> {
        let Some(instance) = self.instances.iter_mut().find(|m| m.id == mount_id) else {
            return Ok(());
        };
        if ro {
            instance.flags |= MS_RDONLY;
        } else {
            instance.flags &= !MS_RDONLY;
        }
        Ok(())
    }

    fn attach_tmpfs<U: User>(
        &mut self,
        covered: u32,
        flags: usize,
        options: &str,
        mut source: Option<Vec<u8>>,
    ) -> Result<usize> {
        let mut params = super::fs_context::TmpfsOptions::default();
        for option in options.split(',').filter(|option| !option.is_empty()) {
            let (key, value) = option.split_once('=').ok_or(EINVAL)?;
            params.set(key, value)?;
        }
        self.create_tmpfs::<U>(covered, flags & MS_RDONLY != 0, params, &mut source)?;
        Ok(0)
    }

    pub(super) fn create_tmpfs<U: User>(
        &mut self,
        covered: u32,
        read_only: bool,
        params: super::fs_context::TmpfsOptions,
        source: &mut Option<Vec<u8>>,
    ) -> Result<u32> {
        if self.tmpfs.len() == TMPFS_MOUNTS {
            return Err(-28);
        }
        self.tmpfs.try_reserve(1).map_err(|_| super::ENOMEM)?;
        let super::fs_context::TmpfsOptions {
            mode,
            uid,
            gid,
            max_blocks,
        } = params;
        let now = U::realtime();
        let mut ram = self.ram.borrow_mut();
        let root = ram.add_mount(mode, now)?;
        if let Err(error) = ram.chown(root, uid, gid, now).and_then(|()| {
            if let Some(limit) = max_blocks {
                ram.set_mount_limit(root, limit)
            } else {
                Ok(())
            }
        }) {
            ram.remove_mount(root);
            return Err(error);
        }
        self.tmpfs.push(Tmpfs {
            root,
            covered,
            read_only,
            source: source.take(),
            mode,
            uid,
            gid,
            size_kib: max_blocks.map(|blocks| blocks * (super::ram::BLOCK / 1024)),
        });
        Ok(root)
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
        if fat::contains(mount.covered) || ext2::contains(mount.covered) {
            self.mounted_parent(fs, mount.covered)
        } else {
            Ok(self.lookup_underlying(fs, mount.covered, b"..")?.inode)
        }
    }

    fn mount_point<R: ReadAt>(
        &self,
        fs: &mut Ext4<'_, R>,
        path: &str,
    ) -> Result<(super::Located, super::OpenName)> {
        let mut name = super::OpenName::EMPTY;
        let node = self.resolve_entry(
            fs,
            self.paths[self.fs_index].cwd,
            path,
            true,
            super::ResolveOptions::NONE,
            None,
            None,
            Some(&mut name),
        )?;
        Ok((node, name))
    }

    #[inline(never)]
    fn bind_mount<U: User, R: ReadAt>(
        &mut self,
        fs: &mut Ext4<'_, R>,
        source: usize,
        target: usize,
        path: &mut [u8; MAX_PATH],
    ) -> Result<usize> {
        let (src, src_name) = self.mount_point(fs, U::path(source, path)?)?;
        let (dst, dst_name) = self.mount_point(fs, U::path(target, path)?)?;
        if src.is_directory() != dst.is_directory() {
            return Err(ENOTDIR);
        }
        if procfs::is_proc(src.inode)
            || procfs::is_proc(dst.inode)
            || dst.inode == ext4::ROOT
            || (!src.is_directory() && (!src.is_file() || !dst.is_file()))
        {
            return Err(EINVAL);
        }
        if self
            .instances
            .iter()
            .any(|m| m.id == dst.mount && m.detached())
        {
            return Err(EINVAL);
        }
        if self.instance_at_root(dst.path()).is_some() && src.path() != dst.path() {
            return Err(EBUSY);
        }
        if src.is_directory()
            && src.path() != dst.path()
            && self.dir_is_same_or_ancestor(fs, src.inode, dst.inode)
        {
            return Err(EINVAL);
        }
        let instance = self.clone_instance(src, src_name, dst.path(), dst_name)?;
        self.instances.try_reserve(1).map_err(|_| super::ENOMEM)?;
        self.next_mount_id = instance.id.checked_add(1).ok_or(-28isize)?;
        self.instances.push(instance);
        Ok(0)
    }

    fn clone_instance(
        &self,
        src: super::Located,
        mut src_name: super::OpenName,
        covered: super::PathRef,
        dst_name: super::OpenName,
    ) -> Result<Instance> {
        let original = self.instances.iter().find(|m| m.id == src.mount);
        let flags = original.map_or(
            if src.inode < FIRST_INODE {
                MS_RDONLY
            } else {
                0
            },
            |m| m.flags,
        );
        let file_names = if src.is_file() {
            if let Some((name, _)) = original.and_then(|m| m.file_names) {
                src_name = name;
            }
            if src_name.len == 0 || (covered.mount != 0 && dst_name.len == 0) {
                return Err(super::ENAMETOOLONG);
            }
            Some((src_name, dst_name))
        } else {
            None
        };
        let fs_root = match self.filesystem_id(src.inode) {
            0 => ext4::ROOT,
            root => root,
        };
        Ok(Instance {
            propagation: Propagation::Private,
            id: self.next_mount_id,
            fs_root,
            bind: true,
            file_names,
            root: src.inode,
            covered,
            flags,
        })
    }

    fn in_subtree(&self, mut id: u32, ancestor: u32) -> bool {
        while id != ancestor {
            if id == 2 {
                id = 1;
                continue;
            }
            let Some(m) = self.instances.iter().find(|m| m.id == id) else {
                return false;
            };
            id = m.covered.mount;
        }
        true
    }

    #[inline(never)]
    fn move_mount<U: User, R: ReadAt>(
        &mut self,
        fs: &mut Ext4<'_, R>,
        source: usize,
        target: usize,
        path: &mut [u8; MAX_PATH],
    ) -> Result<usize> {
        let (src, _) = self.mount_point(fs, U::path(source, path)?)?;
        let (dst, name) = self.mount_point(fs, U::path(target, path)?)?;
        self.relocate(fs, src, dst, name)
    }

    fn relocate<R: ReadAt>(
        &mut self,
        fs: &mut Ext4<'_, R>,
        src: super::Located,
        dst: super::Located,
        name: super::OpenName,
    ) -> Result<usize> {
        let current = self.instance_at_root(src.path()).ok_or(EINVAL)?;
        if dst.links == 0 {
            return Err(super::ENOENT);
        }
        // No namespace for a new attachment below a detached tree.
        if self
            .instances
            .iter()
            .any(|m| m.id == dst.mount && m.detached())
            || self
                .instances
                .iter()
                .any(|m| m.covers(dst.path(), name.parent, &name.name[..name.len as usize]))
        {
            return Err(EBUSY);
        }
        if current.propagation != Propagation::Private || self.in_subtree(dst.mount, src.mount) {
            return Err(EINVAL);
        }
        if src.is_directory() != dst.is_directory() {
            return Err(ENOTDIR);
        }
        if self.instance_at_root(dst.path()).is_some()
            || dst.inode == ext4::ROOT
            || procfs::is_proc(dst.inode)
            || dst.inode == rtc::DEV
        {
            return Err(EBUSY);
        }
        if !dst.is_directory() && (!dst.is_file() || name.len == 0) {
            return Err(EINVAL);
        }
        if current.bind
            && src.is_directory()
            && self.dir_is_same_or_ancestor(fs, src.inode, dst.inode)
        {
            return Err(EINVAL);
        }
        // All fallible checks precede the update. Child attachments, open
        // descriptions and cwd refer to the unchanged instance ID.
        if !current.bind {
            if src.inode == fat::FIRST {
                self.mount.get_mut().covered = dst.inode;
            } else if src.inode == ext2::ROOT {
                self.ext2_mount.get_mut().covered = dst.inode;
            } else if overlay::contains(src.inode) {
                self.overlay
                    .get_mut()
                    .mounts
                    .iter_mut()
                    .find(|m| m.root == src.inode)
                    .ok_or(EINVAL)?
                    .covered = dst.inode;
            } else {
                self.tmpfs
                    .iter_mut()
                    .find(|m| m.root == src.inode)
                    .ok_or(EINVAL)?
                    .covered = dst.inode;
            }
        }
        let moved = self
            .instances
            .iter_mut()
            .find(|m| m.id == src.mount)
            .unwrap();
        moved.covered = dst.path();
        if let Some((_, dst_name)) = &mut moved.file_names {
            *dst_name = name;
        }
        Ok(0)
    }

    fn set_private(&mut self, path: super::PathRef, recursive: bool) -> Result<usize> {
        if path != super::ROOT_PATH
            && path.inode != procfs::ROOT
            && self.instance_at_root(path).is_none()
        {
            return Err(EINVAL);
        }
        for index in 0..self.instances.len() {
            let id = self.instances[index].id;
            if id == path.mount || recursive && self.in_subtree(id, path.mount) {
                self.instances[index].propagation = Propagation::Private;
            }
        }
        Ok(0)
    }

    fn instance_busy(&self, id: u32) -> bool {
        self.files.iter().flatten().any(|open| open.mount == id)
            || self
                .paths
                .iter()
                .any(|p| p.users != 0 && (p.cwd.mount == id || p.root.mount == id))
            || self.mapping_refs.iter().any(|r| r.path.mount == id)
            || self.proc.keeps_mount(id)
            || self
                .overlay
                .borrow()
                .mounts
                .iter()
                .any(|m| m.backing_mounts.contains(&id))
            || self.fifo_opens.iter().any(|pending| pending.mount == id)
            || self.instances.iter().any(|m| m.covered.mount == id)
    }

    // Keep the mount pathname buffer off the general syscall dispatch frame.
    #[inline(never)]
    pub(super) fn mount<U: User, R: ReadAt>(
        &mut self,
        fs: &mut Ext4<'_, R>,
        source: usize,
        target: usize,
        kind: usize,
        raw_flags: usize,
        options: usize,
    ) -> Result<usize> {
        let op = parse_mount_op(raw_flags)?;
        let mut path = [0; MAX_PATH];
        let attrs = match op {
            MountOp::Move => return self.move_mount::<U, R>(fs, source, target, &mut path),
            MountOp::Propagation { flag, recursive } => {
                if flag != MS_PRIVATE {
                    return Err(EINVAL);
                }
                let node = self.resolve(
                    fs,
                    self.paths[self.fs_index].cwd,
                    U::path(target, &mut path)?,
                    true,
                )?;
                return self.set_private(node.path(), recursive);
            }
            MountOp::BindRemount { attrs } => {
                let target = self.resolve(
                    fs,
                    self.paths[self.fs_index].cwd,
                    U::path(target, &mut path)?,
                    true,
                )?;
                return self.bind_remount(target.path(), attrs);
            }
            MountOp::Bind { recursive } => {
                if recursive {
                    return Err(EINVAL);
                }
                return self.bind_mount::<U, R>(fs, source, target, &mut path);
            }
            MountOp::Remount { attrs } => {
                let cwd = self.paths[self.fs_index].cwd;
                let target = self.resolve(fs, cwd, U::path(target, &mut path)?, true)?;
                if self.instance_at_root(target.path()).is_none_or(|m| m.bind) {
                    return Err(EINVAL);
                }
                if options != 0 && !U::path(options, &mut path)?.is_empty() {
                    return Err(EINVAL);
                }
                if self.overlay_is_mount_root(target.inode) {
                    self.remount_overlay(target.inode, attrs & MS_RDONLY != 0)?;
                } else if target.inode == fat::FIRST {
                    if self.mount.borrow().writable() == (attrs & MS_RDONLY != 0) {
                        return Err(EROFS);
                    }
                } else if target.inode == ext2::ROOT {
                    let ro = attrs & MS_RDONLY != 0;
                    let was_writable = self.ext2_mount.borrow().writable();
                    if ro && was_writable {
                        if self.files.iter().flatten().any(|f| {
                            f.mount == target.mount
                                && f.flags & 3 != 0
                                && f.device.is_none()
                                && matches!(f.object, Object::Node(_))
                        }) || self
                            .mapping_refs
                            .iter()
                            .any(|r| r.path.mount == target.mount && r.writable)
                        {
                            return Err(EBUSY);
                        }
                        self.ext2_mount
                            .borrow()
                            .sync(&mut self.ext2_media()?, U::realtime().map(|t| t.0))?;
                        self.ext2_mount.borrow_mut().set_writable(false)?;
                    } else if !ro && !was_writable {
                        let dev = self.blocks.ext2_mounted.ok_or(EINVAL)?;
                        if !self.block_device_writable(dev) {
                            return Err(EROFS);
                        }
                        self.ext2_mount.borrow_mut().set_writable(true)?;
                    }
                } else {
                    self.remount_tmpfs(target.inode, attrs & MS_RDONLY != 0)?;
                }
                self.instances
                    .iter_mut()
                    .find(|m| m.id == target.mount)
                    .ok_or(EINVAL)?
                    .flags = attrs;
                return Ok(0);
            }
            MountOp::New { attrs } => attrs,
        };
        let flags = attrs;
        enum MountKind {
            Tmpfs,
            Vfat,
            Ext2,
            Overlay,
        }
        let mount_kind = match U::path(kind, &mut path)? {
            "tmpfs" => MountKind::Tmpfs,
            "vfat" => MountKind::Vfat,
            "ext2" => MountKind::Ext2,
            "overlay" => MountKind::Overlay,
            _ => return Err(ENODEV),
        };
        let mut block_device = None;
        let mut saved_source = None;
        match mount_kind {
            MountKind::Tmpfs | MountKind::Overlay => {
                if source != 0 {
                    let name = U::path(source, &mut path)?.as_bytes();
                    let mut saved = Vec::new();
                    saved.try_reserve_exact(name.len()).map_err(|_| -12isize)?;
                    saved.extend_from_slice(name);
                    saved_source = Some(saved);
                }
            }
            MountKind::Vfat => {
                if self.instances.iter().any(|m| m.fs_root == fat::FIRST)
                    || self.blocks.mounted.is_some()
                {
                    return Err(EBUSY);
                }
                let source = U::path(source, &mut path)?;
                block_device = Some(self.resolve_block_mount_device(fs, source)?);
            }
            MountKind::Ext2 => {
                if self.instances.iter().any(|m| m.fs_root == ext2::ROOT)
                    || self.blocks.ext2_mounted.is_some()
                {
                    return Err(EBUSY);
                }
                let source = U::path(source, &mut path)?;
                block_device = Some(self.resolve_block_mount_device(fs, source)?);
            }
        }
        let cwd = self.paths[self.fs_index].cwd;
        let target = self.resolve(fs, cwd, U::path(target, &mut path)?, true)?;
        if !target.is_directory() {
            return Err(ENOTDIR);
        }
        if self
            .instances
            .iter()
            .any(|m| m.id == target.mount && m.detached())
            || self.instance_at_root(target.path()).is_some()
            || matches!(
                target.inode,
                ext4::ROOT | rtc::DEV | fat::FIRST | ext2::ROOT
            )
            || procfs::is_proc(target.inode)
            || self.tmpfs_root(target.inode).is_some()
            || self.overlay_is_mount_root(target.inode)
            || self.overlay_root_for_covered(target.inode).is_some()
        {
            return Err(EBUSY);
        }
        let options = if options == 0 {
            ""
        } else {
            U::path(options, &mut path)?
        };
        let id = self.next_mount_id;
        let next = id.checked_add(1).ok_or(-28isize)?;
        self.instances.try_reserve(1).map_err(|_| -12isize)?;
        let root = match mount_kind {
            MountKind::Tmpfs => {
                self.attach_tmpfs::<U>(target.inode, flags, options, saved_source)?;
                self.tmpfs.last().unwrap().root
            }
            MountKind::Overlay => {
                self.attach_overlay::<U, R>(
                    fs,
                    target.inode,
                    flags & MS_RDONLY != 0,
                    options,
                    saved_source.as_deref().unwrap_or(b"overlay"),
                )?;
                self.overlay_root_for_covered(target.inode).unwrap()
            }
            MountKind::Vfat => {
                let device = block_device.expect("vfat partition");
                let dev_writable = self.block_device_writable(device);
                let writable = match options {
                    "ro" => false,
                    "" => flags & MS_RDONLY == 0 && dev_writable,
                    "rw" if flags & MS_RDONLY == 0 => true,
                    _ => return Err(EINVAL),
                };
                if writable && !dev_writable {
                    return Err(EROFS);
                }
                self.blocks.mounted = Some(device);
                if self.has_open_block_writer() {
                    self.blocks.mounted = None;
                    return Err(EBUSY);
                }
                let result = (|| {
                    let mut disk = self.fat_media()?;
                    let partition = ext4::Partition::whole(disk.size_bytes());
                    self.mount
                        .borrow_mut()
                        .attach(target.inode, partition, writable, &mut disk)
                })();
                if let Err(err) = result {
                    self.blocks.mounted = None;
                    return Err(err);
                }
                fat::FIRST
            }
            MountKind::Ext2 => {
                let device = block_device.expect("ext2 block device");
                let dev_writable = self.block_device_writable(device);
                let (writable, user_xattr) = parse_ext2_options(options, flags, dev_writable)?;
                self.blocks.ext2_mounted = Some(device);
                if self.has_open_block_writer() {
                    self.blocks.ext2_mounted = None;
                    return Err(EBUSY);
                }
                let result = (|| {
                    let mut disk = self.ext2_media()?;
                    let partition = ext4::Partition::whole(disk.size_bytes());
                    let mut mount = self.ext2_mount.borrow_mut();
                    mount.open(partition, &mut disk, writable)?;
                    mount.covered = target.inode;
                    mount.set_user_xattr(user_xattr);
                    Ok(())
                })();
                if let Err(err) = result {
                    self.ext2_mount.get_mut().reset();
                    self.blocks.ext2_mounted = None;
                    return Err(err);
                }
                ext2::ROOT
            }
        };
        self.next_mount_id = next;
        self.instances.push(Instance {
            propagation: Propagation::Private,
            id,
            root,
            fs_root: root,
            bind: false,
            file_names: None,
            covered: target.path(),
            flags,
        });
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
        let cwd = self.paths[self.fs_index].cwd;
        let target = self.resolve(fs, cwd, U::path(target, &mut path)?, true)?;
        self.release_instance(target.path())
    }

    pub(super) fn release_detached(&mut self, id: u32) {
        if id <= super::fs_context::ANON_MOUNT {
            return;
        }
        if let Some(m) = self.instances.iter().find(|m| m.id == id && m.detached()) {
            let _ = self.release_instance(super::PathRef {
                inode: m.root,
                mount: id,
            });
        }
    }

    fn release_instance(&mut self, target: super::PathRef) -> Result<usize> {
        let instance = self.instance_at_root(target).ok_or(EINVAL)?;
        if self.instance_busy(instance.id) {
            return Err(EBUSY);
        }
        let root = instance.fs_root;
        // The backend outlives its original attachment if aliases remain.
        // No filesystem-wide watch or page is released on an intermediate detach.
        if root == ext4::ROOT
            || self
                .instances
                .iter()
                .any(|m| m.id != target.mount && m.fs_root == root)
        {
            if !instance.bind {
                if root == fat::FIRST {
                    self.mount.get_mut().covered = 0;
                } else if root == ext2::ROOT {
                    self.ext2_mount.get_mut().covered = 0;
                } else if overlay::contains(root) {
                    self.overlay
                        .get_mut()
                        .mounts
                        .iter_mut()
                        .find(|m| m.root == root)
                        .ok_or(EINVAL)?
                        .covered = 0;
                } else {
                    self.tmpfs
                        .iter_mut()
                        .find(|m| m.root == root)
                        .ok_or(EINVAL)?
                        .covered = 0;
                }
            }
            self.instances.retain(|m| m.id != target.mount);
            return Ok(0);
        }
        if self.overlay_is_mount_root(root) {
            self.unmount_overlay(root)?;
            self.instances.retain(|m| m.id != target.mount);
            return Ok(0);
        }
        if let Some(slot) = self.tmpfs.iter().position(|mount| mount.root == root) {
            let inside = |inode| self.ram.borrow().mount_root(inode) == root;
            if self.mount_busy(inside)
                || self.ram.borrow().mount_has_mappings(root, false)
                || self.tmpfs.iter().any(|mount| inside(mount.covered))
                || inside(self.mount.borrow().covered)
                || inside(self.ext2_mount.borrow().covered)
                || self.overlay_uses_ram_mount(root)
                || self
                    .overlay
                    .borrow()
                    .mounts
                    .iter()
                    .any(|mount| inside(mount.covered))
            {
                return Err(EBUSY);
            }
            self.notify_unmount_fs(root);
            self.ram.borrow_mut().remove_mount(root);
            self.tmpfs.remove(slot);
            self.instances.retain(|m| m.id != target.mount);
            return Ok(0);
        }
        if root == ext2::ROOT {
            if self.mount_busy(ext2::contains)
                || self.tmpfs.iter().any(|mount| ext2::contains(mount.covered))
                || ext2::contains(self.mount.borrow().covered)
                || self.overlay.borrow().mounts.iter().any(|mount| {
                    ext2::contains(mount.covered)
                        || ext2::contains(mount.lower_root)
                        || ext2::contains(mount.upper_root)
                        || ext2::contains(mount.work_root)
                })
            {
                return Err(EBUSY);
            }
            let mounted_dev = self.blocks.ext2_mounted;
            self.ext2_mount
                .borrow()
                .sync(&mut self.ext2_media()?, None)?;
            self.notify_unmount_fs(ext2::ROOT);
            self.ext2_mount.get_mut().reset();
            self.blocks.ext2_mounted = None;
            if let Some(dev) = mounted_dev {
                self.maybe_autoclear_loop(dev);
            }
            self.instances.retain(|m| m.id != target.mount);
            return Ok(0);
        }
        if root != fat::FIRST {
            return Err(EINVAL);
        }
        if self.mount_busy(fat::contains)
            || self.tmpfs.iter().any(|mount| fat::contains(mount.covered))
            || fat::contains(self.ext2_mount.borrow().covered)
            || self
                .overlay
                .borrow()
                .mounts
                .iter()
                .any(|mount| fat::contains(mount.covered) || fat::contains(mount.lower_root))
        {
            return Err(EBUSY);
        }
        let mounted_dev = self.blocks.mounted;
        self.mount.borrow_mut().flush(&mut self.fat_media()?)?;
        self.notify_unmount_fs(fat::FIRST);
        self.mount.get_mut().clear();
        self.blocks.mounted = None;
        if let Some(dev) = mounted_dev {
            self.maybe_autoclear_loop(dev);
        }
        self.instances.retain(|m| m.id != target.mount);
        Ok(0)
    }

    pub(super) fn mount_busy(&self, inside: impl Fn(u32) -> bool) -> bool {
        let process_inside = self
            .paths
            .iter()
            .any(|table| table.users != 0 && (inside(table.cwd.inode) || inside(table.root.inode)));
        let open_inside = self
            .files
            .iter()
            .flatten()
            .any(|file| file.object.inode().is_some_and(&inside));
        process_inside
            || open_inside
            || self.mapping_refs.iter().any(|r| inside(r.path.inode))
            || self.loops.uses_any(&inside)
            || self.pipes.has_fifo(&inside)
            || self.proc.keeps_image(inside)
    }

    #[inline(never)]
    pub(super) fn read_mounts<R: ReadAt>(
        &self,
        fs: &mut Ext4<'_, R>,
        root: super::PathRef,
        mountinfo: bool,
        offset: u64,
        output: &mut [u8],
    ) -> Result<usize> {
        let ext4_source: &[u8] = if fs.is_partitioned() {
            b"/dev/vda1"
        } else {
            b"/dev/vda"
        };
        let fixed = [
            MountView {
                root: ext4::ROOT,
                kind: b"ext4",
                source: ext4_source,
                read_only: true,
                tmpfs: None,
                overlay: None,
            },
            MountView {
                root: procfs::ROOT,
                kind: b"proc",
                source: b"proc",
                read_only: true,
                tmpfs: None,
                overlay: None,
            },
        ];
        let fat = self.mount.borrow();
        let vfat = self
            .blocks
            .mounted
            .and_then(|d| {
                self.blocks
                    .path(d)
                    .or_else(|| super::loopdev::path(d))
                    .or_else(|| super::ramdisk::path(d))
            })
            .map(|source| MountView {
                root: fat::FIRST,
                kind: b"vfat",
                source,
                read_only: !fat.writable(),
                tmpfs: None,
                overlay: None,
            });
        let ext2_ro = !self.ext2_mount.borrow().writable();
        let ext2_view = self
            .blocks
            .ext2_mounted
            .and_then(|d| {
                self.blocks
                    .path(d)
                    .or_else(|| super::loopdev::path(d))
                    .or_else(|| super::ramdisk::path(d))
            })
            .map(|source| MountView {
                root: ext2::ROOT,
                kind: b"ext2",
                source,
                read_only: ext2_ro,
                tmpfs: None,
                overlay: None,
            });
        let tmpfs = self.tmpfs.iter().map(|mount| MountView {
            root: mount.root,
            kind: b"tmpfs",
            source: mount.source.as_deref().unwrap_or(b"none"),
            read_only: mount.read_only,
            tmpfs: Some(mount),
            overlay: None,
        });
        let overlay_summaries = self.overlay_mount_views();
        let overlays = overlay_summaries.iter().map(|mount| MountView {
            root: mount.root,
            kind: b"overlay",
            source: &mount.source,
            read_only: mount.read_only,
            tmpfs: None,
            overlay: Some(mount),
        });
        let mut out = ProcOutput {
            offset,
            output,
            len: 0,
        };
        let mut path = [0; MAX_PATH];
        for mount in fixed
            .into_iter()
            .chain(vfat)
            .chain(ext2_view)
            .chain(tmpfs)
            .chain(overlays)
        {
            let fixed_id = match mount.root {
                ext4::ROOT => Some(1),
                procfs::ROOT => Some(2),
                _ => None,
            };
            let views = fixed_id.map(|id| (id, 1, mount.root)).into_iter().chain(
                self.instances
                    .iter()
                    .filter(|m| !m.detached() && m.fs_root == mount.root)
                    .map(|m| (m.id, m.covered.mount, m.root)),
            );
            for (id, parent, inode) in views {
                if out.len == out.output.len() {
                    return Ok(out.len);
                }
                let at = super::PathRef { inode, mount: id };
                let (start, visible) = self.directory_path_from(fs, at, root, &mut path, false)?;
                if !visible {
                    continue;
                }
                let path = &path[start..MAX_PATH - 1];
                let super_ro =
                    mount.read_only && !(inode >= FIRST_INODE && mount.root == ext4::ROOT);
                let access = if super_ro || self.check_mount_write(id).is_err() {
                    b"ro"
                } else {
                    b"rw"
                };
                if mountinfo {
                    let super::blocks::DeviceNumber { major, minor } = self.stat_device(inode);
                    write!(out, "{id} {parent} {major}:{minor} ").unwrap();
                    let primary = self.mount_id(mount.root);
                    let source_name = self
                        .instances
                        .iter()
                        .find(|m| m.id == id)
                        .and_then(|m| m.file_names.as_ref().map(|(src, _)| src));
                    let mut source_path = [0; MAX_PATH];
                    let (start, _) = self.directory_path_from(
                        fs,
                        super::PathRef {
                            inode: source_name.map_or(inode, |src| src.parent),
                            mount: primary,
                        },
                        super::PathRef {
                            inode: mount.root,
                            mount: primary,
                        },
                        &mut source_path,
                        false,
                    )?;
                    append_escaped(&mut out, &source_path[start..MAX_PATH - 1]);
                    if let Some(src) = source_name {
                        if start != MAX_PATH - 2 {
                            out.append(b"/");
                        }
                        append_escaped(&mut out, &src.name[..src.len as usize]);
                    }
                    out.append(b" ");
                    append_escaped(&mut out, path);
                    out.append(b" ");
                    out.append(access);
                    append_flags(&mut out, self.mount_flags(id));
                    out.append(b" - ");
                    out.append(mount.kind);
                    out.append(b" ");
                    append_escaped(&mut out, mount.source);
                    out.append(b" ");
                    out.append(if super_ro { b"ro" } else { b"rw" });
                    if let Some(tmpfs) = mount.tmpfs {
                        if let Some(size_kib) = tmpfs.size_kib {
                            write!(out, ",size={size_kib}k").unwrap();
                        }
                        write!(
                            out,
                            ",mode={:o},uid={},gid={}",
                            tmpfs.mode, tmpfs.uid, tmpfs.gid
                        )
                        .unwrap();
                    }
                    if let Some(ovl) = mount.overlay {
                        out.append(b",lowerdir=");
                        append_escaped(&mut out, &ovl.lower_opt);
                        out.append(b",upperdir=");
                        append_escaped(&mut out, &ovl.upper_opt);
                        out.append(b",workdir=");
                        append_escaped(&mut out, &ovl.work_opt);
                    }
                    out.append(b"\n");
                } else {
                    append_escaped(&mut out, mount.source);
                    out.append(b" ");
                    append_escaped(&mut out, path);
                    out.append(b" ");
                    out.append(mount.kind);
                    out.append(b" ");
                    out.append(access);
                    append_flags(&mut out, self.mount_flags(id));
                    if let Some(ovl) = mount.overlay {
                        out.append(b",lowerdir=");
                        append_escaped(&mut out, &ovl.lower_opt);
                        out.append(b",upperdir=");
                        append_escaped(&mut out, &ovl.upper_opt);
                        out.append(b",workdir=");
                        append_escaped(&mut out, &ovl.work_opt);
                    }
                    out.append(b" 0 0\n");
                }
            }
        }
        Ok(out.len)
    }

    pub(super) fn mounted_parent<R: ReadAt>(
        &self,
        fs: &mut Ext4<'_, R>,
        inode: u32,
    ) -> Result<u32> {
        if ext2::contains(inode) {
            if inode == ext2::ROOT {
                let covered = self.ext2_mount.borrow().covered;
                return Ok(self.lookup_underlying(fs, covered, b"..")?.inode);
            }
            return self
                .ext2_mount
                .borrow()
                .parent(&mut self.ext2_media()?, inode);
        }
        let mount = self.mount.borrow();
        if inode == fat::FIRST {
            Ok(self.lookup_underlying(fs, mount.covered, b"..")?.inode)
        } else {
            mount.parent(inode)
        }
    }
}

fn parse_ext2_options(options: &str, flags: usize, dev_writable: bool) -> Result<(bool, bool)> {
    let mut writable = flags & MS_RDONLY == 0 && dev_writable;
    let mut explicit_rw = false;
    let mut user_xattr = true;
    for token in options.split(',').filter(|s| !s.is_empty()) {
        match token {
            "ro" => {
                writable = false;
                explicit_rw = false;
            }
            "rw" => {
                if flags & MS_RDONLY != 0 {
                    return Err(EINVAL);
                }
                writable = true;
                explicit_rw = true;
            }
            "user_xattr" => user_xattr = true,
            "nouser_xattr" => user_xattr = false,
            "noacl" | "acl" | "errors=continue" | "errors=remount-ro" | "errors=panic"
            | "bsddf" | "minixdf" | "grpid" | "nogrpid" | "bsdgroups" | "sysvgroups" | "sync"
            | "async" | "dirsync" | "noatime" | "nodiratime" | "relatime" | "strictatime"
            | "oldalloc" | "orlov" | "nocheck" | "nobh" | "bh" => {}
            _ => return Err(EINVAL),
        }
    }
    if writable && !dev_writable {
        if explicit_rw {
            return Err(EROFS);
        }
        return Err(EROFS);
    }
    Ok((writable, user_xattr))
}

fn append_escaped(out: &mut ProcOutput<'_>, field: &[u8]) {
    for byte in field {
        out.append(match byte {
            b' ' => b"\\040",
            b'\t' => b"\\011",
            b'\n' => b"\\012",
            b'\\' => b"\\134",
            other => core::slice::from_ref(other),
        });
    }
}

fn append_flags(out: &mut ProcOutput<'_>, flags: usize) {
    for (bit, option) in [
        (2, b",nosuid".as_slice()),
        (4, b",nodev"),
        (8, b",noexec"),
        (MS_NOATIME, b",noatime"),
        (MS_NODIRATIME, b",nodiratime"),
        (MS_RELATIME, b",relatime"),
        (MS_STRICTATIME, b",strictatime"),
        (MS_NOSYMFOLLOW, b",nosymfollow"),
    ] {
        if flags & bit != 0 {
            out.append(option);
        }
    }
}
