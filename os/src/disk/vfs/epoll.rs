// SPDX-License-Identifier: GPL-3.0-only
//! Linux epoll descriptors (epoll_create1, epoll_ctl, epoll_pwait, epoll_pwait2).
use super::{
    EBADF, EEXIST, EFAULT, EINVAL, ELOOP, ENFILE, ENOENT, FileState, Metadata, O_CLOEXEC, O_PATH,
    Object, POLLIN, POLLRDNORM, Result, User,
};
use alloc::vec::Vec;

const SLOTS: usize = 64;
pub(super) const FIRST_INODE: u32 = super::eventfd::FIRST_INODE - SLOTS as u32;

const EPOLL_CTL_ADD: usize = 1;
const EPOLL_CTL_DEL: usize = 2;
const EPOLL_CTL_MOD: usize = 3;

const EPOLLIN: u32 = 0x0000_0001;
const EPOLLOUT: u32 = 0x0000_0004;
const EPOLLERR: u32 = 0x0000_0008;
const EPOLLHUP: u32 = 0x0000_0010;
const EPOLLEXCLUSIVE: u32 = 1 << 28;
const EPOLLWAKEUP: u32 = 1 << 29;
const EPOLLONESHOT: u32 = 1 << 30;
const EPOLLET: u32 = 1 << 31;
const EPOLLEXCLUSIVE_OK_BITS: u32 =
    EPOLLIN | EPOLLOUT | EPOLLERR | EPOLLHUP | EPOLLET | EPOLLEXCLUSIVE;

const EP_MAX_EVENTS: usize = (i32::MAX as usize) / 16;
const EP_MAX_NESTS: u8 = 4;
const EPERM: isize = -1;
const ENOMEM: isize = -12;

#[derive(Clone, Copy)]
pub(super) struct EpollEntry {
    pub(super) fd: usize,
    pub(super) open_slot: usize,
    pub(super) events: u32,
    pub(super) data: u64,
    disabled: bool,
    last_ready: u32,
    last_epochs: (u64, u64),
}

impl EpollEntry {
    // poll/select and an outer epoll must see the same pending events as
    // epoll_wait, without consuming them.
    fn pending(&self, current: u32, epochs: (u64, u64)) -> bool {
        current != 0
            && (self.events & EPOLLET == 0
                || current & !self.last_ready != 0
                || (current & EPOLLIN != 0 && self.last_epochs.0 != epochs.0)
                || (current & EPOLLOUT != 0 && self.last_epochs.1 != epochs.1))
    }
}

struct Instance {
    used: bool,
    cursor: usize,
    entries: Vec<EpollEntry>,
}

impl Instance {
    const EMPTY: Self = Self {
        used: false,
        cursor: 0,
        entries: Vec::new(),
    };
}

pub(super) struct Epolls {
    slots: [Instance; SLOTS],
}

impl Epolls {
    pub(super) const fn new() -> Self {
        Self {
            slots: [const { Instance::EMPTY }; SLOTS],
        }
    }

    pub(super) fn reset(&mut self) {
        for slot in &mut self.slots {
            *slot = Instance::EMPTY;
        }
    }

    pub(super) fn open(&mut self) -> Result<usize> {
        let index = self
            .slots
            .iter()
            .position(|slot| !slot.used)
            .ok_or(ENFILE)?;
        self.slots[index].used = true;
        self.slots[index].cursor = 0;
        self.slots[index].entries.clear();
        Ok(index)
    }

    pub(super) fn close(&mut self, index: usize) {
        self.slots[index] = Instance::EMPTY;
    }

    pub(super) fn remove_open_slot(&mut self, open_slot: usize) {
        for instance in &mut self.slots {
            if !instance.used {
                continue;
            }
            instance
                .entries
                .retain(|entry| entry.open_slot != open_slot);
            if instance.cursor >= instance.entries.len() {
                instance.cursor = 0;
            }
        }
    }

    pub(super) fn entries(&self, index: usize) -> &[EpollEntry] {
        &self.slots[index].entries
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
}

impl FileState {
    pub(super) fn epoll_create1<U: User>(&mut self, flags: usize) -> Result<usize> {
        if flags & !O_CLOEXEC != 0 {
            return Err(EINVAL);
        }
        let fd = self.next_open_fd::<U>()?;
        let index = self.epolls.borrow_mut().open()?;
        self.install(fd, Object::Epoll(index), 2 | (flags & O_CLOEXEC));
        Ok(fd)
    }

    pub(super) fn epoll_ctl<U: User>(
        &mut self,
        epfd: usize,
        op: usize,
        fd: usize,
        event_ptr: usize,
    ) -> Result<usize> {
        let epfd = epfd as i32 as isize as usize;
        let fd = fd as i32 as isize as usize;
        let (ep_slot, ep_file) = self.open_file(epfd)?;
        let (target_slot, target_file) = self.open_file(fd)?;
        let Object::Epoll(ep_index) = ep_file.object else {
            return Err(EINVAL);
        };
        if ep_slot == target_slot {
            return Err(EINVAL);
        }
        if target_file.flags & O_PATH != 0 {
            return Err(EBADF);
        }
        if !matches!(
            target_file.object,
            Object::PipeRead(_)
                | Object::PipeWrite(_)
                | Object::Fifo(_)
                | Object::UnixStream(_)
                | Object::UnixSocket(_)
                | Object::EventFd(_)
                | Object::TimerFd(_)
                | Object::Inotify(_)
                | Object::Fanotify(_)
                | Object::Epoll(_)
        ) && !Self::is_epollable_socket(target_file.object)
        {
            return Err(EPERM);
        }
        let parsed = match op {
            EPOLL_CTL_ADD | EPOLL_CTL_MOD => {
                let mut raw = [0u8; 16];
                U::load(event_ptr, &mut raw)?;
                let events = u32::from_le_bytes(raw[0..4].try_into().unwrap());
                let data = u64::from_le_bytes(raw[8..16].try_into().unwrap());
                Some((events, data))
            }
            EPOLL_CTL_DEL => None,
            _ => return Err(EINVAL),
        };
        if let Some((events, _)) = parsed
            && events & EPOLLEXCLUSIVE != 0
            && (op == EPOLL_CTL_MOD
                || matches!(target_file.object, Object::Epoll(_))
                || events & (EPOLLONESHOT | EPOLLWAKEUP) != 0
                || events & !EPOLLEXCLUSIVE_OK_BITS != 0)
        {
            return Err(EINVAL);
        }
        if op == EPOLL_CTL_ADD
            && let Object::Epoll(target_ep) = target_file.object
        {
            self.check_epoll_nesting(ep_index, target_ep)?;
        }
        let mut epolls = self.epolls.borrow_mut();
        let instance = &mut epolls.slots[ep_index];
        let pos = instance
            .entries
            .iter()
            .position(|entry| entry.fd == fd && entry.open_slot == target_slot);
        match op {
            EPOLL_CTL_ADD => {
                if pos.is_some() {
                    return Err(EEXIST);
                }
                let (events, data) = parsed.unwrap();
                instance.entries.try_reserve(1).map_err(|_| ENOMEM)?;
                instance.entries.push(EpollEntry {
                    fd,
                    open_slot: target_slot,
                    events: events | EPOLLERR | EPOLLHUP,
                    data,
                    disabled: false,
                    last_ready: 0,
                    last_epochs: (0, 0),
                });
            }
            EPOLL_CTL_MOD => {
                let idx = pos.ok_or(ENOENT)?;
                if instance.entries[idx].events & EPOLLEXCLUSIVE != 0 {
                    return Err(EINVAL);
                }
                let (events, data) = parsed.unwrap();
                instance.entries[idx].events = events | EPOLLERR | EPOLLHUP;
                instance.entries[idx].data = data;
                instance.entries[idx].disabled = false;
                instance.entries[idx].last_ready = 0;
                instance.entries[idx].last_epochs = (0, 0);
            }
            EPOLL_CTL_DEL => {
                let idx = pos.ok_or(ENOENT)?;
                instance.entries.remove(idx);
                if instance.cursor >= instance.entries.len() {
                    instance.cursor = 0;
                }
            }
            _ => unreachable!(),
        }
        drop(epolls);
        self.pipes.generation = self.pipes.generation.wrapping_add(1);
        self.pipes.poll_generation = self.pipes.poll_generation.wrapping_add(1);
        Ok(0)
    }

    fn is_epollable_socket(object: Object) -> bool {
        #[cfg(any(target_arch = "riscv64", target_arch = "loongarch64"))]
        {
            matches!(object, Object::Socket(_))
        }
        #[cfg(not(any(target_arch = "riscv64", target_arch = "loongarch64")))]
        {
            let _ = object;
            false
        }
    }

    fn check_epoll_nesting(&self, outer: usize, inner: usize) -> Result<()> {
        if outer == inner {
            return Err(EINVAL);
        }
        let epolls = self.epolls.borrow();
        let down = self.epoll_down_depth(&epolls, inner, outer, 0)?;
        let up = self.epoll_up_depth(&epolls, outer, 0);
        if down + up + 1 > EP_MAX_NESTS {
            return Err(EINVAL);
        }
        Ok(())
    }

    fn epoll_down_depth(
        &self,
        epolls: &Epolls,
        cur: usize,
        forbidden: usize,
        depth: u8,
    ) -> Result<u8> {
        if depth > EP_MAX_NESTS {
            return Err(ELOOP);
        }
        let mut max_child = 0u8;
        for entry in &epolls.slots[cur].entries {
            if let Some(file) = self.files[entry.open_slot]
                && let Object::Epoll(child) = file.object
            {
                if child == forbidden {
                    return Err(ELOOP);
                }
                let d = 1 + self.epoll_down_depth(epolls, child, forbidden, depth + 1)?;
                max_child = max_child.max(d);
            }
        }
        Ok(max_child)
    }

    fn epoll_up_depth(&self, epolls: &Epolls, target: usize, depth: u8) -> u8 {
        if depth > EP_MAX_NESTS {
            return depth;
        }
        let mut max_parent = 0u8;
        for (idx, inst) in epolls.slots.iter().enumerate() {
            if !inst.used {
                continue;
            }
            let references = inst.entries.iter().any(|entry| {
                self.files[entry.open_slot]
                    .is_some_and(|file| matches!(file.object, Object::Epoll(ep) if ep == target))
            });
            if references {
                let d = 1 + self.epoll_up_depth(epolls, idx, depth + 1);
                max_parent = max_parent.max(d);
            }
        }
        max_parent
    }

    // Readiness wakeups are global hints. Only activity on the watched
    // queue can retrigger an edge between two readiness samples.
    fn epoll_epochs(&self, entry: &EpollEntry) -> (u64, u64) {
        if entry.events & EPOLLET == 0 {
            return (0, 0);
        }
        let read = match self.files[entry.open_slot].map(|file| file.object) {
            Some(Object::PipeRead(index)) => self.pipes.read_epoch(index),
            Some(Object::Fifo(end)) => self.pipes.read_epoch(end.queue),
            Some(Object::UnixStream(stream)) => self.pipes.read_epoch(stream.receive),
            Some(Object::UnixSocket(id)) => return self.unix.epochs(id),
            Some(Object::EventFd(index)) => self.eventfds.read_epoch(index),
            Some(Object::Inotify(index)) => self.inotifies.read_epoch(index),
            Some(Object::Fanotify(index)) => self.fanotifies.read_epoch(index),
            Some(Object::TimerFd(index)) => self.timerfds.read_epoch(index),
            _ => 0,
        };
        (read, 0)
    }

    pub(super) fn epoll_events(&self, index: usize, depth: u8) -> (u16, u16, bool) {
        if depth > EP_MAX_NESTS {
            return (0, 0, false);
        }
        let epolls = self.epolls.borrow();
        let mut has_network = false;
        let mut tcp_polled = false;
        let mut ready_any = false;
        for entry in &epolls.slots[index].entries {
            if entry.disabled {
                continue;
            }
            if let Some((ready, always, net)) =
                self.slot_events(entry.open_slot, depth + 1, &mut tcp_polled)
            {
                has_network |= net;
                let mask = u32::from(((entry.events as u16) & ready) | always);
                ready_any |= entry.pending(mask, self.epoll_epochs(entry));
            }
        }
        let out = if ready_any { POLLIN | POLLRDNORM } else { 0 };
        (out, 0, has_network)
    }

    pub(crate) fn epoll_ready<U: User>(
        &self,
        epfd: usize,
        events_ptr: usize,
        maxevents: usize,
        expired: bool,
    ) -> Result<(Option<usize>, bool)> {
        if maxevents == 0 || maxevents > EP_MAX_EVENTS {
            return Err(EINVAL);
        }
        let (_, ep_file) = self.open_file(epfd as i32 as isize as usize)?;
        let Object::Epoll(ep_index) = ep_file.object else {
            return Err(EINVAL);
        };
        let total_bytes = maxevents.checked_mul(16).ok_or(EFAULT)?;
        if !U::check(events_ptr, total_bytes, true) {
            return Err(EFAULT);
        }
        let epolls = self.epolls.borrow();
        let instance = &epolls.slots[ep_index];
        let snapshot = &instance.entries;
        let start = instance.cursor % snapshot.len().max(1);
        let mut out_count = 0usize;
        let mut has_network = false;
        let mut tcp_polled = false;
        let mut updates = Vec::new();
        let mut last_delivered = None;
        for step in 0..snapshot.len() {
            let idx = (start + step) % snapshot.len();
            let entry = snapshot[idx];
            if entry.disabled {
                continue;
            }
            let Some((ready, always, net)) = self.slot_events(entry.open_slot, 0, &mut tcp_polled)
            else {
                continue;
            };
            has_network |= net;
            let current = u32::from(((entry.events as u16) & ready) | always);
            let epochs = self.epoll_epochs(&entry);
            if !entry.pending(current, epochs) {
                if current == 0 && entry.events & EPOLLET != 0 && entry.last_ready != 0 {
                    updates.push((idx, None, 0, epochs));
                }
                continue;
            }
            if out_count < maxevents {
                let mut raw = [0u8; 16];
                raw[0..4].copy_from_slice(&current.to_le_bytes());
                raw[8..16].copy_from_slice(&entry.data.to_le_bytes());
                let dst = events_ptr.checked_add(out_count * 16).ok_or(EFAULT)?;
                U::store(dst, &raw)?;
                out_count += 1;
                last_delivered = Some(idx);
                let disable = (entry.events & EPOLLONESHOT != 0).then_some(true);
                updates.push((idx, disable, current, epochs));
            }
        }
        drop(epolls);
        if !updates.is_empty() || last_delivered.is_some() {
            let mut epolls = self.epolls.borrow_mut();
            let inst = &mut epolls.slots[ep_index];
            for (idx, disable, last_ready, epochs) in updates {
                if let Some(entry) = inst.entries.get_mut(idx) {
                    if let Some(d) = disable {
                        entry.disabled = d;
                    }
                    entry.last_ready = last_ready;
                    entry.last_epochs = epochs;
                }
            }
            if let Some(last) = last_delivered
                && !inst.entries.is_empty()
            {
                inst.cursor = (last + 1) % inst.entries.len();
            }
        }
        if out_count == 0 && !expired {
            return Ok((None, has_network));
        }
        Ok((Some(out_count), has_network))
    }

    // 一次调用只扫描当前就绪状态。即使没有可返回事件，也要校验事件容量与
    // 相应 ABI 的超时参数，阻塞和唤醒由架构侧的等待循环负责。
    pub(super) fn epoll_wait_nonblock<U: User>(
        &self,
        epfd: usize,
        events_ptr: usize,
        maxevents: usize,
        timeout_arg: usize,
        is_pwait2: bool,
    ) -> Result<usize> {
        let maxevents = maxevents as i32;
        if maxevents <= 0 {
            return Err(EINVAL);
        }
        if is_pwait2 {
            let _ = Self::poll_timeout::<U>(timeout_arg)?;
        }
        Ok(self
            .epoll_ready::<U>(epfd, events_ptr, maxevents as usize, true)?
            .0
            .unwrap_or(0))
    }
}
