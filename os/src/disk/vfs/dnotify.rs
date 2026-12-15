// SPDX-License-Identifier: GPL-3.0-only
//! Linux Dnotify directory change notification (`fcntl(fd, F_NOTIFY, mask)`).
use super::{EBADF, EINVAL, ENOTDIR, Ext4, FileState, O_PATH, Object, ReadAt, Result, lease};
use alloc::vec::Vec;

const ENOMEM: isize = -12;

pub(super) const F_NOTIFY: usize = 1026;

pub(super) const DN_ACCESS: u32 = 0x0000_0001;
pub(super) const DN_MODIFY: u32 = 0x0000_0002;
pub(super) const DN_CREATE: u32 = 0x0000_0004;
pub(super) const DN_DELETE: u32 = 0x0000_0008;
pub(super) const DN_RENAME: u32 = 0x0000_0010;
pub(super) const DN_ATTRIB: u32 = 0x0000_0020;
pub(super) const DN_MULTISHOT: u32 = 0x8000_0000;

const ALL_DN_EVENTS: u32 = DN_ACCESS | DN_MODIFY | DN_CREATE | DN_DELETE | DN_RENAME | DN_ATTRIB;
const VALID_DN_MASK: u32 = ALL_DN_EVENTS | DN_MULTISHOT;

struct DnotifyWatch {
    inode: u32,
    slot: usize,
    table: usize,
    fd: usize,
    owner_pid: usize,
    mask: u32,
}

pub(super) struct Dnotifies {
    watches: Vec<DnotifyWatch>,
}

impl Dnotifies {
    pub(super) const fn new() -> Self {
        Self {
            watches: Vec::new(),
        }
    }

    pub(super) fn reset(&mut self) {
        self.watches.clear();
    }

    pub(super) fn has_watches(&self) -> bool {
        !self.watches.is_empty()
    }

    pub(super) fn remove_table_slot(&mut self, table: usize, slot: usize) {
        self.watches
            .retain(|w| !(w.table == table && w.slot == slot));
    }

    pub(super) fn remove_slot(&mut self, slot: usize) {
        self.watches.retain(|w| w.slot != slot);
    }

    pub(super) fn remove_table(&mut self, table: usize) {
        self.watches.retain(|w| w.table != table);
    }

    pub(super) fn remove_inode(&mut self, inode: u32) {
        self.watches.retain(|w| w.inode != inode);
    }
}

impl FileState {
    pub(super) fn fcntl_notify<R: ReadAt>(
        &mut self,
        fs: &mut Ext4<'_, R>,
        fd: usize,
        arg: usize,
    ) -> Result<usize> {
        let (slot, file) = self.open_file(fd)?;
        if file.flags & O_PATH != 0 {
            return Err(EBADF);
        }
        let Object::Node(inode) = file.object else {
            return Err(ENOTDIR);
        };
        if file.device.is_some() || !self.metadata(fs, inode)?.is_directory() {
            return Err(ENOTDIR);
        }
        let raw = arg as u32;
        if (arg != raw as usize && arg as i64 != i64::from(raw as i32)) || raw & !VALID_DN_MASK != 0
        {
            return Err(EINVAL);
        }
        let table = self.table_id();
        if raw & ALL_DN_EVENTS == 0 {
            self.dnotifies.remove_table_slot(table, slot);
            return Ok(0);
        }
        let owner_pid = self.processes[self.active].pid;
        if let Some(open) = self.files[slot].as_mut()
            && open.async_owner.pid == 0
            && owner_pid != 0
        {
            open.async_owner = lease::AsyncOwner {
                kind: 1, // F_OWNER_PID
                pid: owner_pid as i32,
            };
        }
        if let Some(existing) = self
            .dnotifies
            .watches
            .iter_mut()
            .find(|w| w.table == table && w.slot == slot)
        {
            existing.mask |= raw;
            existing.fd = fd;
            existing.owner_pid = owner_pid;
            return Ok(0);
        }
        self.dnotifies.watches.try_reserve(1).map_err(|_| ENOMEM)?;
        self.dnotifies.watches.push(DnotifyWatch {
            inode,
            slot,
            table,
            fd,
            owner_pid,
            mask: raw,
        });
        Ok(0)
    }

    pub(super) fn dnotify_emit(&mut self, dir_inode: u32, dn_mask: u32) {
        if !self.dnotifies.has_watches() || dir_inode == 0 || dn_mask == 0 {
            return;
        }
        let mut idx = 0;
        while idx < self.dnotifies.watches.len() {
            let watch = &self.dnotifies.watches[idx];
            if watch.inode != dir_inode {
                idx += 1;
                continue;
            }
            let valid = self
                .tables
                .get(watch.table)
                .and_then(|t| t.entries.get(watch.fd))
                .is_some_and(|entry| entry.slot() == watch.slot)
                && self.files[watch.slot].is_some();
            if !valid {
                self.dnotifies.watches.swap_remove(idx);
                continue;
            }
            if watch.mask & dn_mask == 0 {
                idx += 1;
                continue;
            }
            let file = self.files[watch.slot].expect("live dnotify slot");
            let target = lease::owner_target(file.async_owner, watch.owner_pid);
            let signo = if file.async_sig != 0 {
                file.async_sig as usize
            } else {
                lease::SIGIO
            };
            let fd = watch.fd as i32;
            let multishot = watch.mask & DN_MULTISHOT != 0;
            if let Some(target) = target {
                self.leases.push_signal_with_fd(target, signo, Some(fd));
            }
            if multishot {
                idx += 1;
            } else {
                self.dnotifies.watches.swap_remove(idx);
            }
        }
    }

    pub(super) fn dnotify_rename(&mut self, old_parent: u32, new_parent: u32) {
        if !self.dnotifies.has_watches() {
            return;
        }
        if old_parent == new_parent {
            self.dnotify_emit(old_parent, DN_RENAME);
        } else {
            self.dnotify_emit(old_parent, DN_DELETE);
            self.dnotify_emit(new_parent, DN_CREATE);
        }
    }
}
