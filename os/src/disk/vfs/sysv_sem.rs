// SPDX-License-Identifier: GPL-3.0-only
//! System V semaphore sets shared by the RV64 and LA64 disk suites.
//! One namespace per suite run, independent of file tables and process lifetime.
//! ABI checked against Linux 6.8.12 UAPI (linux/{ipc,sem}.h and
//! asm-generic/{ipcbuf,sembuf}.h) and the bundled musl LP64 layouts.
//! Only immediate operations are supported. No wait queues or undo lists.
use super::{
    E2BIG, EAGAIN, EEXIST, EFAULT, EINVAL, ENOENT, ENOMEM, ERANGE, FileState, Result, User,
};
use crate::linux_credentials::{CAP_SYS_ADMIN, Credentials};
use alloc::vec::Vec;

const EPERM: isize = -1;
const EACCES: isize = -13;
const EFBIG: isize = -27;
const ENOSPC: isize = -28;
const EOPNOTSUPP: isize = -95;

const IPC_PRIVATE: i32 = 0;
const IPC_CREAT: u32 = 0o1000;
const IPC_EXCL: u32 = 0o2000;
const IPC_NOWAIT: u16 = 0o4000;
const SEM_UNDO: u16 = 0x1000;
const IPC_RMID: u32 = 0;
const IPC_SET: u32 = 1;
const IPC_STAT: u32 = 2;
const GETPID: u32 = 11;
const GETVAL: u32 = 12;
const GETALL: u32 = 13;
const GETNCNT: u32 = 14;
const GETZCNT: u32 = 15;
const SETVAL: u32 = 16;
const SETALL: u32 = 17;
const READ: u32 = 4;
const ALTER: u32 = 2;
// The shared credential policy does not currently grant this capability.
const CAP_IPC_OWNER: u64 = 1 << 15;
const SEMVMX: u16 = 32767;
const SEMOPM: usize = 500;
const SEMMSL: usize = 32000;
// Keep the namespace bounded even when creators exit without IPC_RMID.
const MAX_SETS: usize = 1024;
const MAX_SEMS: usize = 65536;

#[derive(Clone, Copy, Default)]
struct Semaphore {
    value: u16,
    pid: u32,
}

struct Set {
    id: i32,
    key: i32,
    uid: u32,
    gid: u32,
    cuid: u32,
    cgid: u32,
    mode: u32,
    otime: i64,
    ctime: i64,
    sems: Vec<Semaphore>,
}

pub(super) struct Namespace {
    next_id: i32,
    sets: Vec<Set>,
}

impl Namespace {
    pub(super) const fn new() -> Self {
        Self {
            next_id: 0,
            sets: Vec::new(),
        }
    }

    fn get(
        &mut self,
        key: i32,
        count: usize,
        flags: u32,
        cred: &Credentials,
        now: i64,
    ) -> Result<usize> {
        if count > SEMMSL {
            return Err(EINVAL);
        }
        if key != IPC_PRIVATE {
            if let Some(set) = self.sets.iter().find(|s| s.key == key) {
                if flags & IPC_CREAT != 0 && flags & IPC_EXCL != 0 {
                    return Err(EEXIST);
                }
                if count > set.sems.len() {
                    return Err(EINVAL);
                }
                set.check(cred, (flags | flags >> 3 | flags >> 6) & 7)?;
                return Ok(set.id as usize);
            }
            if flags & IPC_CREAT == 0 {
                return Err(ENOENT);
            }
        }
        if count == 0 {
            return Err(EINVAL);
        }
        if self.sets.len() >= MAX_SETS
            || self.sets.iter().map(|s| s.sems.len()).sum::<usize>() + count > MAX_SEMS
        {
            return Err(ENOSPC);
        }
        // Never redirect a stale id to a new set, even on recreation with the same key.
        let id = self.next_id;
        let next = id.checked_add(1).ok_or(ENOSPC)?;
        let mut sems = Vec::new();
        sems.try_reserve_exact(count).map_err(|_| ENOMEM)?;
        sems.resize(count, Semaphore::default());
        self.sets.try_reserve(1).map_err(|_| ENOMEM)?;
        self.sets.push(Set {
            id,
            key,
            uid: cred.uid.effective,
            gid: cred.gid.effective,
            cuid: cred.uid.effective,
            cgid: cred.gid.effective,
            mode: flags & 0o777,
            otime: 0,
            ctime: now,
            sems,
        });
        self.next_id = next;
        Ok(id as usize)
    }
}

impl Set {
    fn owner(&self, cred: &Credentials) -> bool {
        cred.uid.effective == self.uid || cred.uid.effective == self.cuid
    }

    fn check(&self, cred: &Credentials, need: u32) -> Result<()> {
        let in_group = |gid| cred.gid.fs == gid || cred.groups().contains(&gid);
        let granted = if self.owner(cred) {
            self.mode >> 6
        } else if in_group(self.gid) || in_group(self.cgid) {
            self.mode >> 3
        } else {
            self.mode
        };
        if granted & need == need || cred.capable(CAP_IPC_OWNER) {
            Ok(())
        } else {
            Err(EACCES)
        }
    }

    fn stat<U: User>(&self, addr: usize) -> Result<()> {
        let mut bytes = [0u8; 88];
        bytes[..4].copy_from_slice(&self.key.to_le_bytes());
        bytes[4..8].copy_from_slice(&self.uid.to_le_bytes());
        bytes[8..12].copy_from_slice(&self.gid.to_le_bytes());
        bytes[12..16].copy_from_slice(&self.cuid.to_le_bytes());
        bytes[16..20].copy_from_slice(&self.cgid.to_le_bytes());
        bytes[20..24].copy_from_slice(&self.mode.to_le_bytes());
        bytes[24..26].copy_from_slice(&((self.id >> 15) as u16).to_le_bytes());
        bytes[48..56].copy_from_slice(&self.otime.to_le_bytes());
        bytes[56..64].copy_from_slice(&self.ctime.to_le_bytes());
        bytes[64..72].copy_from_slice(&self.sems.len().to_le_bytes());
        copy_out::<U>(addr, &bytes)
    }

    fn set_permissions<U: User>(&mut self, addr: usize, now: i64) -> Result<()> {
        let mut bytes = [0u8; 88];
        copy_in::<U>(addr, &mut bytes)?;
        let uid = u32::from_le_bytes(bytes[4..8].try_into().unwrap());
        let gid = u32::from_le_bytes(bytes[8..12].try_into().unwrap());
        if uid == u32::MAX || gid == u32::MAX {
            return Err(EINVAL);
        }
        self.uid = uid;
        self.gid = gid;
        self.mode = u32::from_le_bytes(bytes[20..24].try_into().unwrap()) & 0o777;
        self.ctime = now;
        Ok(())
    }

    fn all<U: User>(&mut self, cmd: u32, arg: usize, pid: u32, now: i64) -> Result<usize> {
        let mut bytes = scratch(self.sems.len() * 2)?;
        if cmd == GETALL {
            for (dst, sem) in bytes.as_chunks_mut::<2>().0.iter_mut().zip(&self.sems) {
                dst.copy_from_slice(&sem.value.to_le_bytes());
            }
            copy_out::<U>(arg, &bytes)?;
        } else {
            copy_in::<U>(arg, &mut bytes)?;
            let values = bytes
                .as_chunks::<2>()
                .0
                .iter()
                .copied()
                .map(u16::from_le_bytes);
            if values.clone().any(|v| v > SEMVMX) {
                return Err(ERANGE);
            }
            for (sem, value) in self.sems.iter_mut().zip(values) {
                *sem = Semaphore { value, pid };
            }
            self.ctime = now;
        }
        Ok(0)
    }

    fn control<U: User>(
        &mut self,
        index: usize,
        cmd: u32,
        arg: usize,
        pid: u32,
        now: i64,
    ) -> Result<usize> {
        match cmd {
            IPC_SET => return self.set_permissions::<U>(arg, now).map(|_| 0),
            IPC_STAT => return self.stat::<U>(arg).map(|_| 0),
            GETALL | SETALL => return self.all::<U>(cmd, arg, pid, now),
            _ => {}
        }
        let sem = self.sems.get_mut(index).ok_or(EINVAL)?;
        match cmd {
            GETVAL => Ok(usize::from(sem.value)),
            GETPID => Ok(sem.pid as usize),
            SETVAL => {
                let value = arg as i32;
                if !(0..=i32::from(SEMVMX)).contains(&value) {
                    return Err(ERANGE);
                }
                sem.value = value as u16;
                sem.pid = pid;
                self.ctime = now;
                Ok(0)
            }
            _ => Err(EINVAL),
        }
    }

    fn operate<U: User>(
        &mut self,
        args: [usize; 6],
        timeout: usize,
        cred: &Credentials,
        pid: u32,
        now: i64,
    ) -> Result<usize> {
        let count = args[2] as u32 as usize;
        if count == 0 {
            return Err(EINVAL);
        }
        if count > SEMOPM {
            return Err(E2BIG);
        }
        let mut bytes = scratch(count * 6)?;
        copy_in::<U>(args[1], &mut bytes)?;
        let poll = FileState::poll_timeout::<U>(timeout)?.is_some_and(|d| d.is_zero());
        let ops = bytes.as_chunks::<6>().0.iter().map(|b| {
            (
                usize::from(u16::from_le_bytes([b[0], b[1]])),
                i32::from(i16::from_le_bytes([b[2], b[3]])),
                u16::from_le_bytes([b[4], b[5]]),
            )
        });
        let mut need = READ;
        for (index, delta, flags) in ops.clone() {
            if index >= self.sems.len() {
                return Err(EFBIG);
            }
            if flags & SEM_UNDO != 0 {
                return Err(EOPNOTSUPP);
            }
            if flags & !IPC_NOWAIT != 0 {
                return Err(EINVAL);
            }
            if delta != 0 {
                need = ALTER;
            }
        }
        self.check(cred, need)?;

        // With exclusive FileState access there are no intervening observations.
        // Apply in order (including repeated indices), reversing just the completed
        // prefix on failure. No user accesses or allocations inside this section.
        for (i, (index, delta, flags)) in ops.clone().enumerate() {
            let next = i32::from(self.sems[index].value) + delta;
            let error = if next < 0 || (delta == 0 && next != 0) {
                if poll || flags & IPC_NOWAIT != 0 {
                    EAGAIN
                } else {
                    EOPNOTSUPP
                }
            } else if next > i32::from(SEMVMX) {
                ERANGE
            } else {
                self.sems[index].value = next as u16;
                continue;
            };
            for (prior, change, _) in ops.clone().take(i).rev() {
                let value = &mut self.sems[prior].value;
                *value = (i32::from(*value) - change) as u16;
            }
            return Err(error);
        }
        for (index, _, _) in ops {
            self.sems[index].pid = pid;
        }
        self.otime = now;
        Ok(0)
    }
}

fn scratch(len: usize) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    bytes.try_reserve_exact(len).map_err(|_| ENOMEM)?;
    bytes.resize(len, 0);
    Ok(bytes)
}

fn copy_in<U: User>(addr: usize, bytes: &mut [u8]) -> Result<()> {
    if addr == 0 || addr.checked_add(bytes.len()).is_none() {
        return Err(EFAULT);
    }
    U::load(addr, bytes)
}

fn copy_out<U: User>(addr: usize, bytes: &[u8]) -> Result<()> {
    if addr == 0 || addr.checked_add(bytes.len()).is_none() || !U::check(addr, bytes.len(), true) {
        return Err(EFAULT);
    }
    U::store(addr, bytes)
}

impl FileState {
    pub(super) fn semaphore_call<U: User>(&mut self, id: usize, args: [usize; 6]) -> Result<usize> {
        let [a, b, c, d, _, _] = args;
        let now = U::realtime().map_or(0, |t| t.0);
        let cred = &self.credentials;
        let pid = self.processes[self.active].pid as u32;
        if id == 190 {
            return self
                .semaphores
                .get(a as i32, b as u32 as usize, c as u32, cred, now);
        }
        let cmd = c as u32;
        // IPC_INFO, SEM_STAT, SEM_INFO, SEM_STAT_ANY and waiter counts
        // need namespace enumeration or wait queues, outside this subset.
        if id == 191 && matches!(cmd, 3 | GETNCNT | GETZCNT | 18..=20) {
            return Err(EOPNOTSUPP);
        }
        let sets = &mut self.semaphores.sets;
        let index = sets.iter().position(|s| s.id == a as i32).ok_or(EINVAL)?;
        let set = &mut sets[index];
        if id == 192 || id == 193 {
            let timeout = if id == 192 { d } else { 0 };
            return set.operate::<U>(args, timeout, cred, pid, now);
        }
        match cmd {
            IPC_RMID | IPC_SET => {
                if !set.owner(cred) && !cred.capable(CAP_SYS_ADMIN) {
                    return Err(EPERM);
                }
                if cmd == IPC_RMID {
                    sets.swap_remove(index);
                    return Ok(0);
                }
            }
            IPC_STAT | GETVAL | GETPID | GETALL => set.check(cred, READ)?,
            SETVAL | SETALL => set.check(cred, ALTER)?,
            _ => return Err(EINVAL),
        }
        set.control::<U>(b as u32 as usize, cmd, d, pid, now)
    }
}
