// SPDX-License-Identifier: GPL-3.0-only
//! Linux POSIX and open-file-description byte-range locks.
use super::ext4::ReadAt;
use super::{EBADF, EINVAL, FileState, Object, OpenFile, Result, User, ext4::Ext4, pipe::IoError};
use alloc::vec::Vec;
use core::ops::Range;

const F_GETLK: u32 = 5;
const F_SETLK: u32 = 6;
const F_SETLKW: u32 = 7;
const F_OFD_GETLK: u32 = 36;
const F_OFD_SETLK: u32 = 37;
const F_OFD_SETLKW: u32 = 38;
const END: u64 = i64::MAX as u64 + 1;
const ENOLCK: isize = -37;

#[derive(Clone, Copy, PartialEq, Eq)]
enum File {
    Inode(u32),
    Pipe(usize),
    Description(usize),
}

impl File {
    fn of(slot: usize, object: Object) -> Self {
        match object {
            Object::Node(inode) => Self::Inode(inode),
            Object::Fifo(end) => Self::Inode(end.inode),
            Object::PipeRead(pipe) | Object::PipeWrite(pipe) => Self::Pipe(pipe),
            _ => Self::Description(slot),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(i16)]
enum Kind {
    Read = 0,
    Write = 1,
    Unlock = 2,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Owner {
    // POSIX locks follow the shared fd table. F_GETLK reports the acquiring TGID.
    Table(usize),
    Description(usize),
}

#[derive(Clone)]
struct Lock {
    file: File,
    owner: Owner,
    reporting_pid: i32,
    kind: Kind,
    bytes: Range<u64>,
}

impl Lock {
    fn same_owner(&self, other: &Self) -> bool {
        self.file == other.file && self.owner == other.owner
    }

    fn overlaps(&self, other: &Self) -> bool {
        self.bytes.start < other.bytes.end && other.bytes.start < self.bytes.end
    }

    fn joins(&self, other: &Self) -> bool {
        self.kind == other.kind
            && self.bytes.start <= other.bytes.end
            && other.bytes.start <= self.bytes.end
    }
}

struct Waiter {
    lock: Lock,
    tid: usize,
    pid: usize,
    table: usize,
    fd: usize,
    closed: bool,
}

pub(super) struct RecordLocks {
    held: Vec<Lock>,
    waiters: Vec<Waiter>,
}

impl RecordLocks {
    pub(super) fn idle(&self) -> bool {
        self.held.is_empty() && self.waiters.is_empty()
    }

    pub(super) const fn new() -> Self {
        Self {
            held: Vec::new(),
            waiters: Vec::new(),
        }
    }

    fn conflict(&self, lock: &Lock) -> Option<&Lock> {
        self.held
            .iter()
            .filter(|other| {
                other.file == lock.file
                    && other.owner != lock.owner
                    && (lock.kind == Kind::Write || other.kind == Kind::Write)
                    && other.overlaps(lock)
            })
            .min_by_key(|other| other.bytes.start)
    }

    fn deadlocks(&self, owner: Owner, mut blocker: Owner) -> bool {
        // Linux also limits how far it follows a chain of blocked owners.
        for _ in 0..=10 {
            if !matches!(blocker, Owner::Table(_)) {
                break;
            }
            if blocker == owner {
                return true;
            }
            let Some(next) = self.waiters.iter().find_map(|wait| {
                (wait.lock.owner == blocker && !wait.closed)
                    .then(|| self.conflict(&wait.lock))
                    .flatten()
            }) else {
                break;
            };
            blocker = next.owner;
        }
        false
    }

    // After each update, an owner's ranges on this file are disjoint, and
    // adjacent ranges of the same kind have been coalesced. Replacing a range
    // can grow the table by an inserted lock and at most one split fragment.
    fn update(&mut self, mut lock: Lock) -> Result<()> {
        for existing in &self.held {
            if existing.same_owner(&lock) && existing.joins(&lock) {
                lock.bytes.start = lock.bytes.start.min(existing.bytes.start);
                lock.bytes.end = lock.bytes.end.max(existing.bytes.end);
            }
        }
        let mut new_len = self.held.len() + usize::from(lock.kind != Kind::Unlock);
        for existing in self
            .held
            .iter()
            .filter(|item| item.same_owner(&lock) && item.overlaps(&lock))
        {
            new_len -= 1;
            new_len += usize::from(existing.bytes.start < lock.bytes.start);
            new_len += usize::from(existing.bytes.end > lock.bytes.end);
        }
        self.held
            .try_reserve(new_len.saturating_sub(self.held.len()))
            .map_err(|_| ENOLCK)?;

        let mut split = None;
        self.held.retain_mut(|existing| {
            if !existing.same_owner(&lock) || !existing.overlaps(&lock) {
                return true;
            }
            if existing.bytes.start < lock.bytes.start {
                if existing.bytes.end > lock.bytes.end {
                    let mut right = existing.clone();
                    right.bytes.start = lock.bytes.end;
                    split = Some(right);
                }
                existing.bytes.end = lock.bytes.start;
            } else if existing.bytes.end > lock.bytes.end {
                existing.bytes.start = lock.bytes.end;
            } else {
                return false;
            }
            true
        });
        self.held.extend(split);
        if lock.kind != Kind::Unlock {
            self.held.push(lock);
        }
        Ok(())
    }

    pub(super) fn close(&mut self, table: usize, fd: usize, slot: usize, file: OpenFile) -> bool {
        let identity = File::of(slot, file.object);
        let before = self.held.len();
        self.held
            .retain(|lock| lock.file != identity || lock.owner != Owner::Table(table));
        let mut wake = self.held.len() != before;
        for wait in &mut self.waiters {
            if wait.table == table && wait.fd == fd && !wait.closed {
                wait.closed = true;
                wake = true;
            }
        }
        wake
    }

    // A queued SCM_RIGHTS may outlive every fd referring to this description.
    pub(super) fn release_description(&mut self, slot: usize) -> bool {
        let before = self.held.len();
        self.held
            .retain(|lock| lock.owner != Owner::Description(slot));
        self.held.len() != before
    }

    pub(super) fn discard_waiters(&mut self, pid: usize) {
        self.waiters.retain(|wait| wait.pid != pid);
    }

    fn take_waiter(&mut self, tid: usize) -> Option<Waiter> {
        let index = self.waiters.iter().position(|wait| wait.tid == tid)?;
        Some(self.waiters.remove(index))
    }
}

impl FileState {
    pub(crate) fn cancel_record_lock_wait(&mut self, tid: usize) -> bool {
        self.record_locks.take_waiter(tid).is_some()
    }

    pub(super) fn record_lock<U: User, R: ReadAt>(
        &mut self,
        fs: &mut Ext4<'_, R>,
        fd: usize,
        command: u32,
        arg: usize,
        thread: usize,
    ) -> core::result::Result<usize, IoError> {
        let pid = self.processes[self.active].pid;
        let table = self.table_id();
        let tid = if thread == 0 { pid } else { thread };
        let query = matches!(command, F_GETLK | F_OFD_GETLK);
        let ofd = matches!(command, F_OFD_GETLK | F_OFD_SETLK | F_OFD_SETLKW);
        // LP64 struct flock is 32 bytes, including padding. On GETLK without
        // a conflict, preserve all fields other than l_type.
        let mut bytes = [0; 32];
        let lock = if is_blocking_record_lock(command)
            && let Some(wait) = self.record_locks.take_waiter(tid)
        {
            if wait.closed {
                return Err(EBADF.into());
            }
            wait.lock
        } else {
            let (slot, file) = self.open_file(fd)?;
            U::load(arg, &mut bytes)?;
            if ofd && bytes[24..28] != [0; 4] {
                return Err(EINVAL.into());
            }
            let kind = match i16::from_le_bytes(bytes[..2].try_into().unwrap()) {
                0 => Kind::Read,
                1 => Kind::Write,
                2 if !query => Kind::Unlock,
                _ => return Err(EINVAL.into()),
            };
            let base = match i16::from_le_bytes(bytes[2..4].try_into().unwrap()) {
                0 => 0,
                1 => file.offset,
                2 => match file.object {
                    Object::Node(inode) => self.metadata(fs, inode)?.size,
                    _ => 0,
                },
                _ => return Err(EINVAL.into()),
            };
            let offset = i64::from_le_bytes(bytes[8..16].try_into().unwrap());
            let len = i64::from_le_bytes(bytes[16..24].try_into().unwrap());
            let range = lock_range(base, offset, len)?;
            if !query && matches!((kind, file.flags & 3), (Kind::Read, 1) | (Kind::Write, 0)) {
                return Err(EBADF.into());
            }
            Lock {
                file: File::of(slot, file.object),
                owner: if ofd {
                    Owner::Description(slot)
                } else {
                    Owner::Table(table)
                },
                reporting_pid: if ofd { -1 } else { pid as i32 },
                kind,
                bytes: range,
            }
        };

        if query {
            let kind = if let Some(other) = self.record_locks.conflict(&lock) {
                bytes[2..4].copy_from_slice(&0i16.to_le_bytes()); // SEEK_SET
                bytes[8..16].copy_from_slice(&(other.bytes.start as i64).to_le_bytes());
                let len = if other.bytes.end == END {
                    0
                } else {
                    other.bytes.end - other.bytes.start
                };
                bytes[16..24].copy_from_slice(&(len as i64).to_le_bytes());
                bytes[24..28].copy_from_slice(&other.reporting_pid.to_le_bytes());
                other.kind
            } else {
                Kind::Unlock
            };
            bytes[..2].copy_from_slice(&(kind as i16).to_le_bytes());
            U::store(arg, &bytes)?;
            return Ok(0);
        }

        if lock.kind != Kind::Unlock
            && let Some(other) = self.record_locks.conflict(&lock)
        {
            if !is_blocking_record_lock(command) {
                return Err((-11).into()); // EAGAIN
            }
            if !ofd && self.record_locks.deadlocks(lock.owner, other.owner) {
                return Err((-35).into()); // EDEADLK
            }
            self.record_locks
                .waiters
                .try_reserve(1)
                .map_err(|_| ENOLCK)?;
            self.record_locks.waiters.push(Waiter {
                lock,
                tid,
                pid,
                table,
                fd,
                closed: false,
            });
            return Err(IoError::WouldBlock);
        }
        self.record_locks.update(lock)?;
        self.notify_lock_release();
        Ok(0)
    }
}

pub(super) fn is_record_lock(command: u32) -> bool {
    matches!(
        command,
        F_GETLK | F_SETLK | F_SETLKW | F_OFD_GETLK | F_OFD_SETLK | F_OFD_SETLKW
    )
}

pub(crate) fn is_blocking_record_lock(command: u32) -> bool {
    matches!(command, F_SETLKW | F_OFD_SETLKW)
}

fn lock_range(base: u64, offset: i64, len: i64) -> Result<Range<u64>> {
    let start = i128::from(base) + i128::from(offset);
    if start < 0 {
        return Err(EINVAL);
    }
    if start >= i128::from(END) {
        return Err(-75); // EOVERFLOW
    }
    if len < 0 {
        let lower = start + i128::from(len);
        if lower < 0 {
            return Err(EINVAL);
        }
        return Ok(lower as u64..start as u64);
    }
    let end = if len == 0 {
        i128::from(END)
    } else {
        start + i128::from(len)
    };
    if end > i128::from(END) {
        return Err(-75);
    }
    Ok(start as u64..end as u64)
}
