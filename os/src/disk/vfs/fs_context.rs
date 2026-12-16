// SPDX-License-Identifier: GPL-3.0-only
//! Contexts are owned by open descriptions, never by a process fd number.
use super::{
    EBUSY, EFAULT, EINVAL, ENODEV, ENOMEM, Ext4, FileState, Metadata, O_CLOEXEC, Object, ReadAt,
    Result, User, ext2, fat,
};

// Internal anon_inodefs, outside the namespace mount list.
pub(super) const ANON_MOUNT: u32 = 3;

#[derive(Clone, Copy, PartialEq, Eq)]
enum FsKind {
    Tmpfs,
    Vfat,
    Ext2,
    Reconfigure,
}

pub(super) struct FsContext {
    slot: usize,
    kind: FsKind,
    options: TmpfsOptions,
    source: Option<alloc::vec::Vec<u8>>,
    read_only: Option<bool>,
    user_xattr: bool,
    phase: Phase,
}

#[derive(Clone, Copy)]
enum Phase {
    Configuring,
    Created(u32),
    Mounted,
    Reconfiguring(u32),
}

#[derive(Clone, Copy)]
pub(super) struct TmpfsOptions {
    pub(super) mode: u16,
    pub(super) uid: u32,
    pub(super) gid: u32,
    pub(super) max_blocks: Option<usize>,
}

impl Default for TmpfsOptions {
    fn default() -> Self {
        Self {
            mode: 0o1777,
            uid: 0,
            gid: 0,
            max_blocks: None,
        }
    }
}

impl TmpfsOptions {
    pub(super) fn set(&mut self, key: &str, value: &str) -> Result<()> {
        let id = || {
            value
                .parse::<u32>()
                .ok()
                .filter(|id| *id != u32::MAX)
                .ok_or(EINVAL)
        };
        match key {
            "mode" => {
                self.mode = u16::from_str_radix(value, 8)
                    .ok()
                    .filter(|v| *v <= 0o7777)
                    .ok_or(EINVAL)?
            }
            "uid" => self.uid = id()?,
            "gid" => self.gid = id()?,
            "size" => self.max_blocks = super::mount::parse_tmpfs_size(value)?,
            _ => return Err(EINVAL),
        }
        Ok(())
    }
}

pub(super) fn metadata(slot: usize) -> Metadata {
    Metadata {
        inode: super::overlay::FIRST_INODE - 1 - slot as u32,
        mode: 0o600,
        size: 0,
        uid: 0,
        gid: 0,
        rdev: 0,
        links: 1,
        blocks: 0,
        atime: (0, 0),
        mtime: (0, 0),
        ctime: (0, 0),
    }
}

impl FileState {
    pub(super) fn fsopen<U: User>(&mut self, name: usize, flags: u32) -> Result<usize> {
        if flags & !1 != 0 {
            return Err(EINVAL);
        }
        if name == 0 {
            return Err(EFAULT);
        }
        let kind = match U::path(name, &mut [0; 256])? {
            "tmpfs" => FsKind::Tmpfs,
            "vfat" => FsKind::Vfat,
            "ext2" => FsKind::Ext2,
            _ => return Err(ENODEV),
        };
        self.contexts.try_reserve(1).map_err(|_| ENOMEM)?;
        let fd = self.next_open_fd::<U>()?;
        let slot = self.install(
            fd,
            Object::FsContext,
            2 | if flags == 1 { O_CLOEXEC } else { 0 },
        );
        self.files[slot].as_mut().unwrap().mount = ANON_MOUNT;
        self.contexts.push(FsContext {
            slot,
            kind,
            options: TmpfsOptions::default(),
            source: None,
            read_only: None,
            user_xattr: true,
            phase: Phase::Configuring,
        });
        Ok(fd)
    }

    pub(super) fn fspick<U: User, R: ReadAt>(
        &mut self,
        fs: &mut Ext4<'_, R>,
        dirfd: usize,
        path: usize,
        flags: u32,
    ) -> Result<usize> {
        const FSPICK_CLOEXEC: u32 = 1;
        const FSPICK_SYMLINK_NOFOLLOW: u32 = 2;
        const FSPICK_NO_AUTOMOUNT: u32 = 4;
        const FSPICK_EMPTY_PATH: u32 = 8;
        if flags
            & !(FSPICK_CLOEXEC | FSPICK_SYMLINK_NOFOLLOW | FSPICK_NO_AUTOMOUNT | FSPICK_EMPTY_PATH)
            != 0
        {
            return Err(EINVAL);
        }
        let (node, _) = self.mount_endpoint::<U, R>(
            fs,
            dirfd,
            path,
            flags & FSPICK_EMPTY_PATH != 0,
            flags & FSPICK_SYMLINK_NOFOLLOW == 0,
        )?;
        self.contexts.try_reserve(1).map_err(|_| ENOMEM)?;
        let fd = self.next_open_fd::<U>()?;
        let slot = self.install(
            fd,
            Object::FsContext,
            2 | if flags & FSPICK_CLOEXEC != 0 {
                O_CLOEXEC
            } else {
                0
            },
        );
        self.files[slot].as_mut().unwrap().mount = ANON_MOUNT;
        self.contexts.push(FsContext {
            slot,
            kind: FsKind::Reconfigure,
            options: TmpfsOptions::default(),
            source: None,
            read_only: None,
            user_xattr: true,
            phase: Phase::Reconfiguring(node.mount),
        });
        Ok(fd)
    }

    pub(super) fn close_context(&mut self, slot: usize) {
        let Some(index) = self.contexts.iter().position(|ctx| ctx.slot == slot) else {
            return;
        };
        if let Phase::Created(root) = self.contexts.swap_remove(index).phase {
            if root == fat::FIRST {
                let mounted_dev = self.blocks.mounted;
                if let Ok(mut disk) = self.fat_media() {
                    let _ = self.mount.borrow_mut().flush(&mut disk);
                }
                self.mount.borrow_mut().clear();
                self.blocks.mounted = None;
                if let Some(dev) = mounted_dev {
                    self.maybe_autoclear_loop(dev);
                }
            } else if root == ext2::ROOT {
                let mounted_dev = self.blocks.ext2_mounted;
                if let Ok(mut disk) = self.ext2_media() {
                    let _ = self.ext2_mount.borrow().sync(&mut disk, None);
                }
                self.ext2_mount.get_mut().reset();
                self.blocks.ext2_mounted = None;
                if let Some(dev) = mounted_dev {
                    self.maybe_autoclear_loop(dev);
                }
            } else {
                self.ram.borrow_mut().remove_mount(root);
                self.tmpfs.retain(|m| m.root != root);
            }
        }
    }
}

impl FileState {
    fn context_index(&self, fd: usize) -> Result<usize> {
        let (slot, file) = self.open_file(fd)?;
        if file.flags & super::O_PATH != 0 {
            return Err(super::EBADF);
        }
        if !matches!(file.object, Object::FsContext) {
            return Err(EINVAL);
        }
        self.contexts
            .iter()
            .position(|ctx| ctx.slot == slot)
            .ok_or(super::EBADF)
    }

    #[inline(never)]
    pub(super) fn fsconfig<U: User, R: ReadAt>(
        &mut self,
        fs: &mut Ext4<'_, R>,
        fd: usize,
        cmd: u32,
        key: usize,
        value: usize,
        aux: i32,
    ) -> Result<usize> {
        if (fd as i32) < 0 {
            return Err(EINVAL);
        }
        let valid = match cmd {
            0 => key != 0 && value == 0 && aux == 0,
            1 => key != 0 && value != 0 && aux == 0,
            2 => key != 0 && value != 0 && (1..=1_048_576).contains(&aux),
            3 | 4 => key != 0 && value != 0 && (aux >= 0 || aux == -100),
            5 => key != 0 && value == 0 && aux >= 0,
            6..=8 => key == 0 && value == 0 && aux == 0,
            _ => return Err(-95),
        };
        if !valid {
            return Err(EINVAL);
        }
        let index = self.context_index(fd)?;
        let phase = self.contexts[index].phase;
        let kind = self.contexts[index].kind;
        if cmd == 7 {
            let Phase::Reconfiguring(mount_id) = phase else {
                return Err(-95);
            };
            let ro = self.contexts[index].read_only;
            if let Some(ro) = ro {
                self.reconfigure_mount_ro(mount_id, ro)?;
            }
            return Ok(0);
        }
        if !matches!(phase, Phase::Configuring | Phase::Reconfiguring(_)) {
            return Err(EBUSY);
        }
        if cmd == 6 || cmd == 8 {
            if !matches!(phase, Phase::Configuring) {
                return Err(EBUSY);
            }
            let mut source = self.contexts[index].source.take();
            let ro = self.contexts[index].read_only.unwrap_or(false);
            let options = self.contexts[index].options;
            let user_xattr = self.contexts[index].user_xattr;
            let created = match kind {
                FsKind::Tmpfs => self.create_tmpfs::<U>(0, ro, options, &mut source),
                FsKind::Vfat => {
                    let src_bytes = source.as_deref().ok_or(EINVAL)?;
                    let src_str = core::str::from_utf8(src_bytes).map_err(|_| EINVAL)?;
                    self.attach_vfat_detached(fs, src_str, ro)
                }
                FsKind::Ext2 => {
                    let src_bytes = source.as_deref().ok_or(EINVAL)?;
                    let src_str = core::str::from_utf8(src_bytes).map_err(|_| EINVAL)?;
                    self.attach_ext2_detached(fs, src_str, ro, user_xattr)
                }
                FsKind::Reconfigure => Err(EINVAL),
            };
            self.contexts[index].source = source;
            self.contexts[index].phase = Phase::Created(created?);
            return Ok(0);
        }
        let mut name = [0; 256];
        let key = U::path(key, &mut name)?;
        if key.is_empty() || key.len() >= 256 {
            return Err(EINVAL);
        }
        if (cmd == 3 || cmd == 4) && aux >= 0 {
            self.open_file(aux as usize)?;
        }
        let ctx = &mut self.contexts[index];
        match cmd {
            0 => match key {
                "ro" => ctx.read_only = Some(true),
                "rw" => ctx.read_only = Some(false),
                "user_xattr" if kind == FsKind::Ext2 => ctx.user_xattr = true,
                "nouser_xattr" if kind == FsKind::Ext2 => ctx.user_xattr = false,
                "sync" | "dirsync" | "noatime" | "nodiratime" | "relatime" | "strictatime" => {}
                _ => return Err(EINVAL),
            },
            1 => {
                let mut buffer = [0; 256];
                let val = U::path(value, &mut buffer)?;
                if val.is_empty() || val.len() >= 256 {
                    return Err(EINVAL);
                }
                if key == "source" {
                    if ctx.source.is_some() {
                        return Err(EINVAL);
                    }
                    let mut source = alloc::vec::Vec::new();
                    source.try_reserve_exact(val.len()).map_err(|_| ENOMEM)?;
                    source.extend_from_slice(val.as_bytes());
                    ctx.source = Some(source);
                } else if key == "sync" && matches!(val, "true" | "false") {
                    // Generic VFS boolean sync parameter accepted during reconfigure/create.
                } else if matches!(kind, FsKind::Vfat | FsKind::Ext2) {
                    return Err(EINVAL);
                } else {
                    ctx.options.set(key, val)?;
                }
            }
            5 => {
                self.open_file(aux as usize)?;
                return Err(-95); // EOPNOTSUPP
            }
            // No supported parameter accepts a binary blob.
            2 => {
                if !U::check(value, aux as usize, false) {
                    return Err(EFAULT);
                }
                return Err(EINVAL);
            }
            3 | 4 => {
                let mut path = [0; super::MAX_PATH];
                let val = U::path(value, &mut path)?;
                if val.is_empty() && cmd == 3 {
                    return Err(super::ENOENT);
                }
                if key == "source" && matches!(kind, FsKind::Vfat | FsKind::Ext2) && !val.is_empty()
                {
                    if ctx.source.is_some() {
                        return Err(EINVAL);
                    }
                    let mut source = alloc::vec::Vec::new();
                    source.try_reserve_exact(val.len()).map_err(|_| ENOMEM)?;
                    source.extend_from_slice(val.as_bytes());
                    ctx.source = Some(source);
                    return Ok(0);
                }
                return Err(-95); // EOPNOTSUPP
            }
            _ => return Err(-95),
        }
        Ok(0)
    }
}

impl FileState {
    pub(super) fn fsmount<U: User>(&mut self, fd: usize, flags: u32, attrs: u32) -> Result<usize> {
        if flags & !1 != 0 {
            return Err(EINVAL);
        }
        let attrs = super::mount::mount_bits(u64::from(attrs))?;
        let index = self.context_index(fd)?;
        let Phase::Created(root) = self.contexts[index].phase else {
            return Err(EINVAL);
        };
        let mount_fd = self.tmpfs_descriptor::<U>(root, flags == 1, attrs)?;
        self.contexts[index].phase = Phase::Mounted;
        Ok(mount_fd)
    }
}
