// SPDX-License-Identifier: GPL-3.0-only
//! Mounts of RAM-backed tmpfs and VFAT on registered VirtIO volumes.
//!
//! 同一后端可以出现在多个挂载位置。查找路径时使用实例编号，复制命名空间时
//! 重写实例之间的关系，卸载时先判断路径是否仍可达，最后再判断后端能否释放。
//! `detach_mount` 与 `reap_detached` 分开，使仍持有文件的进程能完成后续操作。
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
const MNT_FORCE: usize = 1;
const MNT_DETACH: usize = 2;
const MNT_EXPIRE: usize = 4;
const UMOUNT_NOFOLLOW: usize = 8;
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

#[derive(Clone, Copy)]
pub(super) struct Instance {
    pub(super) id: u32,
    pub(super) ns: u32,
    pub(super) peer_group: u32,
    pub(super) master_group: u32,
    pub(super) unbindable: bool,
    pub(super) fs_root: u32,
    pub(super) bind: bool,
    pub(super) file_names: Option<(super::OpenName, super::OpenName)>,
    pub(super) root: u32,
    pub(super) covered: super::PathRef,
    pub(super) flags: usize,
}

impl Instance {
    // Zero is never a mount ID. No dentry covers this instance yet.
    pub(super) fn detached(&self) -> bool {
        self.covered.mount == 0
    }

    /// 命名空间根将覆盖关系指回自身，向上追溯时应在这里停止。
    /// 它与尚未接入目录树的挂载不同，后者使用保留编号零。
    pub(super) fn is_ns_root(&self) -> bool {
        self.covered.mount == self.id
    }

    pub(super) fn is_proc_base(&self) -> bool {
        !self.bind && self.root == procfs::ROOT
    }

    pub(super) fn is_shared(&self) -> bool {
        self.peer_group != 0
    }

    pub(super) fn covers(&self, path: super::PathRef, parent: u32, name: &[u8]) -> bool {
        !self.detached()
            && !self.is_ns_root()
            && !self.is_proc_base()
            && self.covered == path
            && self.file_names.as_ref().is_none_or(|(_, entry)| {
                entry.parent == parent && &entry.name[..entry.len as usize] == name
            })
    }
}

#[derive(Clone, Copy)]
struct PropReceiver {
    target_id: u32,
    target_ns: u32,
    peer_group: u32,
    master_group: u32,
    is_slave_copy: bool,
    receiver_peer_group: u32,
}

pub(super) const TMPFS_MOUNTS: usize = 8;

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
    pub(super) fn init_mount_table(&mut self) {
        self.instances.clear();
        self.next_mount_id = 1028;
        self.next_peer_group = 1;
        self.next_mnt_ns = 1;
        self.instances.push(Instance {
            id: 1,
            ns: 1,
            peer_group: 0,
            master_group: 0,
            unbindable: false,
            fs_root: ext4::ROOT,
            bind: false,
            file_names: None,
            root: ext4::ROOT,
            covered: super::PathRef {
                inode: ext4::ROOT,
                mount: 1,
            },
            flags: 0,
        });
        self.instances.push(Instance {
            id: 2,
            ns: 1,
            peer_group: 0,
            master_group: 0,
            unbindable: false,
            fs_root: procfs::ROOT,
            bind: false,
            file_names: None,
            root: procfs::ROOT,
            covered: super::PathRef {
                inode: procfs::ROOT,
                mount: 1,
            },
            flags: 0,
        });
        self.refresh_mount_index();
    }

    pub(super) fn refresh_mount_index(&mut self) {
        let mut bloom = 0u64;
        let mut extra = false;
        for m in &self.instances {
            if !m.detached() && !m.is_ns_root() && !m.is_proc_base() {
                extra = true;
                bloom |= 1u64 << (m.covered.inode & 63);
            }
        }
        self.covered_bloom = bloom;
        self.extra_mounts = extra;
    }

    pub(super) fn instance_by_id(&self, id: u32) -> Option<&Instance> {
        if id == 1
            && let Some(first) = self.instances.first()
            && first.id == 1
        {
            return Some(first);
        }
        self.instances
            .binary_search_by_key(&id, |m| m.id)
            .ok()
            .map(|idx| &self.instances[idx])
    }

    pub(super) fn ns_root_mount(&self, ns: u32) -> Option<u32> {
        self.instances
            .iter()
            .find(|m| m.ns == ns && m.is_ns_root())
            .map(|m| m.id)
    }

    // 复制的是挂载拓扑，底层节点仍可复用。返回旧编号与新编号的对应关系，
    // 让调用方同步更新根目录与工作目录，避免把新空间的路径解析回原挂载树。
    pub(super) fn clone_mount_ns(&mut self, old_ns: u32) -> Result<(u32, Vec<(u32, u32)>)> {
        let old_root = self
            .instances
            .iter()
            .find(|m| m.ns == old_ns && m.is_ns_root())
            .copied()
            .ok_or(EINVAL)?;
        let new_ns = self.next_mnt_ns.checked_add(1).ok_or(-28isize)?;
        let mut next_id = self.next_mount_id;
        let new_root_id = next_id;
        next_id = next_id.checked_add(1).ok_or(-28isize)?;
        let mut staged: Vec<Instance> = Vec::new();
        let mut id_map: Vec<(u32, u32)> = Vec::new();
        let mut queue: Vec<(u32, u32)> = Vec::new();
        staged.try_reserve(2).map_err(|_| super::ENOMEM)?;
        id_map.try_reserve(2).map_err(|_| super::ENOMEM)?;
        queue.try_reserve(2).map_err(|_| super::ENOMEM)?;
        staged.push(Instance {
            id: new_root_id,
            ns: new_ns,
            peer_group: old_root.peer_group,
            master_group: old_root.master_group,
            unbindable: old_root.unbindable,
            fs_root: old_root.fs_root,
            bind: old_root.bind,
            file_names: old_root.file_names,
            root: old_root.root,
            covered: super::PathRef {
                inode: old_root.root,
                mount: new_root_id,
            },
            flags: old_root.flags,
        });
        id_map.push((old_root.id, new_root_id));
        queue.push((old_root.id, new_root_id));
        let mut cursor = 0;
        while cursor < queue.len() {
            let (orig_parent, new_parent) = queue[cursor];
            cursor += 1;
            for child in &self.instances {
                if child.ns != old_ns
                    || child.detached()
                    || child.is_ns_root()
                    || child.covered.mount != orig_parent
                {
                    continue;
                }
                let id = next_id;
                next_id = id.checked_add(1).ok_or(-28isize)?;
                staged.try_reserve(1).map_err(|_| super::ENOMEM)?;
                id_map.try_reserve(1).map_err(|_| super::ENOMEM)?;
                queue.try_reserve(1).map_err(|_| super::ENOMEM)?;
                staged.push(Instance {
                    id,
                    ns: new_ns,
                    peer_group: child.peer_group,
                    master_group: child.master_group,
                    unbindable: child.unbindable,
                    fs_root: child.fs_root,
                    bind: !child.is_proc_base(),
                    file_names: child.file_names,
                    root: child.root,
                    covered: super::PathRef {
                        inode: child.covered.inode,
                        mount: new_parent,
                    },
                    flags: child.flags,
                });
                id_map.push((child.id, id));
                queue.push((child.id, id));
            }
        }
        self.instances
            .try_reserve(staged.len())
            .map_err(|_| super::ENOMEM)?;
        self.instances.extend(staged);
        self.next_mount_id = next_id;
        self.next_mnt_ns = new_ns;
        self.refresh_mount_index();
        Ok((new_ns, id_map))
    }

    pub(super) fn release_mount_ns(&mut self, ns: u32) {
        if ns <= 1 {
            return;
        }
        let still_used = self.tasks.iter().any(|t| t.tid != 0 && t.mnt_ns == ns)
            || self.processes.iter().any(|p| p.pid != 0 && p.mnt_ns == ns)
            || self
                .files
                .iter()
                .flatten()
                .any(|f| matches!(f.object, Object::MountNs(n) if n == ns));
        if still_used {
            return;
        }
        let mut ns_ids: Vec<u32> = Vec::new();
        for m in &self.instances {
            if m.ns == ns {
                ns_ids.push(m.id);
            }
        }
        for id in ns_ids {
            self.detach_instance(id);
        }
        self.reap_detached();
    }

    // 工作目录可能与别的任务共享。先分离路径状态，再把挂载编号切到副本，
    // 这样仍在原命名空间中的任务会继续使用它自己的目录视图。
    pub(super) fn unshare_mount_ns(&mut self) -> Result<()> {
        self.unshare_fs()?;
        let old_ns = self.tasks[self.current].mnt_ns.max(1);
        let (new_ns, id_map) = self.clone_mount_ns(old_ns)?;
        let remap = |mount: u32| {
            id_map
                .iter()
                .find(|&&(old, _)| old == mount)
                .map_or(mount, |&(_, new)| new)
        };
        let old_cwd = self.paths[self.fs_index].cwd;
        let old_root = self.paths[self.fs_index].root;
        self.paths[self.fs_index].cwd.mount = remap(old_cwd.mount);
        self.paths[self.fs_index].root.mount = remap(old_root.mount);
        self.tasks[self.current].mnt_ns = new_ns;
        if self.tasks[self.current].tid == self.processes[self.active].pid {
            self.processes[self.active].mnt_ns = new_ns;
        }
        self.release_detached(old_cwd.mount);
        self.release_detached(old_root.mount);
        self.release_mount_ns(old_ns);
        Ok(())
    }

    pub(super) fn setns(&mut self, fd: usize, nstype: usize) -> Result<usize> {
        const CLONE_NEWNS: usize = 0x0002_0000;
        if nstype != 0 && nstype != CLONE_NEWNS {
            return Err(EINVAL);
        }
        let (_, file) = self.open_file(fd)?;
        let Object::MountNs(target_ns) = file.object else {
            return Err(EINVAL);
        };
        if self.paths[self.fs_index].users > 1 {
            return Err(EINVAL);
        }
        let new_root_id = self.ns_root_mount(target_ns).ok_or(EINVAL)?;
        let old_ns = self.tasks[self.current].mnt_ns.max(1);
        let old_cwd = self.paths[self.fs_index].cwd;
        let old_root = self.paths[self.fs_index].root;
        let new_root = super::PathRef {
            inode: ext4::ROOT,
            mount: new_root_id,
        };
        self.paths[self.fs_index].root = new_root;
        self.paths[self.fs_index].cwd = new_root;
        self.tasks[self.current].mnt_ns = target_ns;
        if self.tasks[self.current].tid == self.processes[self.active].pid {
            self.processes[self.active].mnt_ns = target_ns;
        }
        self.collect(old_cwd.inode);
        self.collect(old_root.inode);
        self.release_detached(old_cwd.mount);
        self.release_detached(old_root.mount);
        self.release_mount_ns(old_ns);
        Ok(0)
    }

    pub(super) fn is_ns_root(&self, path: super::PathRef) -> bool {
        path == super::ROOT_PATH
            || self
                .instance_by_id(path.mount)
                .is_some_and(|m| m.is_ns_root() && m.root == path.inode)
    }

    pub(super) fn proc_mount_for_root(&self, root_mount: u32) -> u32 {
        self.instances
            .iter()
            .find(|m| m.is_proc_base() && m.covered.mount == root_mount)
            .map_or(2, |m| m.id)
    }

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
        let mut found = super::OpenLookup::EMPTY;
        let node = self.resolve_entry(
            fs,
            self.paths[self.fs_index].cwd,
            path,
            true,
            super::ResolveOptions::NONE,
            None,
            None,
            Some(&mut found),
        )?;
        Ok((node, found.name))
    }

    fn inode_under_root_in_fs<R: ReadAt>(
        &self,
        fs: &mut Ext4<'_, R>,
        root_inode: u32,
        mut node: u32,
    ) -> bool {
        if root_inode == node {
            return true;
        }
        if self.filesystem_id(root_inode) != self.filesystem_id(node) {
            return false;
        }
        if root_inode >= FIRST_INODE && node >= FIRST_INODE {
            return self.ram.borrow().is_ancestor(root_inode, node);
        }
        for _ in 0..128 {
            if node == root_inode {
                return true;
            }
            if node == ext4::ROOT
                || node == 0
                || node == fat::FIRST
                || node == ext2::ROOT
                || procfs::is_proc(node)
                || self.tmpfs_root(node).is_some()
                || self.overlay_is_mount_root(node)
            {
                return false;
            }
            let parent = if node >= FIRST_INODE {
                match self.ram.borrow().parent(node) {
                    Ok(p) => p,
                    Err(_) => return false,
                }
            } else if fat::contains(node) {
                match self.mount.borrow().parent(node) {
                    Ok(p) => p,
                    Err(_) => return false,
                }
            } else if ext2::contains(node) {
                match self
                    .ext2_media()
                    .and_then(|mut disk| self.ext2_mount.borrow().parent(&mut disk, node))
                {
                    Ok(p) => p,
                    Err(_) => return false,
                }
            } else if overlay::contains(node) {
                match self.overlay_parent_inode(fs, node) {
                    Ok(p) => p,
                    Err(_) => return false,
                }
            } else {
                match self.lookup_underlying(fs, node, b"..") {
                    Ok(meta) => meta.inode,
                    Err(_) => return false,
                }
            };
            if parent == node {
                return false;
            }
            node = parent;
        }
        false
    }

    fn mountpoint_visible_in<R: ReadAt>(
        &self,
        fs: &mut Ext4<'_, R>,
        mount_root: u32,
        mp_inode: u32,
        file_dst_name: Option<super::OpenName>,
    ) -> bool {
        if mount_root == mp_inode {
            return true;
        }
        if let Some(name) = file_dst_name {
            name.parent != 0 && self.inode_under_root_in_fs(fs, mount_root, name.parent)
        } else {
            self.inode_under_root_in_fs(fs, mount_root, mp_inode)
        }
    }

    fn detach_from_peer_group(&mut self, id: u32) {
        let Some((old_pg, old_mg)) = self
            .instance_by_id(id)
            .map(|m| (m.peer_group, m.master_group))
        else {
            return;
        };
        if old_pg == 0 {
            return;
        }
        let has_other_peer = self
            .instances
            .iter()
            .any(|m| m.id != id && m.peer_group == old_pg);
        if !has_other_peer {
            for m in &mut self.instances {
                if m.master_group == old_pg {
                    m.master_group = old_mg;
                }
            }
        }
    }

    // 传播目标取决于本次操作之前的挂载关系。先收集接收者，避免把本轮刚创建的
    // 实例又当作新的传播起点，也便于在真正挂接前验证目标位置。
    #[allow(clippy::too_many_arguments)]
    fn collect_propagation_receivers<R: ReadAt>(
        &self,
        fs: &mut Ext4<'_, R>,
        dst_id: u32,
        mp_inode: u32,
        file_dst_name: Option<super::OpenName>,
        primary_pg: u32,
        primary_mg: u32,
        next_pg: &mut u32,
    ) -> Result<Vec<PropReceiver>> {
        let Some(dst_inst) = self.instance_by_id(dst_id) else {
            return Ok(Vec::new());
        };
        if dst_inst.detached() || !dst_inst.is_shared() {
            return Ok(Vec::new());
        }
        let root_pg = dst_inst.peer_group;
        let mut group_map: Vec<(u32, u32)> = Vec::new();
        group_map.try_reserve(4).map_err(|_| super::ENOMEM)?;
        group_map.push((root_pg, primary_pg));
        let mut queue: Vec<u32> = Vec::new();
        queue.try_reserve(4).map_err(|_| super::ENOMEM)?;
        queue.push(root_pg);
        let mut receivers: Vec<PropReceiver> = Vec::new();
        let mut cursor = 0;
        while cursor < queue.len() {
            let g = queue[cursor];
            cursor += 1;
            let child_g = group_map.iter().find(|&&(k, _)| k == g).unwrap().1;
            if g == root_pg {
                for m in &self.instances {
                    if m.id == dst_id || m.detached() || m.peer_group != root_pg {
                        continue;
                    }
                    if !self.mountpoint_visible_in(fs, m.root, mp_inode, file_dst_name) {
                        continue;
                    }
                    receivers.try_reserve(1).map_err(|_| super::ENOMEM)?;
                    receivers.push(PropReceiver {
                        target_id: m.id,
                        target_ns: m.ns,
                        peer_group: primary_pg,
                        master_group: primary_mg,
                        is_slave_copy: false,
                        receiver_peer_group: m.peer_group,
                    });
                }
            }
            for m in &self.instances {
                if m.id == dst_id || m.detached() || m.master_group != g {
                    continue;
                }
                let slave_pg = if m.peer_group != 0 {
                    if let Some(&(_, mapped)) = group_map.iter().find(|&&(k, _)| k == m.peer_group)
                    {
                        mapped
                    } else {
                        let new_g = *next_pg;
                        *next_pg = new_g.checked_add(1).ok_or(-28isize)?;
                        group_map.try_reserve(1).map_err(|_| super::ENOMEM)?;
                        group_map.push((m.peer_group, new_g));
                        queue.try_reserve(1).map_err(|_| super::ENOMEM)?;
                        queue.push(m.peer_group);
                        new_g
                    }
                } else {
                    0
                };
                if !self.mountpoint_visible_in(fs, m.root, mp_inode, file_dst_name) {
                    continue;
                }
                receivers.try_reserve(1).map_err(|_| super::ENOMEM)?;
                receivers.push(PropReceiver {
                    target_id: m.id,
                    target_ns: m.ns,
                    peer_group: slave_pg,
                    master_group: child_g,
                    is_slave_copy: true,
                    receiver_peer_group: m.peer_group,
                });
            }
        }
        Ok(receivers)
    }

    fn collect_propagation_closure(&self, start_id: u32) -> Result<Vec<u32>> {
        let Some(start) = self.instance_by_id(start_id) else {
            return Ok(Vec::new());
        };
        if start.detached() || !start.is_shared() {
            return Ok(Vec::new());
        }
        let root_pg = start.peer_group;
        let mut visited_groups: Vec<u32> = Vec::new();
        visited_groups.try_reserve(4).map_err(|_| super::ENOMEM)?;
        visited_groups.push(root_pg);
        let mut peers: Vec<u32> = Vec::new();
        let mut cursor = 0;
        while cursor < visited_groups.len() {
            let g = visited_groups[cursor];
            cursor += 1;
            if g == root_pg {
                for m in &self.instances {
                    if m.id != start_id && !m.detached() && m.peer_group == root_pg {
                        peers.try_reserve(1).map_err(|_| super::ENOMEM)?;
                        peers.push(m.id);
                    }
                }
            }
            for m in &self.instances {
                if m.id == start_id || m.detached() || m.master_group != g {
                    continue;
                }
                if m.peer_group != 0 && !visited_groups.contains(&m.peer_group) {
                    visited_groups.try_reserve(1).map_err(|_| super::ENOMEM)?;
                    visited_groups.push(m.peer_group);
                }
                if !peers.contains(&m.id) {
                    peers.try_reserve(1).map_err(|_| super::ENOMEM)?;
                    peers.push(m.id);
                }
            }
        }
        Ok(peers)
    }

    // 复制子树时需要同时记住原挂载的父子关系和目标空间的新编号。
    // 新子项必须接到对应的副本上，不能把原树中的父编号直接写入新实例。
    #[allow(clippy::too_many_arguments)]
    fn stage_subtree_children<R: ReadAt>(
        &self,
        fs: &mut Ext4<'_, R>,
        orig_root_mount: u32,
        orig_root_inode: u32,
        new_root_id: u32,
        target_ns: u32,
        copy_unbindable: bool,
        is_slave_copy: bool,
        receiver_pg: u32,
        sub_group_map: &mut Vec<(u32, u32, u32)>,
        next_id: &mut u32,
        next_pg: &mut u32,
        out: &mut Vec<Instance>,
    ) -> Result<()> {
        let mut queue: Vec<(u32, u32, u32)> = Vec::new();
        queue.try_reserve(4).map_err(|_| super::ENOMEM)?;
        queue.push((orig_root_mount, orig_root_inode, new_root_id));
        let mut cursor = 0;
        while cursor < queue.len() {
            let (orig_parent, orig_inode, new_parent) = queue[cursor];
            cursor += 1;
            for child in &self.instances {
                if child.detached() || child.is_ns_root() || child.covered.mount != orig_parent {
                    continue;
                }
                if child.is_proc_base() && !copy_unbindable {
                    continue;
                }
                if child.unbindable && !copy_unbindable {
                    continue;
                }
                let child_file_dst = child.file_names.map(|(_, d)| d);
                if !child.is_proc_base()
                    && !self.mountpoint_visible_in(
                        fs,
                        orig_inode,
                        child.covered.inode,
                        child_file_dst,
                    )
                {
                    continue;
                }
                let id = *next_id;
                *next_id = id.checked_add(1).ok_or(-28isize)?;
                let (peer_group, master_group, unbindable) = if copy_unbindable {
                    (child.peer_group, child.master_group, child.unbindable)
                } else if is_slave_copy {
                    let mg = if child.peer_group != 0 {
                        child.peer_group
                    } else {
                        child.master_group
                    };
                    let pg =
                        if receiver_pg != 0 && (child.peer_group != 0 || child.master_group != 0) {
                            if let Some(&(_, _, mapped)) = sub_group_map
                                .iter()
                                .find(|&&(rpg, cid, _)| rpg == receiver_pg && cid == child.id)
                            {
                                mapped
                            } else {
                                let new_g = *next_pg;
                                *next_pg = new_g.checked_add(1).ok_or(-28isize)?;
                                sub_group_map.try_reserve(1).map_err(|_| super::ENOMEM)?;
                                sub_group_map.push((receiver_pg, child.id, new_g));
                                new_g
                            }
                        } else {
                            0
                        };
                    (pg, mg, false)
                } else {
                    (child.peer_group, child.master_group, false)
                };
                out.try_reserve(1).map_err(|_| super::ENOMEM)?;
                out.push(Instance {
                    id,
                    ns: target_ns,
                    peer_group,
                    master_group,
                    unbindable,
                    fs_root: child.fs_root,
                    bind: if copy_unbindable { child.bind } else { true },
                    file_names: child.file_names,
                    root: child.root,
                    covered: super::PathRef {
                        inode: child.covered.inode,
                        mount: new_parent,
                    },
                    flags: child.flags,
                });
                queue.try_reserve(1).map_err(|_| super::ENOMEM)?;
                queue.push((child.id, child.root, id));
            }
        }
        Ok(())
    }

    fn tuck_existing_cover(
        &mut self,
        parent_id: u32,
        mp_inode: u32,
        file_dst_name: Option<super::OpenName>,
        new_id: u32,
        new_root: u32,
    ) {
        let target = super::PathRef {
            inode: mp_inode,
            mount: parent_id,
        };
        for m in &mut self.instances {
            if m.id == new_id || m.detached() || m.is_ns_root() || m.is_proc_base() {
                continue;
            }
            if m.covered != target {
                continue;
            }
            let name_match = match (file_dst_name, m.file_names) {
                (Some(expected), Some((_, actual))) => {
                    expected.parent == actual.parent
                        && expected.len == actual.len
                        && expected.name[..expected.len as usize]
                            == actual.name[..actual.len as usize]
                }
                (None, None) => true,
                _ => false,
            };
            if name_match {
                m.covered = super::PathRef {
                    inode: new_root,
                    mount: new_id,
                };
                break;
            }
        }
    }

    #[inline(never)]
    fn bind_mount<U: User, R: ReadAt>(
        &mut self,
        fs: &mut Ext4<'_, R>,
        source: usize,
        target: usize,
        recursive: bool,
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
        let src_inst = self.instance_by_id(src.mount).copied().ok_or(EINVAL)?;
        if src_inst.unbindable {
            return Err(EINVAL);
        }
        let dst_inst = self.instance_by_id(dst.mount).copied().ok_or(EINVAL)?;
        if dst_inst.detached() {
            return Err(EINVAL);
        }
        let mut next_id = self.next_mount_id;
        let mut next_pg = self.next_peer_group;
        let mut primary = self.clone_instance(src, src_name, dst.path(), dst_name, dst_inst.ns)?;
        primary.id = next_id;
        next_id = next_id.checked_add(1).ok_or(-28isize)?;
        // Determine primary propagation state from source + destination parent.
        if src_inst.peer_group != 0 {
            primary.peer_group = src_inst.peer_group;
            primary.master_group = src_inst.master_group;
        } else if dst_inst.is_shared() {
            primary.peer_group = next_pg;
            next_pg = next_pg.checked_add(1).ok_or(-28isize)?;
            primary.master_group = src_inst.master_group;
        } else {
            primary.peer_group = 0;
            primary.master_group = src_inst.master_group;
        }
        let mut staged: Vec<Instance> = Vec::new();
        staged.try_reserve(1).map_err(|_| super::ENOMEM)?;
        staged.push(primary);
        let mut sub_group_map: Vec<(u32, u32, u32)> = Vec::new();
        if recursive {
            self.stage_subtree_children(
                fs,
                src.mount,
                src.inode,
                primary.id,
                dst_inst.ns,
                false,
                false,
                0,
                &mut sub_group_map,
                &mut next_id,
                &mut next_pg,
                &mut staged,
            )?;
        }
        let file_dst = primary.file_names.map(|(_, d)| d);
        let receivers = self.collect_propagation_receivers(
            fs,
            dst.mount,
            dst.inode,
            file_dst,
            primary.peer_group,
            primary.master_group,
            &mut next_pg,
        )?;
        let mut prop_roots: Vec<(u32, u32, Option<super::OpenName>, u32, u32)> = Vec::new();
        for recv in receivers {
            let prop_id = next_id;
            next_id = next_id.checked_add(1).ok_or(-28isize)?;
            let mut copy = primary;
            copy.id = prop_id;
            copy.ns = recv.target_ns;
            copy.covered = super::PathRef {
                inode: dst.inode,
                mount: recv.target_id,
            };
            copy.peer_group = recv.peer_group;
            copy.master_group = recv.master_group;
            copy.unbindable = false;
            staged.try_reserve(1).map_err(|_| super::ENOMEM)?;
            staged.push(copy);
            prop_roots.try_reserve(1).map_err(|_| super::ENOMEM)?;
            prop_roots.push((recv.target_id, dst.inode, file_dst, prop_id, copy.root));
            if recursive {
                self.stage_subtree_children(
                    fs,
                    src.mount,
                    src.inode,
                    prop_id,
                    recv.target_ns,
                    false,
                    recv.is_slave_copy,
                    recv.receiver_peer_group,
                    &mut sub_group_map,
                    &mut next_id,
                    &mut next_pg,
                    &mut staged,
                )?;
            }
        }
        self.instances
            .try_reserve(staged.len())
            .map_err(|_| super::ENOMEM)?;
        for (parent_id, mp_inode, f_dst, new_id, new_root) in prop_roots {
            self.tuck_existing_cover(parent_id, mp_inode, f_dst, new_id, new_root);
        }
        self.instances.extend(staged);
        self.next_mount_id = next_id;
        self.next_peer_group = next_pg;
        self.refresh_mount_index();
        Ok(0)
    }

    pub(super) fn clone_instance(
        &self,
        src: super::Located,
        mut src_name: super::OpenName,
        covered: super::PathRef,
        dst_name: super::OpenName,
        ns: u32,
    ) -> Result<Instance> {
        let original = self.instances.iter().find(|m| m.id == src.mount);
        if original.is_some_and(|m| m.unbindable) {
            return Err(EINVAL);
        }
        let flags = match original {
            Some(m) if !m.is_ns_root() => m.flags,
            Some(m) => {
                m.flags
                    | if src.inode < FIRST_INODE {
                        MS_RDONLY
                    } else {
                        0
                    }
            }
            None => {
                if src.inode < FIRST_INODE {
                    MS_RDONLY
                } else {
                    0
                }
            }
        };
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
            id: self.next_mount_id,
            ns,
            peer_group: 0,
            master_group: 0,
            unbindable: false,
            fs_root,
            bind: true,
            file_names,
            root: src.inode,
            covered,
            flags,
        })
    }

    pub(super) fn in_subtree(&self, mut id: u32, ancestor: u32) -> bool {
        let mut steps = 0;
        while id != ancestor {
            let Some(m) = self.instance_by_id(id) else {
                return false;
            };
            if m.detached() || m.is_ns_root() || steps >= self.instances.len() {
                return false;
            }
            id = m.covered.mount;
            steps += 1;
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

    pub(super) fn relocate<R: ReadAt>(
        &mut self,
        fs: &mut Ext4<'_, R>,
        src: super::Located,
        dst: super::Located,
        name: super::OpenName,
    ) -> Result<usize> {
        let current = *self.instance_at_root(src.path()).ok_or(EINVAL)?;
        if current.is_ns_root() || current.is_proc_base() {
            return Err(EINVAL);
        }
        if dst.links == 0 {
            return Err(super::ENOENT);
        }
        let dst_inst = self.instance_by_id(dst.mount).copied().ok_or(EINVAL)?;
        // No namespace for a new attachment below a detached tree.
        if dst_inst.detached()
            || self
                .instances
                .iter()
                .any(|m| m.covers(dst.path(), name.parent, &name.name[..name.len as usize]))
        {
            return Err(EBUSY);
        }
        // Linux forbids moving a mount whose current parent is shared, or
        // moving an unbindable mount onto a shared parent.
        if !current.detached()
            && self
                .instance_by_id(current.covered.mount)
                .is_some_and(Instance::is_shared)
        {
            return Err(EINVAL);
        }
        if current.unbindable && dst_inst.is_shared() {
            return Err(EINVAL);
        }
        if self.in_subtree(dst.mount, src.mount) {
            return Err(EINVAL);
        }
        if src.is_directory() != dst.is_directory() {
            return Err(ENOTDIR);
        }
        if dst.inode == ext4::ROOT || procfs::is_proc(dst.inode) || dst.inode == rtc::DEV {
            return Err(EBUSY);
        }
        if !dst.is_directory() && (!dst.is_file() || name.len == 0) {
            return Err(EINVAL);
        }
        // 接收传播的挂载实例也要分配编号。先在局部变量中推进编号，收集完
        // 接收点并预留空间后再修改原挂载树，避免只移动了源端。
        let mut next_id = self.next_mount_id;
        let mut next_pg = self.next_peer_group;
        let promoted_pg = if dst_inst.is_shared() && current.peer_group == 0 {
            let g = next_pg;
            next_pg = next_pg.checked_add(1).ok_or(-28isize)?;
            g
        } else {
            current.peer_group
        };
        let file_dst = current.file_names.map(|_| name);
        let mut staged: Vec<Instance> = Vec::new();
        let mut prop_roots: Vec<(u32, u32, Option<super::OpenName>, u32, u32)> = Vec::new();
        if dst_inst.is_shared() {
            let receivers = self.collect_propagation_receivers(
                fs,
                dst.mount,
                dst.inode,
                file_dst,
                promoted_pg,
                current.master_group,
                &mut next_pg,
            )?;
            let mut sub_group_map: Vec<(u32, u32, u32)> = Vec::new();
            for recv in receivers {
                let prop_id = next_id;
                next_id = next_id.checked_add(1).ok_or(-28isize)?;
                let mut copy = current;
                copy.id = prop_id;
                copy.ns = recv.target_ns;
                copy.bind = true;
                copy.covered = super::PathRef {
                    inode: dst.inode,
                    mount: recv.target_id,
                };
                if let Some((_, dst_n)) = &mut copy.file_names {
                    *dst_n = name;
                }
                copy.peer_group = recv.peer_group;
                copy.master_group = recv.master_group;
                copy.unbindable = false;
                staged.try_reserve(1).map_err(|_| super::ENOMEM)?;
                staged.push(copy);
                prop_roots.try_reserve(1).map_err(|_| super::ENOMEM)?;
                prop_roots.push((recv.target_id, dst.inode, file_dst, prop_id, copy.root));
                self.stage_subtree_children(
                    fs,
                    current.id,
                    current.root,
                    prop_id,
                    recv.target_ns,
                    false,
                    recv.is_slave_copy,
                    recv.receiver_peer_group,
                    &mut sub_group_map,
                    &mut next_id,
                    &mut next_pg,
                    &mut staged,
                )?;
            }
        }
        self.instances
            .try_reserve(staged.len())
            .map_err(|_| super::ENOMEM)?;
        // All fallible checks and reservations precede the update.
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
        let target_ns = dst_inst.ns;
        for index in 0..self.instances.len() {
            let id = self.instances[index].id;
            if id == src.mount || self.in_subtree(id, src.mount) {
                self.instances[index].ns = target_ns;
            }
        }
        let moved = self
            .instances
            .iter_mut()
            .find(|m| m.id == src.mount)
            .unwrap();
        moved.covered = dst.path();
        moved.peer_group = promoted_pg;
        if let Some((_, dst_name)) = &mut moved.file_names {
            *dst_name = name;
        }
        for (parent_id, mp_inode, f_dst, new_id, new_root) in prop_roots {
            self.tuck_existing_cover(parent_id, mp_inode, f_dst, new_id, new_root);
        }
        self.instances.extend(staged);
        self.next_mount_id = next_id;
        self.next_peer_group = next_pg;
        self.refresh_mount_index();
        Ok(0)
    }

    pub(super) fn set_propagation(
        &mut self,
        path: super::PathRef,
        flag: usize,
        recursive: bool,
    ) -> Result<usize> {
        if self.instance_at_root(path).is_none() {
            return Err(EINVAL);
        }
        let mut ids: Vec<u32> = Vec::new();
        for m in &self.instances {
            if m.id == path.mount || (recursive && self.in_subtree(m.id, path.mount)) {
                ids.try_reserve(1).map_err(|_| super::ENOMEM)?;
                ids.push(m.id);
            }
        }
        for id in ids {
            match flag {
                MS_PRIVATE => {
                    self.detach_from_peer_group(id);
                    if let Some(m) = self.instances.iter_mut().find(|m| m.id == id) {
                        m.peer_group = 0;
                        m.master_group = 0;
                        m.unbindable = false;
                    }
                }
                MS_UNBINDABLE => {
                    self.detach_from_peer_group(id);
                    if let Some(m) = self.instances.iter_mut().find(|m| m.id == id) {
                        m.peer_group = 0;
                        m.master_group = 0;
                        m.unbindable = true;
                    }
                }
                MS_SHARED => {
                    let needs_pg = self.instance_by_id(id).is_some_and(|m| m.peer_group == 0);
                    let new_pg = if needs_pg {
                        let g = self.next_peer_group;
                        self.next_peer_group = g.checked_add(1).ok_or(-28isize)?;
                        Some(g)
                    } else {
                        None
                    };
                    if let Some(m) = self.instances.iter_mut().find(|m| m.id == id) {
                        m.unbindable = false;
                        if let Some(g) = new_pg {
                            m.peer_group = g;
                        }
                    }
                }
                MS_SLAVE => {
                    let Some((old_pg, old_mg)) = self
                        .instance_by_id(id)
                        .map(|m| (m.peer_group, m.master_group))
                    else {
                        continue;
                    };
                    if old_pg != 0 {
                        let has_other_peer = self
                            .instances
                            .iter()
                            .any(|m| m.id != id && m.peer_group == old_pg);
                        if has_other_peer {
                            if let Some(m) = self.instances.iter_mut().find(|m| m.id == id) {
                                m.peer_group = 0;
                                m.master_group = old_pg;
                                m.unbindable = false;
                            }
                        } else {
                            for m in &mut self.instances {
                                if m.master_group == old_pg {
                                    m.master_group = old_mg;
                                }
                            }
                            if let Some(m) = self.instances.iter_mut().find(|m| m.id == id) {
                                m.peer_group = 0;
                                m.master_group = old_mg;
                                m.unbindable = false;
                            }
                        }
                    } else if let Some(m) = self.instances.iter_mut().find(|m| m.id == id) {
                        m.unbindable = false;
                    }
                }
                _ => return Err(EINVAL),
            }
        }
        Ok(0)
    }

    // 为一次成组移除判断忙状态时，可排除本轮一起处理的子挂载。
    // 仍被打开文件或进程路径持有的实例不能仅因子树也要卸载就视为空闲。
    fn instance_busy_excluding(&self, id: u32, ignore_children: &[u32]) -> bool {
        // 工作目录、打开文件和映射仍可持有挂载，不能只检查子挂载。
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
            || self.instances.iter().any(|m| {
                !m.is_ns_root() && m.covered.mount == id && !ignore_children.contains(&m.id)
            })
    }

    fn instance_busy(&self, id: u32) -> bool {
        self.instance_busy_excluding(id, &[])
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
                let node = self.resolve(
                    fs,
                    self.paths[self.fs_index].cwd,
                    U::path(target, &mut path)?,
                    true,
                )?;
                return self.set_propagation(node.path(), flag, recursive);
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
                return self.bind_mount::<U, R>(fs, source, target, recursive, &mut path);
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
            Cgroup(bool),
            Tmpfs,
            Vfat,
            Ext2,
            Overlay,
        }
        let mount_kind = match U::path(kind, &mut path)? {
            "cgroup" => MountKind::Cgroup(false),
            "cgroup2" => MountKind::Cgroup(true),
            "tmpfs" => MountKind::Tmpfs,
            "vfat" => MountKind::Vfat,
            "ext2" => MountKind::Ext2,
            "overlay" => MountKind::Overlay,
            _ => return Err(ENODEV),
        };
        let mut block_device = None;
        let mut saved_source = None;
        match mount_kind {
            MountKind::Cgroup(_) | MountKind::Tmpfs | MountKind::Overlay => {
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
        let dst_inst = self.instance_by_id(target.mount).copied().ok_or(EINVAL)?;
        if dst_inst.detached()
            || matches!(target.inode, ext4::ROOT | rtc::DEV)
            || procfs::is_proc(target.inode)
            || (matches!(mount_kind, MountKind::Overlay)
                && (self.overlay_is_mount_root(target.inode)
                    || self.overlay_root_for_covered(target.inode).is_some()))
        {
            return Err(EBUSY);
        }
        let options = if options == 0 {
            ""
        } else {
            U::path(options, &mut path)?
        };
        let mut next_id = self.next_mount_id;
        let mut next_pg = self.next_peer_group;
        let id = next_id;
        next_id = id.checked_add(1).ok_or(-28isize)?;
        let primary_pg = if dst_inst.is_shared() {
            let g = next_pg;
            next_pg = g.checked_add(1).ok_or(-28isize)?;
            g
        } else {
            0
        };
        let receivers = if dst_inst.is_shared() {
            self.collect_propagation_receivers(
                fs,
                target.mount,
                target.inode,
                None,
                primary_pg,
                0,
                &mut next_pg,
            )?
        } else {
            Vec::new()
        };
        self.instances
            .try_reserve(1 + receivers.len())
            .map_err(|_| -12isize)?;
        next_id
            .checked_add(receivers.len() as u32)
            .ok_or(-28isize)?;
        let mut bind = false;
        let root = match mount_kind {
            MountKind::Cgroup(unified) => {
                let (root, existing) = self.mount_cgroup::<U>(
                    target.inode,
                    flags,
                    options,
                    saved_source,
                    unified,
                    id,
                )?;
                // A second view of a named hierarchy shares the same backend
                // and lifetime rules as a bind mount of its root.
                bind = existing;
                root
            }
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
        self.instances.push(Instance {
            id,
            ns: dst_inst.ns,
            peer_group: primary_pg,
            master_group: 0,
            unbindable: false,
            root,
            fs_root: root,
            bind,
            file_names: None,
            covered: target.path(),
            flags,
        });
        for recv in receivers {
            let prop_id = next_id;
            next_id = next_id.checked_add(1).ok_or(-28isize)?;
            self.tuck_existing_cover(recv.target_id, target.inode, None, prop_id, root);
            self.instances.push(Instance {
                id: prop_id,
                ns: recv.target_ns,
                peer_group: recv.peer_group,
                master_group: recv.master_group,
                unbindable: false,
                root,
                fs_root: root,
                bind: true,
                file_names: None,
                covered: super::PathRef {
                    inode: target.inode,
                    mount: recv.target_id,
                },
                flags,
            });
        }
        self.next_mount_id = next_id;
        self.next_peer_group = next_pg;
        self.refresh_mount_index();
        Ok(0)
    }

    #[inline(never)]
    pub(super) fn unmount<U: User, R: ReadAt>(
        &mut self,
        fs: &mut Ext4<'_, R>,
        target: usize,
        flags: usize,
    ) -> Result<usize> {
        if flags & !(MNT_FORCE | MNT_DETACH | MNT_EXPIRE | UMOUNT_NOFOLLOW) != 0
            || (flags & MNT_EXPIRE != 0 && flags & (MNT_FORCE | MNT_DETACH) != 0)
        {
            return Err(EINVAL);
        }
        let mut path = [0; MAX_PATH];
        let cwd = self.paths[self.fs_index].cwd;
        let follow = flags & UMOUNT_NOFOLLOW == 0;
        let target = self.resolve(fs, cwd, U::path(target, &mut path)?, follow)?;
        if flags & MNT_DETACH != 0 {
            self.detach_mount(target.path())
        } else {
            self.unmount_with_propagation(target.path())
        }
    }

    fn collect_propagated_unmounts(&self, target: &Instance) -> Result<Vec<u32>> {
        let mut extra = Vec::new();
        if target.detached() || target.is_ns_root() || target.is_proc_base() {
            return Ok(extra);
        }
        let parent_id = target.covered.mount;
        let mp_inode = target.covered.inode;
        let mp_file = target.file_names.map(|(_, d)| d);
        let peers = self.collect_propagation_closure(parent_id)?;
        for peer_id in peers {
            for m in &self.instances {
                if m.id == target.id || m.detached() || m.is_ns_root() || m.is_proc_base() {
                    continue;
                }
                if m.covered.mount != peer_id || m.covered.inode != mp_inode {
                    continue;
                }
                let name_match = match (mp_file, m.file_names) {
                    (Some(a), Some((_, b))) => {
                        a.parent == b.parent
                            && a.len == b.len
                            && a.name[..a.len as usize] == b.name[..b.len as usize]
                    }
                    (None, None) => true,
                    _ => false,
                };
                if name_match && !extra.contains(&m.id) {
                    extra.try_reserve(1).map_err(|_| super::ENOMEM)?;
                    extra.push(m.id);
                }
            }
        }
        Ok(extra)
    }

    fn try_untuck_and_release(&mut self, id: u32) -> bool {
        let Some(m) = self.instance_by_id(id).copied() else {
            return false;
        };
        if m.is_ns_root() || m.is_proc_base() {
            return false;
        }
        // Check if `m` was tucked underneath a single cover mounted directly
        // on `m`'s root (just like Linux's propagate_umount reparenting).
        let cover_id = {
            let mut found = None;
            let mut count = 0usize;
            for child in &self.instances {
                if !child.detached() && !child.is_ns_root() && child.covered.mount == m.id {
                    count += 1;
                    if child.covered.inode == m.root {
                        found = Some(child.id);
                    }
                }
            }
            if count == 1 { found } else { None }
        };
        if let Some(top_id) = cover_id {
            if !self.instance_busy_excluding(m.id, &[top_id]) {
                if let Some(top) = self.instances.iter_mut().find(|x| x.id == top_id) {
                    top.covered = m.covered;
                }
                return self
                    .release_instance(super::PathRef {
                        inode: m.root,
                        mount: m.id,
                    })
                    .is_ok();
            }
        } else if !self.instance_busy(m.id) {
            return self
                .release_instance(super::PathRef {
                    inode: m.root,
                    mount: m.id,
                })
                .is_ok();
        }
        false
    }

    fn unmount_with_propagation(&mut self, target: super::PathRef) -> Result<usize> {
        let inst = *self.instance_at_root(target).ok_or(EINVAL)?;
        if inst.is_ns_root() || inst.is_proc_base() {
            return Err(EBUSY);
        }
        if self.instance_busy(inst.id) {
            return Err(EBUSY);
        }
        let mut propagated = self.collect_propagated_unmounts(&inst)?;
        // Release `target` first so a self-propagated parent/child chain
        // (e.g. moving a shared mount onto a subdirectory of its own peer)
        // clears `target` as a child before evaluating its parent peer.
        // Any shared superblock remains pinned by remaining instances until
        // the last one is released.
        let result = self.release_instance(target)?;
        loop {
            let mut progress = false;
            let mut idx = 0;
            while idx < propagated.len() {
                if self.try_untuck_and_release(propagated[idx]) {
                    propagated.swap_remove(idx);
                    progress = true;
                } else {
                    idx += 1;
                }
            }
            if !progress {
                break;
            }
        }
        Ok(result)
    }

    // 分离只切断从原挂载点进入的路径。已经持有实例的打开文件和目录仍可存活，
    // 后续关闭或路径变更释放引用后，回收过程才有机会真正移除实例。
    fn detach_mount(&mut self, target: super::PathRef) -> Result<usize> {
        let inst = *self.instance_at_root(target).ok_or(EINVAL)?;
        if inst.is_ns_root() || inst.is_proc_base() {
            return Err(EBUSY);
        }
        let mut roots = Vec::new();
        roots.try_reserve(1).map_err(|_| super::ENOMEM)?;
        roots.push(inst.id);
        let propagated = self.collect_propagated_unmounts(&inst)?;
        for id in propagated {
            if !roots.contains(&id) {
                roots.try_reserve(1).map_err(|_| super::ENOMEM)?;
                roots.push(id);
            }
        }
        let mut detached_ids = Vec::new();
        for &r in &roots {
            for m in &self.instances {
                if (m.id == r || self.in_subtree(m.id, r)) && !detached_ids.contains(&m.id) {
                    detached_ids.try_reserve(1).map_err(|_| super::ENOMEM)?;
                    detached_ids.push(m.id);
                }
            }
        }
        for &id in &detached_ids {
            self.detach_instance(id);
        }
        self.reap_detached();
        Ok(0)
    }

    fn detach_instance(&mut self, id: u32) {
        // 解除原目录的挂载关系，让路径可立即复用。旧引用仍通过实例编号访问原对象。
        self.detach_from_peer_group(id);
        let Some(m) = self.instances.iter_mut().find(|m| m.id == id) else {
            return;
        };
        let bind = m.bind;
        let root = m.fs_root;
        m.covered = super::PathRef { inode: 0, mount: 0 };
        m.ns = 0;
        m.peer_group = 0;
        m.master_group = 0;
        m.unbindable = false;
        if m.is_proc_base() {
            m.bind = true;
        }
        // A directory may be removed immediately after MNT_DETACH. Open
        // references keep the superblock, not its former mountpoint, alive.
        // Namespace copies and bind mounts never own the primary attachment.
        if !bind {
            if root == fat::FIRST {
                self.mount.get_mut().covered = 0;
            } else if root == ext2::ROOT {
                self.ext2_mount.get_mut().covered = 0;
            } else if overlay::contains(root) {
                if let Some(ovl) = self
                    .overlay
                    .get_mut()
                    .mounts
                    .iter_mut()
                    .find(|ovl| ovl.root == root)
                {
                    ovl.covered = 0;
                }
            } else if let Some(t) = self.tmpfs.iter_mut().find(|t| t.root == root) {
                t.covered = 0;
            }
        }
        self.refresh_mount_index();
    }

    pub(super) fn reap_detached(&mut self) {
        // 跳过仍忙的后端，继续尝试其余候选。成功释放后重新计算依赖，整轮无进展才退出。
        loop {
            let mut candidates = Vec::new();
            for m in self.instances.iter().rev() {
                if m.detached() && !self.instance_busy(m.id) {
                    candidates.push(super::PathRef {
                        inode: m.root,
                        mount: m.id,
                    });
                }
            }
            let mut released = false;
            for path in candidates {
                if self.release_instance(path).is_ok() {
                    released = true;
                    break;
                }
            }
            if !released {
                break;
            }
        }
    }

    pub(super) fn release_detached(&mut self, id: u32) {
        if id <= super::fs_context::ANON_MOUNT {
            return;
        }
        if self.instances.iter().any(|m| m.id == id && m.detached()) {
            self.reap_detached();
        }
    }

    // 挂载实例和实际卷的生命周期不同。释放某个视图前要分别检查根实例、
    // 仍在使用的挂载和后端引用，不能把每次卸载都视为最后一次关闭设备。
    fn release_instance(&mut self, target: super::PathRef) -> Result<usize> {
        let instance = *self.instance_at_root(target).ok_or(EINVAL)?;
        if instance.is_ns_root() || instance.is_proc_base() {
            return Err(EBUSY);
        }
        if self.instance_busy(instance.id) {
            return Err(EBUSY);
        }
        self.detach_from_peer_group(instance.id);
        let root = instance.fs_root;
        // The backend outlives its original attachment if aliases remain.
        // No filesystem-wide watch or page is released on an intermediate detach.
        if root == ext4::ROOT
            || root == procfs::ROOT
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
                    if let Some(m) = self
                        .overlay
                        .get_mut()
                        .mounts
                        .iter_mut()
                        .find(|m| m.root == root)
                    {
                        m.covered = 0;
                    }
                } else if let Some(m) = self.tmpfs.iter_mut().find(|m| m.root == root) {
                    m.covered = 0;
                }
            }
            self.instances.retain(|m| m.id != target.mount);
            self.refresh_mount_index();
            return Ok(0);
        }
        if self.overlay_is_mount_root(root) {
            self.unmount_overlay(root)?;
            self.instances.retain(|m| m.id != target.mount);
            self.refresh_mount_index();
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
            self.unmount_cgroup(root);
            self.ram.borrow_mut().remove_mount(root);
            self.tmpfs.remove(slot);
            self.instances.retain(|m| m.id != target.mount);
            self.refresh_mount_index();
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
            self.refresh_mount_index();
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
        self.refresh_mount_index();
        Ok(0)
    }

    pub(super) fn mount_busy(&self, inside: impl Fn(u32) -> bool) -> bool {
        self.mount_busy_except_loops(&inside) || self.loops.uses_any(inside)
    }
    pub(super) fn mount_busy_except_loops(&self, inside: impl Fn(u32) -> bool) -> bool {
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
        let overlay_summaries = self.overlay_mount_views();
        let target_ns = self.instance_by_id(root.mount).map_or(1, |m| m.ns);
        let mut out = ProcOutput {
            offset,
            output,
            len: 0,
        };
        let mut path = [0; MAX_PATH];
        for inst in &self.instances {
            if inst.detached() || inst.ns != target_ns {
                continue;
            }
            if out.len == out.output.len() {
                return Ok(out.len);
            }
            let mount = match inst.fs_root {
                ext4::ROOT => MountView {
                    root: ext4::ROOT,
                    kind: b"ext4",
                    source: ext4_source,
                    read_only: true,
                    tmpfs: None,
                    overlay: None,
                },
                procfs::ROOT => MountView {
                    root: procfs::ROOT,
                    kind: b"proc",
                    source: b"proc",
                    read_only: true,
                    tmpfs: None,
                    overlay: None,
                },
                fat::FIRST => {
                    let Some(view) = vfat.as_ref() else {
                        continue;
                    };
                    MountView {
                        root: view.root,
                        kind: view.kind,
                        source: view.source,
                        read_only: view.read_only,
                        tmpfs: None,
                        overlay: None,
                    }
                }
                ext2::ROOT => {
                    let Some(view) = ext2_view.as_ref() else {
                        continue;
                    };
                    MountView {
                        root: view.root,
                        kind: view.kind,
                        source: view.source,
                        read_only: view.read_only,
                        tmpfs: None,
                        overlay: None,
                    }
                }
                fs_root if overlay::contains(fs_root) => {
                    let Some(ovl) = overlay_summaries.iter().find(|o| o.root == fs_root) else {
                        continue;
                    };
                    MountView {
                        root: ovl.root,
                        kind: b"overlay",
                        source: &ovl.source,
                        read_only: ovl.read_only,
                        tmpfs: None,
                        overlay: Some(ovl),
                    }
                }
                fs_root => {
                    let Some(t) = self.tmpfs.iter().find(|t| t.root == fs_root) else {
                        continue;
                    };
                    MountView {
                        root: t.root,
                        kind: self
                            .cgroups
                            .hierarchy(t.root)
                            .map_or(b"tmpfs" as &[u8], |h| h.kind()),
                        source: t.source.as_deref().unwrap_or(b"none"),
                        read_only: t.read_only,
                        tmpfs: Some(t),
                        overlay: None,
                    }
                }
            };
            let id = inst.id;
            let parent = if inst.is_ns_root() {
                inst.id
            } else {
                inst.covered.mount
            };
            let inode = inst.root;
            let at = super::PathRef { inode, mount: id };
            let (start, visible) = self.directory_path_from(fs, at, root, &mut path, false)?;
            if !visible {
                continue;
            }
            let path = &path[start..MAX_PATH - 1];
            let super_ro = mount.read_only && !(inode >= FIRST_INODE && mount.root == ext4::ROOT);
            let access = if super_ro || self.check_mount_write(id).is_err() {
                b"ro"
            } else {
                b"rw"
            };
            if mountinfo {
                let super::blocks::DeviceNumber { major, minor } = self.stat_device(inode);
                write!(out, "{id} {parent} {major}:{minor} ").unwrap();
                let source_name = inst.file_names.as_ref().map(|(src, _)| src);
                let mut source_path = [0; MAX_PATH];
                let (start, _) = self.directory_path_from(
                    fs,
                    super::PathRef {
                        inode: source_name.map_or(inode, |src| src.parent),
                        mount: 0,
                    },
                    super::PathRef {
                        inode: mount.root,
                        mount: 0,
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
                if inst.peer_group != 0 {
                    write!(out, " shared:{}", inst.peer_group).unwrap();
                }
                if inst.master_group != 0 {
                    write!(out, " master:{}", inst.master_group).unwrap();
                }
                if inst.unbindable {
                    out.append(b" unbindable");
                }
                out.append(b" - ");
                out.append(mount.kind);
                out.append(b" ");
                append_escaped(&mut out, mount.source);
                out.append(b" ");
                out.append(if super_ro { b"ro" } else { b"rw" });
                if let Some(h) = self.cgroups.hierarchy(mount.root) {
                    h.options(&self.cgroups, &mut out);
                } else if let Some(tmpfs) = mount.tmpfs {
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
                if let Some(h) = self.cgroups.hierarchy(mount.root) {
                    h.options(&self.cgroups, &mut out);
                }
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
