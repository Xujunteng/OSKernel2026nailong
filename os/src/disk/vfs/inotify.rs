// SPDX-License-Identifier: GPL-3.0-only
//! Linux inotify descriptors (inotify_init1, inotify_add_watch, inotify_rm_watch).
use super::pipe::{IoError, IoResult};
use super::{
    AT_FDCWD, EAGAIN, EEXIST, EINVAL, ENFILE, ENOTDIR, Ext4, FileState, MAX_PATH, Metadata,
    O_CLOEXEC, O_NONBLOCK, Object, POLLIN, POLLRDNORM, ReadAt, Result, User,
};
use alloc::collections::VecDeque;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicUsize, Ordering};

const SLOTS: usize = 32;
pub(super) const FIRST_INODE: u32 = super::timerfd::FIRST_INODE - SLOTS as u32;

pub(super) const IN_ACCESS: u32 = 0x0000_0001;
pub(super) const IN_MODIFY: u32 = 0x0000_0002;
pub(super) const IN_ATTRIB: u32 = 0x0000_0004;
pub(super) const IN_CLOSE_WRITE: u32 = 0x0000_0008;
pub(super) const IN_CLOSE_NOWRITE: u32 = 0x0000_0010;
pub(super) const IN_OPEN: u32 = 0x0000_0020;
pub(super) const IN_MOVED_FROM: u32 = 0x0000_0040;
pub(super) const IN_MOVED_TO: u32 = 0x0000_0080;
pub(super) const IN_CREATE: u32 = 0x0000_0100;
pub(super) const IN_DELETE: u32 = 0x0000_0200;
pub(super) const IN_DELETE_SELF: u32 = 0x0000_0400;
pub(super) const IN_MOVE_SELF: u32 = 0x0000_0800;
const IN_ALL_EVENTS: u32 = 0x0000_0fff;

pub(super) const IN_UNMOUNT: u32 = 0x0000_2000;
const IN_Q_OVERFLOW: u32 = 0x0000_4000;
const IN_IGNORED: u32 = 0x0000_8000;

const IN_ONLYDIR: u32 = 0x0100_0000;
const IN_DONT_FOLLOW: u32 = 0x0200_0000;
const IN_EXCL_UNLINK: u32 = 0x0400_0000;
const IN_MASK_CREATE: u32 = 0x1000_0000;
const IN_MASK_ADD: u32 = 0x2000_0000;
const IN_ISDIR: u32 = 0x4000_0000;
const IN_ONESHOT: u32 = 0x8000_0000;

const SELF_ONLY_EVENTS: u32 = IN_DELETE_SELF | IN_MOVE_SELF;
const PARENT_ONLY_EVENTS: u32 = IN_CREATE | IN_DELETE | IN_MOVED_FROM | IN_MOVED_TO;
const WATCH_KEEP_BITS: u32 = IN_ALL_EVENTS | IN_EXCL_UNLINK | IN_ONESHOT;

const DEFAULT_MAX_QUEUED_EVENTS: usize = 1024;
const DEFAULT_MAX_USER_INSTANCES: usize = SLOTS;
const DEFAULT_MAX_USER_WATCHES: usize = 8192;

static MAX_QUEUED_EVENTS: AtomicUsize = AtomicUsize::new(DEFAULT_MAX_QUEUED_EVENTS);
static MAX_USER_INSTANCES: AtomicUsize = AtomicUsize::new(DEFAULT_MAX_USER_INSTANCES);
static MAX_USER_WATCHES: AtomicUsize = AtomicUsize::new(DEFAULT_MAX_USER_WATCHES);

pub(super) fn reset_sysctls() {
    MAX_QUEUED_EVENTS.store(DEFAULT_MAX_QUEUED_EVENTS, Ordering::Relaxed);
    MAX_USER_INSTANCES.store(DEFAULT_MAX_USER_INSTANCES, Ordering::Relaxed);
    MAX_USER_WATCHES.store(DEFAULT_MAX_USER_WATCHES, Ordering::Relaxed);
}

pub(super) fn max_queued_events() -> usize {
    MAX_QUEUED_EVENTS.load(Ordering::Relaxed)
}

pub(super) fn set_max_queued_events(value: usize) {
    MAX_QUEUED_EVENTS.store(value.clamp(1, 16384), Ordering::Relaxed);
}

pub(super) fn max_user_instances() -> usize {
    MAX_USER_INSTANCES.load(Ordering::Relaxed)
}

pub(super) fn set_max_user_instances(value: usize) {
    MAX_USER_INSTANCES.store(value.clamp(1, SLOTS), Ordering::Relaxed);
}

pub(super) fn max_user_watches() -> usize {
    MAX_USER_WATCHES.load(Ordering::Relaxed)
}

pub(super) fn set_max_user_watches(value: usize) {
    MAX_USER_WATCHES.store(value.clamp(1, 65536), Ordering::Relaxed);
}

#[derive(Clone, Copy)]
pub(super) struct Watch {
    pub(super) wd: i32,
    filesystem: u32,
    pub(super) inode: u32,
    pub(super) mask: u32,
}

#[derive(Clone, PartialEq, Eq)]
struct Event {
    wd: i32,
    mask: u32,
    cookie: u32,
    name: Vec<u8>,
}

impl Event {
    fn padded_name_len(&self) -> usize {
        if self.name.is_empty() {
            0
        } else {
            (self.name.len() + 1).next_multiple_of(16)
        }
    }

    fn encoded_len(&self) -> usize {
        16 + self.padded_name_len()
    }
}

struct Instance {
    read_epoch: u64,
    used: bool,
    next_wd: i32,
    watches: Vec<Watch>,
    queue: VecDeque<Event>,
}

impl Instance {
    const EMPTY: Self = Self {
        used: false,
        next_wd: 1,
        read_epoch: 0,
        watches: Vec::new(),
        queue: VecDeque::new(),
    };

    // 仅合并队尾相邻的同一事件。跨越其他事件去重会抹去中间状态变化，
    // 溢出记录还需要自己的处理，提醒读取者队列已无法完整还原目录变化。
    fn push_event(&mut self, event: Event) -> bool {
        if event.mask != IN_Q_OVERFLOW && self.queue.back().is_some_and(|back| *back == event) {
            return false;
        }
        let limit = max_queued_events();
        if self.queue.len() >= limit {
            if self
                .queue
                .back()
                .is_none_or(|back| back.mask != IN_Q_OVERFLOW)
            {
                let _ = self.queue.try_reserve(1);
                self.read_epoch = self.read_epoch.wrapping_add(1);
                self.queue.push_back(Event {
                    wd: -1,
                    mask: IN_Q_OVERFLOW,
                    cookie: 0,
                    name: Vec::new(),
                });
                return true;
            }
            return false;
        }
        if self.queue.try_reserve(1).is_err() {
            return false;
        }
        self.read_epoch = self.read_epoch.wrapping_add(1);
        self.queue.push_back(event);
        true
    }
}

pub(super) struct Inotifies {
    slots: [Instance; SLOTS],
    watch_count: usize,
    next_cookie: u32,
}

impl Inotifies {
    pub(super) const fn new() -> Self {
        Self {
            slots: [const { Instance::EMPTY }; SLOTS],
            watch_count: 0,
            next_cookie: 1,
        }
    }

    pub(super) fn reset(&mut self) {
        for slot in &mut self.slots {
            *slot = Instance::EMPTY;
        }
        self.watch_count = 0;
        self.next_cookie = 1;
        reset_sysctls();
    }

    pub(super) fn has_watches(&self) -> bool {
        self.watch_count != 0
    }

    pub(super) fn watches_inode(&self, inode: u32) -> bool {
        if self.watch_count == 0 {
            return false;
        }
        self.slots
            .iter()
            .any(|inst| inst.used && inst.watches.iter().any(|w| w.inode == inode))
    }

    pub(super) fn next_cookie(&mut self) -> u32 {
        let cookie = self.next_cookie;
        self.next_cookie = self.next_cookie.wrapping_add(1).max(1);
        cookie
    }

    pub(super) fn open(&mut self) -> Result<usize> {
        let active = self.slots.iter().filter(|s| s.used).count();
        if active >= max_user_instances() {
            return Err(super::EMFILE);
        }
        let index = self
            .slots
            .iter()
            .position(|slot| !slot.used)
            .ok_or(ENFILE)?;
        self.slots[index].used = true;
        self.slots[index].next_wd = 1;
        self.slots[index].watches.clear();
        self.slots[index].queue.clear();
        Ok(index)
    }

    pub(super) fn close(&mut self, index: usize) {
        self.watch_count = self
            .watch_count
            .saturating_sub(self.slots[index].watches.len());
        self.slots[index] = Instance::EMPTY;
    }

    pub(super) fn read_epoch(&self, index: usize) -> u64 {
        self.slots[index].read_epoch
    }

    pub(super) fn events(&self, index: usize) -> (u16, u16) {
        if self.slots[index].queue.is_empty() {
            (0, 0)
        } else {
            (POLLIN | POLLRDNORM, 0)
        }
    }

    pub(super) fn queued_bytes(&self, index: usize) -> usize {
        self.slots[index].queue.iter().map(Event::encoded_len).sum()
    }

    pub(super) fn watches(&self, index: usize) -> &[Watch] {
        &self.slots[index].watches
    }

    pub(super) fn metadata(index: usize) -> Metadata {
        Metadata {
            inode: FIRST_INODE + index as u32,
            mode: 0o000600,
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

    #[allow(clippy::too_many_arguments)]
    fn emit_to_inode(
        &mut self,
        target_inode: u32,
        mask: u32,
        cookie: u32,
        name: Option<&[u8]>,
        is_dir: bool,
        unlinked_child: bool,
    ) -> bool {
        if self.watch_count == 0 {
            return false;
        }
        let mut emitted = false;
        for inst in &mut self.slots {
            if !inst.used {
                continue;
            }
            let Some(pos) = inst.watches.iter().position(|w| w.inode == target_inode) else {
                continue;
            };
            let watch = inst.watches[pos];
            if unlinked_child && watch.mask & IN_EXCL_UNLINK != 0 {
                continue;
            }
            if watch.mask & mask == 0 {
                continue;
            }
            let mut name_vec = Vec::new();
            if let Some(bytes) = name
                && !bytes.is_empty()
                && name_vec.try_reserve_exact(bytes.len()).is_ok()
            {
                name_vec.extend_from_slice(bytes);
            }
            let out_mask = mask | if is_dir { IN_ISDIR } else { 0 };
            emitted |= inst.push_event(Event {
                wd: watch.wd,
                mask: out_mask,
                cookie,
                name: name_vec,
            });
            if watch.mask & IN_ONESHOT != 0 {
                inst.watches.remove(pos);
                self.watch_count -= 1;
                emitted |= inst.push_event(Event {
                    wd: watch.wd,
                    mask: IN_IGNORED,
                    cookie: 0,
                    name: Vec::new(),
                });
            }
        }
        emitted
    }

    fn ignore_inode(&mut self, target_inode: u32, extra_mask: u32) -> bool {
        if self.watch_count == 0 {
            return false;
        }
        let mut emitted = false;
        for inst in &mut self.slots {
            if !inst.used {
                continue;
            }
            let Some(pos) = inst.watches.iter().position(|w| w.inode == target_inode) else {
                continue;
            };
            let watch = inst.watches.remove(pos);
            self.watch_count -= 1;
            if extra_mask != 0 && (watch.mask & extra_mask != 0) {
                emitted |= inst.push_event(Event {
                    wd: watch.wd,
                    mask: extra_mask,
                    cookie: 0,
                    name: Vec::new(),
                });
            }
            emitted |= inst.push_event(Event {
                wd: watch.wd,
                mask: IN_IGNORED,
                cookie: 0,
                name: Vec::new(),
            });
        }
        emitted
    }
}

impl FileState {
    pub(super) fn inotify_init1<U: User>(&mut self, flags: usize) -> Result<usize> {
        let known = O_NONBLOCK | O_CLOEXEC;
        if flags & !known != 0 {
            return Err(EINVAL);
        }
        let fd = self.next_open_fd::<U>()?;
        let index = self.inotifies.open()?;
        self.install(fd, Object::Inotify(index), 2 | flags);
        Ok(fd)
    }

    pub(super) fn inotify_add_watch<U: User, R: ReadAt>(
        &mut self,
        fs: &mut Ext4<'_, R>,
        fd: usize,
        path_ptr: usize,
        mask: u32,
    ) -> Result<usize> {
        let (_, file) = self.open_file(fd as i32 as isize as usize)?;
        let Object::Inotify(index) = file.object else {
            return Err(EINVAL);
        };
        if mask & IN_ALL_EVENTS == 0
            || mask & (IN_MASK_CREATE | IN_MASK_ADD) == (IN_MASK_CREATE | IN_MASK_ADD)
        {
            return Err(EINVAL);
        }
        let mut buf = [0u8; MAX_PATH];
        let path = U::path(path_ptr, &mut buf)?;
        let base = self.base(fs, AT_FDCWD as usize, path)?;
        let follow = mask & IN_DONT_FOLLOW == 0;
        let meta = self.resolve(fs, base, path, follow)?;
        if mask & IN_ONLYDIR != 0 && !meta.is_directory() {
            return Err(ENOTDIR);
        }
        let keep_mask = mask & WATCH_KEEP_BITS;
        if let Some(existing) = self.inotifies.slots[index]
            .watches
            .iter_mut()
            .find(|w| w.inode == meta.inode)
        {
            if mask & IN_MASK_CREATE != 0 {
                return Err(EEXIST);
            }
            if mask & IN_MASK_ADD != 0 {
                existing.mask |= keep_mask;
            } else {
                existing.mask = keep_mask;
            }
            return Ok(existing.wd as usize);
        }
        if self.inotifies.watch_count >= max_user_watches() {
            return Err(-28); // ENOSPC
        }
        let filesystem = self.filesystem_id(meta.inode);
        let inst = &mut self.inotifies.slots[index];
        inst.watches.try_reserve(1).map_err(|_| -12isize)?;
        let wd = inst.next_wd;
        inst.next_wd = inst.next_wd.checked_add(1).ok_or(-28isize)?;
        inst.watches.push(Watch {
            filesystem,
            wd,
            inode: meta.inode,
            mask: keep_mask,
        });
        self.inotifies.watch_count += 1;
        Ok(wd as usize)
    }

    pub(super) fn inotify_rm_watch(&mut self, fd: usize, wd: i32) -> Result<usize> {
        let (_, file) = self.open_file(fd as i32 as isize as usize)?;
        let Object::Inotify(index) = file.object else {
            return Err(EINVAL);
        };
        let inst = &mut self.inotifies.slots[index];
        let pos = inst.watches.iter().position(|w| w.wd == wd).ok_or(EINVAL)?;
        let watched_inode = inst.watches.remove(pos).inode;
        self.inotifies.watch_count -= 1;
        inst.push_event(Event {
            wd,
            mask: IN_IGNORED,
            cookie: 0,
            name: Vec::new(),
        });
        self.pipes.generation = self.pipes.generation.wrapping_add(1);
        self.pipes.poll_generation = self.pipes.poll_generation.wrapping_add(1);
        if super::overlay::contains(watched_inode) {
            self.collect_overlay(watched_inode);
        }
        Ok(0)
    }

    pub(super) fn inotify_read<U: User>(
        &mut self,
        index: usize,
        ptr: usize,
        len: usize,
        nonblock: bool,
    ) -> IoResult {
        let inst = &mut self.inotifies.slots[index];
        let Some(front) = inst.queue.front() else {
            return Err(if nonblock {
                EAGAIN.into()
            } else {
                IoError::WouldBlock
            });
        };
        if len < front.encoded_len() {
            return Err(EINVAL.into());
        }
        let mut written = 0usize;
        while let Some(event) = inst.queue.front() {
            let need = event.encoded_len();
            if written + need > len {
                break;
            }
            let event = inst.queue.pop_front().unwrap();
            let name_len = event.padded_name_len();
            let mut header = [0u8; 16];
            header[0..4].copy_from_slice(&event.wd.to_le_bytes());
            header[4..8].copy_from_slice(&event.mask.to_le_bytes());
            header[8..12].copy_from_slice(&event.cookie.to_le_bytes());
            header[12..16].copy_from_slice(&(name_len as u32).to_le_bytes());
            let dst = ptr.checked_add(written).ok_or(super::EFAULT)?;
            if let Err(err) = U::store(dst, &header) {
                if written == 0 {
                    inst.queue.push_front(event);
                    return Err(err.into());
                }
                inst.queue.push_front(event);
                break;
            }
            if name_len > 0 {
                let mut padded = [0u8; 272];
                padded[..event.name.len()].copy_from_slice(&event.name);
                let name_dst = dst.checked_add(16).ok_or(super::EFAULT)?;
                if let Err(err) = U::store(name_dst, &padded[..name_len]) {
                    if written == 0 {
                        inst.queue.push_front(event);
                        return Err(err.into());
                    }
                    inst.queue.push_front(event);
                    break;
                }
            }
            written += need;
        }
        if written > 0 {
            self.pipes.generation = self.pipes.generation.wrapping_add(1);
            self.pipes.poll_generation = self.pipes.poll_generation.wrapping_add(1);
        }
        Ok(written)
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn notify_node_event(
        &mut self,
        inode: u32,
        parent: u32,
        name: Option<&[u8]>,
        mask: u32,
        cookie: u32,
        is_dir: bool,
        unlinked: bool,
    ) {
        if !self.inotifies.has_watches()
            && !self.fanotifies.has_marks()
            && !self.dnotifies.has_watches()
        {
            return;
        }
        let mut emitted = false;
        if self.inotifies.has_watches() {
            if parent != 0
                && mask & !SELF_ONLY_EVENTS != 0
                && name.is_some()
                && self.filesystem_id(parent) == self.filesystem_id(inode)
            {
                emitted |= self.inotifies.emit_to_inode(
                    parent,
                    mask & !SELF_ONLY_EVENTS,
                    cookie,
                    name,
                    is_dir,
                    unlinked,
                );
            }
            if mask & !PARENT_ONLY_EVENTS != 0 {
                emitted |= self.inotifies.emit_to_inode(
                    inode,
                    mask & !PARENT_ONLY_EVENTS,
                    cookie,
                    None,
                    is_dir && mask & SELF_ONLY_EVENTS == 0,
                    false,
                );
            }
        }
        if emitted {
            self.pipes.generation = self.pipes.generation.wrapping_add(1);
            self.pipes.poll_generation = self.pipes.poll_generation.wrapping_add(1);
        }
        if self.fanotifies.has_marks() {
            self.fanotify_emit(inode, parent, name, mask, is_dir);
        }
        if self.dnotifies.has_watches() {
            let mut dn_parent = 0u32;
            if mask & IN_ACCESS != 0 {
                dn_parent |= super::dnotify::DN_ACCESS;
            }
            if mask & IN_MODIFY != 0 {
                dn_parent |= super::dnotify::DN_MODIFY;
            }
            if mask & IN_CREATE != 0 {
                dn_parent |= super::dnotify::DN_CREATE;
            }
            if mask & IN_DELETE != 0 {
                dn_parent |= super::dnotify::DN_DELETE;
            }
            if mask & IN_ATTRIB != 0 {
                dn_parent |= super::dnotify::DN_ATTRIB;
            }
            if parent != 0
                && dn_parent != 0
                && self.filesystem_id(parent) == self.filesystem_id(inode)
            {
                self.dnotify_emit(parent, dn_parent);
            }
            if is_dir && mask & IN_ATTRIB != 0 {
                self.dnotify_emit(inode, super::dnotify::DN_ATTRIB);
            }
        }
    }

    pub(super) fn notify_inode_by_slot(
        &mut self,
        slot: usize,
        inode: u32,
        mask: u32,
        is_dir: bool,
    ) {
        if !self.inotifies.has_watches()
            && !self.fanotifies.has_marks()
            && !self.dnotifies.has_watches()
        {
            return;
        }
        if inode >= super::FIRST_INODE {
            let mut name_buf = [0u8; 255];
            let (parent, name_len, unlinked) = {
                let ram = self.ram.borrow();
                let parent = ram.parent(inode).unwrap_or(0);
                if let Ok((slice, linked)) = ram.entry_name(inode) {
                    let len = slice.len().min(name_buf.len());
                    name_buf[..len].copy_from_slice(&slice[..len]);
                    (parent, len, !linked)
                } else {
                    (0, 0, true)
                }
            };
            let name = (name_len != 0).then_some(&name_buf[..name_len]);
            self.notify_node_event(inode, parent, name, mask, 0, is_dir, unlinked);
        } else if super::overlay::contains(inode) {
            let opened = self.open_names[slot];
            if opened.len != 0 && super::overlay::contains(opened.parent) {
                self.notify_node_event(
                    inode,
                    opened.parent,
                    Some(&opened.name[..opened.len as usize]),
                    mask,
                    0,
                    is_dir,
                    self.overlay_unlinked(inode),
                );
                return;
            }
            let (parent, name, unlinked) =
                self.overlay_node_name(inode)
                    .unwrap_or((0, Vec::new(), true));
            let name_opt = (!name.is_empty()).then_some(name.as_slice());
            self.notify_node_event(inode, parent, name_opt, mask, 0, is_dir, unlinked);
        } else {
            let open_name = self.open_names[slot];
            let (parent, name) = if open_name.len != 0 {
                (
                    open_name.parent,
                    Some(&open_name.name[..usize::from(open_name.len)]),
                )
            } else {
                (0, None)
            };
            let unlinked = super::ext2::contains(inode)
                && self
                    .ext2_media()
                    .is_ok_and(|mut disk| self.ext2_mount.borrow().is_unlinked(&mut disk, inode));
            self.notify_node_event(inode, parent, name, mask, 0, is_dir, unlinked);
        }
    }

    pub(super) fn notify_ram_inode(&mut self, inode: u32, mask: u32, is_dir: bool) {
        if !self.inotifies.has_watches()
            && !self.fanotifies.has_marks()
            && !self.dnotifies.has_watches()
        {
            return;
        }
        if inode >= super::FIRST_INODE {
            let mut name_buf = [0u8; 255];
            let (parent, name_len, unlinked) = {
                let ram = self.ram.borrow();
                let parent = ram.parent(inode).unwrap_or(0);
                if let Ok((slice, linked)) = ram.entry_name(inode) {
                    let len = slice.len().min(name_buf.len());
                    name_buf[..len].copy_from_slice(&slice[..len]);
                    (parent, len, !linked)
                } else {
                    (0, 0, true)
                }
            };
            let name = (name_len != 0).then_some(&name_buf[..name_len]);
            self.notify_node_event(inode, parent, name, mask, 0, is_dir, unlinked);
        } else if super::overlay::contains(inode) {
            let (parent, name, unlinked) =
                self.overlay_node_name(inode)
                    .unwrap_or((0, Vec::new(), true));
            let name_opt = (!name.is_empty()).then_some(name.as_slice());
            self.notify_node_event(inode, parent, name_opt, mask, 0, is_dir, unlinked);
        } else {
            self.notify_node_event(inode, 0, None, mask, 0, is_dir, false);
        }
    }

    pub(super) fn notify_delete_self(&mut self, inode: u32, is_dir: bool) {
        if is_dir && self.dnotifies.has_watches() {
            self.dnotifies.remove_inode(inode);
        }
        if self.fanotifies.has_marks() {
            self.fanotify_emit(inode, 0, None, IN_DELETE_SELF, is_dir);
            self.fanotify_remove_inode(inode);
        }
        if !self.inotifies.has_watches() {
            return;
        }
        if self.inotifies.ignore_inode(inode, IN_DELETE_SELF) {
            self.pipes.generation = self.pipes.generation.wrapping_add(1);
            self.pipes.poll_generation = self.pipes.poll_generation.wrapping_add(1);
        }
    }

    pub(super) fn notify_unmount_fs(&mut self, fs_id: u32) {
        self.fanotify_unmount_fs(fs_id);
        if !self.inotifies.has_watches() {
            return;
        }
        // Match the filesystem recorded at registration. Do not re-resolve
        // a covered path or allocate a second list while tearing down a mount.
        let mut emitted = false;
        for inst in &mut self.inotifies.slots {
            if !inst.used {
                continue;
            }
            let mut keep = 0;
            for i in 0..inst.watches.len() {
                let watch = inst.watches[i];
                if watch.filesystem != fs_id {
                    inst.watches[keep] = watch;
                    keep += 1;
                    continue;
                }
                self.inotifies.watch_count -= 1;
                for mask in [IN_UNMOUNT, IN_IGNORED] {
                    emitted |= inst.push_event(Event {
                        wd: watch.wd,
                        mask,
                        cookie: 0,
                        name: Vec::new(),
                    });
                }
            }
            inst.watches.truncate(keep);
        }
        if emitted {
            self.pipes.generation = self.pipes.generation.wrapping_add(1);
            self.pipes.poll_generation = self.pipes.poll_generation.wrapping_add(1);
        }
    }
}
