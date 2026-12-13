// SPDX-License-Identifier: GPL-3.0-only
//! Contexts are owned by open descriptions, never by a process fd number.
use super::{EFAULT, EINVAL, ENODEV, ENOMEM, FileState, Metadata, O_CLOEXEC, Object, Result, User};

// Internal anon_inodefs, outside the namespace mount list.
pub(super) const ANON_MOUNT: u32 = 3;

pub(super) struct FsContext {
    slot: usize,
    options: TmpfsOptions,
    source: Option<alloc::vec::Vec<u8>>,
    read_only: bool,
    phase: Phase,
}

#[derive(Clone, Copy)]
enum Phase {
    Configuring,
    Created(u32),
    Mounted,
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
        if U::path(name, &mut [0; 256])? != "tmpfs" {
            return Err(ENODEV);
        }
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
            options: TmpfsOptions::default(),
            source: None,
            read_only: false,
            phase: Phase::Configuring,
        });
        Ok(fd)
    }

    pub(super) fn close_context(&mut self, slot: usize) {
        let Some(index) = self.contexts.iter().position(|ctx| ctx.slot == slot) else {
            return;
        };
        if let Phase::Created(root) = self.contexts.swap_remove(index).phase {
            self.ram.borrow_mut().remove_mount(root);
            self.tmpfs.retain(|m| m.root != root);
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
    pub(super) fn fsconfig<U: User>(
        &mut self,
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
        let ctx = &mut self.contexts[index];
        if !matches!(ctx.phase, Phase::Configuring) {
            return Err(super::EBUSY);
        }
        if cmd == 6 || cmd == 8 {
            let mut source = ctx.source.take();
            let (ro, options) = (ctx.read_only, ctx.options);
            let created = self.create_tmpfs::<U>(0, ro, options, &mut source);
            self.contexts[index].source = source;
            self.contexts[index].phase = Phase::Created(created?);
            return Ok(0);
        }
        if cmd == 7 {
            return Err(-95);
        }
        let mut name = [0; 256];
        let key = U::path(key, &mut name)?;
        if key.is_empty() || key.len() >= 256 {
            return Err(EINVAL);
        }
        match cmd {
            0 => {
                ctx.read_only = match key {
                    "ro" => true,
                    "rw" => false,
                    _ => return Err(EINVAL),
                }
            }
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
                } else {
                    ctx.options.set(key, val)?;
                }
            }
            5 => {
                self.open_file(aux as usize)?;
                return Err(EINVAL);
            }
            // No tmpfs parameter accepts a binary blob, path or descriptor.
            2 => {
                if !U::check(value, aux as usize, false) {
                    return Err(EFAULT);
                }
                return Err(EINVAL);
            }
            3 | 4 => {
                let mut path = [0; super::MAX_PATH];
                if U::path(value, &mut path)?.is_empty() && cmd == 3 {
                    return Err(super::ENOENT);
                }
                return Err(EINVAL);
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
