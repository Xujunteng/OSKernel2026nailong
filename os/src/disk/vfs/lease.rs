// SPDX-License-Identifier: GPL-3.0-only
//! Linux file leases (F_SETLEASE/F_GETLEASE) and async I/O ownership (F_SETOWN/F_SETSIG).
use super::pipe::{IoError, IoResult};
use super::{EAGAIN, EINVAL, FileState, Object, Result, User, procfs};
use alloc::{collections::VecDeque, vec::Vec};

const ENOMEM: isize = -12;

pub(super) const F_SETOWN: usize = 8;
pub(super) const F_GETOWN: usize = 9;
pub(super) const F_SETSIG: usize = 10;
pub(super) const F_GETSIG: usize = 11;
pub(super) const F_SETOWN_EX: usize = 15;
pub(super) const F_GETOWN_EX: usize = 16;
pub(super) const F_SETLEASE: usize = 1024;
pub(super) const F_GETLEASE: usize = 1025;

pub(super) const F_RDLCK: u8 = 0;
pub(super) const F_WRLCK: u8 = 1;
pub(super) const F_UNLCK: u8 = 2;

const F_OWNER_TID: i32 = 0;
const F_OWNER_PID: i32 = 1;
const F_OWNER_PGRP: i32 = 2;
pub(super) const SIGIO: usize = 29;
const MAX_SIGNAL: usize = 64;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct AsyncOwner {
    pub(super) kind: i32,
    pub(super) pid: i32,
}

impl AsyncOwner {
    pub(super) const NONE: Self = Self {
        kind: F_OWNER_PID,
        pid: 0,
    };
}

/// Target for an asynchronous signal queued by VFS (lease break or O_ASYNC I/O).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum SignalTarget {
    Pid(usize),
    Tid(usize),
    Pgrp(usize),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct PendingSignal {
    pub(crate) target: SignalTarget,
    pub(crate) signo: usize,
    pub(crate) si_fd: Option<i32>,
}

struct Lease {
    inode: u32,
    slot: usize,
    owner_pid: usize,
    kind: u8,
    breaking_to: Option<u8>,
    break_deadline_ns: u64,
}

pub(super) struct Leases {
    // Only F_SETOWN[_EX] can register an owner for pipe or FIFO reads.
    // A conservative positive stays set through close and descriptor reuse.
    pub(super) owner_set: bool,
    held: Vec<Lease>,
    signals: VecDeque<PendingSignal>,
}

impl Leases {
    pub(super) fn idle(&self) -> bool {
        !self.owner_set && self.held.is_empty() && self.signals.is_empty()
    }

    pub(super) const fn new() -> Self {
        Self {
            owner_set: false,
            held: Vec::new(),
            signals: VecDeque::new(),
        }
    }

    pub(super) fn reset(&mut self) {
        self.owner_set = false;
        self.held.clear();
        self.signals.clear();
    }

    pub(super) fn reserve_signals(&mut self, additional: usize) -> Result<()> {
        self.signals.try_reserve(additional).map_err(|_| ENOMEM)
    }

    pub(super) fn push_signal(&mut self, target: SignalTarget, signo: usize) {
        self.push_signal_with_fd(target, signo, None);
    }

    pub(super) fn push_signal_with_fd(
        &mut self,
        target: SignalTarget,
        signo: usize,
        si_fd: Option<i32>,
    ) {
        let _ = self.signals.try_reserve(1);
        if self.signals.len() < self.signals.capacity() {
            self.signals.push_back(PendingSignal {
                target,
                signo,
                si_fd,
            });
        }
    }

    pub(super) fn take_signal(&mut self) -> Option<PendingSignal> {
        self.signals.pop_front()
    }

    pub(super) fn release_slot(&mut self, slot: usize) -> bool {
        let before = self.held.len();
        self.held.retain(|lease| lease.slot != slot);
        self.held.len() != before
    }

    pub(super) fn expire(&mut self, now_ns: u64) -> bool {
        let before = self.held.len();
        self.held
            .retain(|lease| !(lease.breaking_to.is_some() && now_ns >= lease.break_deadline_ns));
        self.held.len() != before
    }

    pub(super) fn next_deadline_ns(&self) -> Option<u64> {
        self.held
            .iter()
            .filter(|lease| lease.breaking_to.is_some())
            .map(|lease| lease.break_deadline_ns)
            .min()
    }

    pub(super) fn get(&self, slot: usize) -> usize {
        match self.held.iter().find(|lease| lease.slot == slot) {
            Some(lease) => usize::from(lease.breaking_to.unwrap_or(lease.kind)),
            None => usize::from(F_UNLCK),
        }
    }
}

pub(super) fn owner_target(owner: AsyncOwner, fallback_pid: usize) -> Option<SignalTarget> {
    if owner.pid > 0 {
        let id = owner.pid as usize;
        return Some(match owner.kind {
            F_OWNER_TID => SignalTarget::Tid(id),
            F_OWNER_PGRP => SignalTarget::Pgrp(id),
            _ => SignalTarget::Pid(id),
        });
    }
    (fallback_pid != 0).then_some(SignalTarget::Pid(fallback_pid))
}

fn now_ns<U: User>() -> u64 {
    U::realtime()
        .map(|(sec, nsec)| {
            (sec.max(0) as u64)
                .saturating_mul(1_000_000_000)
                .saturating_add(u64::from(nsec))
        })
        .unwrap_or(0)
}

impl FileState {
    #[cfg(any(target_arch = "riscv64", target_arch = "loongarch64", test))]
    pub(crate) fn take_pending_signal(&mut self) -> Option<PendingSignal> {
        self.leases.take_signal()
    }

    #[cfg(any(target_arch = "riscv64", target_arch = "loongarch64", test))]
    pub(crate) fn next_lease_deadline_ns(&self) -> Option<u64> {
        self.leases.next_deadline_ns()
    }

    pub(super) fn expire_leases(&mut self, now_ns: u64) -> bool {
        if self.leases.expire(now_ns) {
            self.notify_lock_release();
            true
        } else {
            false
        }
    }

    pub(super) fn notify_async_pipe_read(&mut self, queue: usize) {
        if !self.leases.owner_set {
            return;
        }
        let mut to_send = [None; 8];
        let mut count = 0;
        for file in self.files[..self.open_end].iter().flatten() {
            if file.flags & super::O_ASYNC == 0 || file.async_owner.pid <= 0 {
                continue;
            }
            let matches = match file.object {
                Object::PipeRead(index) => index == queue,
                Object::Fifo(end) => end.queue == queue && end.access != 1,
                _ => false,
            };
            if matches
                && count < to_send.len()
                && let Some(target) = owner_target(file.async_owner, 0)
            {
                let signo = if file.async_sig != 0 {
                    file.async_sig as usize
                } else {
                    SIGIO
                };
                to_send[count] = Some((target, signo));
                count += 1;
            }
        }
        for (target, signo) in to_send.into_iter().flatten() {
            self.leases.push_signal(target, signo);
        }
    }

    pub(super) fn fcntl_owner_or_sig<U: User>(
        &mut self,
        fd: usize,
        command: usize,
        arg: usize,
    ) -> Result<usize> {
        let slot = self.fd(fd)?.slot();
        let file = self.files[slot].as_mut().expect("open description");
        if file.flags & super::O_PATH != 0 {
            return Err(super::EBADF);
        }
        match command {
            F_GETOWN => Ok(match file.async_owner.kind {
                F_OWNER_PGRP => (-file.async_owner.pid) as isize as usize,
                F_OWNER_PID => file.async_owner.pid as isize as usize,
                _ => 0,
            }),
            F_SETOWN => {
                let value = arg as i32;
                if value == i32::MIN {
                    return Err(EINVAL);
                }
                self.leases.owner_set |= value != 0;
                file.async_owner = if value < 0 {
                    AsyncOwner {
                        kind: F_OWNER_PGRP,
                        pid: -value,
                    }
                } else {
                    AsyncOwner {
                        kind: F_OWNER_PID,
                        pid: value,
                    }
                };
                Ok(0)
            }
            F_GETOWN_EX => {
                let mut bytes = [0u8; 8];
                bytes[..4].copy_from_slice(&file.async_owner.kind.to_le_bytes());
                bytes[4..].copy_from_slice(&file.async_owner.pid.to_le_bytes());
                U::store(arg, &bytes)?;
                Ok(0)
            }
            F_SETOWN_EX => {
                let mut bytes = [0u8; 8];
                U::load(arg, &mut bytes)?;
                let kind = i32::from_le_bytes(bytes[..4].try_into().unwrap());
                let pid = i32::from_le_bytes(bytes[4..].try_into().unwrap());
                if !matches!(kind, F_OWNER_TID | F_OWNER_PID | F_OWNER_PGRP) || pid < 0 {
                    return Err(EINVAL);
                }
                self.leases.owner_set |= pid > 0;
                file.async_owner = AsyncOwner { kind, pid };
                Ok(0)
            }
            F_GETSIG => Ok(file.async_sig as usize),
            F_SETSIG => {
                if arg > MAX_SIGNAL {
                    return Err(EINVAL);
                }
                file.async_sig = arg as u32;
                Ok(0)
            }
            _ => Err(EINVAL),
        }
    }

    pub(super) fn fcntl_lease<U: User, R: super::ReadAt>(
        &mut self,
        fs: &mut super::Ext4<'_, R>,
        fd: usize,
        command: usize,
        arg: usize,
    ) -> Result<usize> {
        let now = now_ns::<U>();
        self.expire_leases(now);
        let (slot, file) = self.open_file(fd)?;
        if file.flags & super::O_PATH != 0 {
            return Err(super::EBADF);
        }
        let Object::Node(inode) = file.object else {
            return Err(EINVAL);
        };
        if file.device.is_some() || !self.metadata(fs, inode)?.is_file() {
            return Err(EINVAL);
        }
        if command == F_GETLEASE {
            return Ok(self.leases.get(slot));
        }
        let requested = match arg {
            0 => F_RDLCK,
            1 => F_WRLCK,
            2 => F_UNLCK,
            _ => return Err(EINVAL),
        };
        if requested == F_UNLCK {
            if self.leases.release_slot(slot) {
                self.notify_lock_release();
            }
            return Ok(0);
        }
        let owner_pid = self.processes[self.active].pid;
        if requested == F_RDLCK {
            // F_RDLCK conflicts with any open writer on this inode (including
            // this description) or an existing write lease on another description.
            let has_writer = self.files.iter().flatten().any(|other| {
                matches!(other.object, Object::Node(node) if node == inode)
                    && other.device.is_none()
                    && other.flags & 3 != 0
            });
            if has_writer {
                return Err(EAGAIN);
            }
            if self
                .leases
                .held
                .iter()
                .any(|lease| lease.inode == inode && lease.slot != slot && lease.kind == F_WRLCK)
            {
                return Err(EAGAIN);
            }
            if let Some(existing) = self.leases.held.iter_mut().find(|lease| lease.slot == slot) {
                // Reject downgrading a lease that is being broken for a writer/truncate.
                if existing.breaking_to == Some(F_UNLCK) {
                    return Err(EAGAIN);
                }
                let downgraded = existing.kind != F_RDLCK || existing.breaking_to.is_some();
                existing.kind = F_RDLCK;
                existing.breaking_to = None;
                existing.break_deadline_ns = 0;
                if downgraded {
                    self.notify_lock_release();
                }
                return Ok(0);
            }
        } else {
            // F_WRLCK requires exclusive open access: no other open description
            // and no duplicate/forked reference to this description.
            let other_open = file.references > 1
                || self.files.iter().enumerate().any(|(idx, other)| {
                    idx != slot
                        && other.is_some_and(|item| {
                            matches!(item.object, Object::Node(node) if node == inode)
                                && item.device.is_none()
                        })
                });
            if other_open {
                return Err(EAGAIN);
            }
            if let Some(existing) = self.leases.held.iter_mut().find(|lease| lease.slot == slot) {
                if existing.breaking_to.is_some() {
                    return Err(EAGAIN);
                }
                existing.kind = F_WRLCK;
                return Ok(0);
            }
        }
        self.leases.held.try_reserve(1).map_err(|_| ENOMEM)?;
        self.leases.held.push(Lease {
            inode,
            slot,
            owner_pid,
            kind: requested,
            breaking_to: None,
            break_deadline_ns: 0,
        });
        Ok(0)
    }

    // 租约冲突从首次发出解除请求时开始受时间约束。等待者恢复后要重新核对
    // 租约状态，因为持有者可能已经降级、关闭或主动归还了文件。
    pub(super) fn break_lease<U: User>(
        &mut self,
        inode: u32,
        for_write: bool,
        nonblock: bool,
    ) -> IoResult {
        let now = now_ns::<U>();
        self.expire_leases(now);
        let break_secs = procfs::lease_break_time();
        let deadline = now.saturating_add(break_secs.saturating_mul(1_000_000_000));
        let target = if for_write { F_UNLCK } else { F_RDLCK };
        let conflicts =
            |lease: &Lease| lease.inode == inode && (for_write || lease.kind == F_WRLCK);
        let starts_break = |lease: &Lease| {
            lease.breaking_to.is_none() || (for_write && lease.breaking_to == Some(F_RDLCK))
        };
        let files = &self.files;
        let notification = |lease: &Lease| {
            let (owner, sig) = files[lease.slot]
                .map(|file| (file.async_owner, file.async_sig))
                .unwrap_or((AsyncOwner::NONE, 0));
            owner_target(owner, lease.owner_pid).map(|target| PendingSignal {
                target,
                signo: if sig != 0 { sig as usize } else { SIGIO },
                si_fd: None,
            })
        };
        let signal_count = self
            .leases
            .held
            .iter()
            .filter(|lease| {
                conflicts(lease) && starts_break(lease) && notification(lease).is_some()
            })
            .count();
        // Reserve for every new notification before marking any lease as breaking.
        self.leases
            .signals
            .try_reserve(signal_count)
            .map_err(|_| ENOMEM)?;

        let mut blocked = false;
        let mut expire = false;
        for lease in &mut self.leases.held {
            if !conflicts(lease) {
                continue;
            }
            if starts_break(lease) {
                if let Some(signal) = notification(lease) {
                    self.leases.signals.push_back(signal);
                }
                lease.breaking_to = Some(target);
                lease.break_deadline_ns = deadline;
            }
            blocked |= lease.break_deadline_ns > now;
            expire |= lease.break_deadline_ns <= now;
        }
        if expire {
            self.expire_leases(now);
        }
        if blocked {
            return Err(if nonblock {
                IoError::Errno(EAGAIN)
            } else {
                IoError::WouldBlock
            });
        }
        Ok(0)
    }
}
