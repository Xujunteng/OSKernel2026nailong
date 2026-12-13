// SPDX-License-Identifier: GPL-3.0-only
//! Linux mount descriptors share the normal O_PATH open description.
use super::super::{AT_FDCWD, EFAULT, ENOENT, Ext4, Located, MAX_PATH, ReadAt, ResolveOptions};
use super::super::{
    EINVAL, ENOMEM, FileState, O_CLOEXEC, O_PATH, Object, OpenName, PathRef, Result, User,
};
use super::{Instance, MS_NOATIME, MS_NODIRATIME, MS_RELATIME, MS_STRICTATIME, Propagation};

const ATIME: u64 = 0x70;
const NOSYMFOLLOW: u64 = 0x200000;
const ATTR_MASK: u64 = 0xff | NOSYMFOLLOW;
const DETACHED: PathRef = PathRef { inode: 0, mount: 0 };

// Linux MOUNT_ATTR_* and MS_* use different encodings above NOEXEC.
fn mount_bits(attrs: u64) -> Result<usize> {
    if attrs & !ATTR_MASK != 0 {
        return Err(EINVAL);
    }
    let mut flags = attrs as usize & 15;
    flags |= match attrs & ATIME {
        0 => MS_RELATIME,
        0x10 => MS_NOATIME,
        0x20 => MS_STRICTATIME,
        _ => return Err(EINVAL),
    };
    if attrs & 0x80 != 0 {
        flags |= MS_NODIRATIME;
    }
    if attrs & NOSYMFOLLOW != 0 {
        flags |= super::MS_NOSYMFOLLOW;
    }
    Ok(flags)
}

impl FileState {
    fn path_descriptor<U: User>(
        &mut self,
        path: PathRef,
        name: OpenName,
        cloexec: bool,
    ) -> Result<usize> {
        let fd = self.next_open_fd::<U>()?;
        let slot = self.install(
            fd,
            Object::Node(path.inode),
            O_PATH | if cloexec { O_CLOEXEC } else { 0 },
        );
        self.files[slot].as_mut().unwrap().mount = path.mount;
        self.open_names[slot] = name;
        Ok(fd)
    }

    fn detached_descriptor<U: User>(&mut self, instance: Instance, cloexec: bool) -> Result<usize> {
        let next = instance.id.checked_add(1).ok_or(-28isize)?;
        self.instances.try_reserve(1).map_err(|_| ENOMEM)?;
        let path = PathRef {
            inode: instance.root,
            mount: instance.id,
        };
        let name = instance
            .file_names
            .map_or(OpenName::EMPTY, |(name, _)| name);
        let fd = self.path_descriptor::<U>(path, name, cloexec)?;
        self.instances.push(instance);
        self.next_mount_id = next;
        Ok(fd)
    }

    pub(in super::super) fn tmpfs_descriptor<U: User>(
        &mut self,
        root: u32,
        cloexec: bool,
        attrs: u32,
    ) -> Result<usize> {
        let flags = mount_bits(u64::from(attrs))?;
        self.detached_descriptor::<U>(
            Instance {
                id: self.next_mount_id,
                propagation: Propagation::Private,
                fs_root: root,
                root,
                bind: false,
                file_names: None,
                covered: DETACHED,
                flags,
            },
            cloexec,
        )
    }
}

impl FileState {
    #[inline(never)]
    fn mount_endpoint<U: User, R: ReadAt>(
        &self,
        fs: &mut Ext4<'_, R>,
        fd: usize,
        ptr: usize,
        empty: bool,
        follow: bool,
    ) -> Result<(Located, OpenName)> {
        if ptr == 0 {
            return Err(EFAULT);
        }
        let fd = fd as i32 as isize as usize;
        let mut buffer = [0; MAX_PATH];
        let path = U::path(ptr, &mut buffer)?;
        if path.is_empty() {
            if !empty {
                return Err(ENOENT);
            }
            if fd as isize == AT_FDCWD {
                return Ok((
                    self.located(fs, self.processes[self.active].cwd)?,
                    OpenName::EMPTY,
                ));
            }
            let (slot, file) = self.open_file(fd)?;
            let Object::Node(inode) = file.object else {
                return Err(EINVAL);
            };
            return Ok((
                self.located(
                    fs,
                    PathRef {
                        inode,
                        mount: file.mount,
                    },
                )?,
                self.open_names[slot],
            ));
        }
        let base = self.base(fs, fd, path)?;
        let mut name = OpenName::EMPTY;
        let node = self.resolve_entry(
            fs,
            base,
            path,
            follow,
            ResolveOptions::NONE,
            None,
            None,
            Some(&mut name),
        )?;
        Ok((node, name))
    }

    pub(in super::super) fn move_mount_at<U: User, R: ReadAt>(
        &mut self,
        fs: &mut Ext4<'_, R>,
        args: [usize; 6],
    ) -> Result<usize> {
        let [from, source, to, target, flags, _] = args;
        let flags = flags as u32;
        // No automount trigger exists, so F/T_AUTOMOUNTS do not change lookup.
        if flags & !0x77 != 0 {
            return Err(EINVAL);
        }
        let (src, _) =
            self.mount_endpoint::<U, R>(fs, from, source, flags & 4 != 0, flags & 1 != 0)?;
        let (dst, name) =
            self.mount_endpoint::<U, R>(fs, to, target, flags & 0x40 != 0, flags & 0x10 != 0)?;
        self.relocate(fs, src, dst, name)
    }
}

const EMPTY_PATH: usize = 0x1000;
const NOFOLLOW: usize = 0x100;
const NO_AUTOMOUNT: usize = 0x800;

impl FileState {
    pub(in super::super) fn open_tree<U: User, R: ReadAt>(
        &mut self,
        fs: &mut Ext4<'_, R>,
        fd: usize,
        path: usize,
        flags: usize,
    ) -> Result<usize> {
        const CLONE: usize = 1;
        if flags & !(CLONE | O_CLOEXEC | EMPTY_PATH | NOFOLLOW | NO_AUTOMOUNT) != 0 {
            return Err(EINVAL);
        }
        let (src, name) = self.mount_endpoint::<U, R>(
            fs,
            fd,
            path,
            flags & EMPTY_PATH != 0,
            flags & NOFOLLOW == 0,
        )?;
        if src.mount == 0 || src.mount == super::super::fs_context::ANON_MOUNT {
            return Err(-95);
        }
        let cloexec = flags & O_CLOEXEC != 0;
        if flags & CLONE == 0 {
            return self.path_descriptor::<U>(src.path(), name, cloexec);
        }
        // VFAT requires a live block device to flush at final release.
        if super::fat::contains(src.inode)
            || super::procfs::is_proc(src.inode)
            || !(src.is_directory() || src.is_file())
        {
            return Err(-95);
        }
        let instance = self.clone_instance(src, name, DETACHED, OpenName::EMPTY)?;
        self.detached_descriptor::<U>(instance, cloexec)
    }
}

struct AttributeChange {
    clear: usize,
    set: usize,
    private: bool,
}

impl AttributeChange {
    fn read<U: User>(ptr: usize, size: usize) -> Result<Self> {
        const IDMAP: u64 = 1 << 20;
        if size < 32 {
            return Err(EINVAL);
        }
        if size > 4096 {
            return Err(super::super::E2BIG);
        }
        if ptr == 0 || ptr.checked_add(size).is_none() {
            return Err(EFAULT);
        }
        let mut bytes = [0; 32];
        U::load(ptr, &mut bytes)?;
        let [set, clear, propagation, _userns_fd] = core::array::from_fn(|i| {
            u64::from_le_bytes(bytes[i * 8..i * 8 + 8].try_into().unwrap())
        });
        for off in (32..size).step_by(32) {
            let tail = &mut bytes[..(size - off).min(32)];
            U::load(ptr + off, tail)?;
            if tail.iter().any(|&b| b != 0) {
                return Err(super::super::E2BIG);
            }
        }
        if (set | clear) & IDMAP != 0 {
            return Err(-95);
        }
        if (set | clear) & !ATTR_MASK != 0 {
            return Err(EINVAL);
        }
        if propagation != 0 && propagation != super::MS_PRIVATE as u64 {
            return Err(if matches!(propagation, 0x20000 | 0x80000 | 0x100000) {
                -95
            } else {
                EINVAL
            });
        }
        // Atime is a field. RELATIME is encoded as zero, so changing it
        // requires clearing the entire field before applying the new value.
        let time_mask = MS_NOATIME | MS_RELATIME | MS_STRICTATIME;
        let mut remove = mount_bits(clear & !ATIME)? & !time_mask;
        let mut insert = mount_bits(set)?;
        if (set | clear) & ATIME != 0 {
            if clear & ATIME != ATIME {
                return Err(EINVAL);
            }
            remove |= time_mask;
        } else {
            insert &= !time_mask;
        }
        Ok(Self {
            clear: remove,
            set: insert,
            private: propagation != 0,
        })
    }
}

impl FileState {
    pub(in super::super) fn mount_setattr<U: User, R: ReadAt>(
        &mut self,
        fs: &mut Ext4<'_, R>,
        args: [usize; 6],
    ) -> Result<usize> {
        const RECURSIVE: usize = 0x8000;
        let [fd, ptr, flags, attr, size, _] = args;
        let flags = flags as u32 as usize;
        if flags & !(EMPTY_PATH | NOFOLLOW | NO_AUTOMOUNT | RECURSIVE) != 0 {
            return Err(EINVAL);
        }
        let change = AttributeChange::read::<U>(attr, size)?;
        let (node, _) = self.mount_endpoint::<U, R>(
            fs,
            fd,
            ptr,
            flags & EMPTY_PATH != 0,
            flags & NOFOLLOW == 0,
        )?;
        if self.instance_at_root(node.path()).is_none() {
            if node.path() == super::super::ROOT_PATH || node.inode == super::procfs::ROOT {
                if change.set | change.clear != 0 {
                    return Err(-95);
                }
                return self.set_private(node.path(), flags & RECURSIVE != 0);
            }
            return Err(EINVAL);
        }
        let applies =
            |id| id == node.mount || flags & RECURSIVE != 0 && self.in_subtree(id, node.mount);
        let mut updates = alloc::vec::Vec::new();
        for (index, m) in self
            .instances
            .iter()
            .enumerate()
            .filter(|(_, m)| applies(m.id))
        {
            let flags = (m.flags & !change.clear) | change.set;
            self.validate_mount_flags(m, flags)?;
            updates.try_reserve(1).map_err(|_| ENOMEM)?;
            updates.push((index, flags));
        }
        for (index, flags) in updates {
            self.instances[index].flags = flags;
            if change.private {
                self.instances[index].propagation = Propagation::Private;
            }
        }
        Ok(0)
    }
}
