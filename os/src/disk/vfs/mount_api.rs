// SPDX-License-Identifier: GPL-3.0-only
//! Linux mount descriptors share the normal O_PATH open description.
use super::super::{
    EINVAL, ENOMEM, FileState, O_CLOEXEC, O_PATH, Object, OpenName, PathRef, Result, User,
};
use super::{Instance, Propagation};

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
        0 => 1 << 21,
        0x10 => 1024,
        0x20 => 1 << 24,
        _ => return Err(EINVAL),
    };
    if attrs & 0x80 != 0 {
        flags |= 2048;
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
