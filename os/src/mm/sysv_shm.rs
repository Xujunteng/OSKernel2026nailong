// SPDX-License-Identifier: GPL-3.0-only
//! System V shared memory namespace for the RV Linux disk suite.
//! A live key holds its segment until IPC_RMID. After removal only attached
//! address spaces keep the pages alive, and a new segment can reuse the key.
use super::frame_allocator::{alloc_shared_anon, free_frames};
use super::{FrameTracker, PhysPageNum};
use crate::config::PAGE_SIZE;
use crate::sync::UPSafeCell;
use alloc::sync::{Arc, Weak};
use alloc::vec::Vec;

const IPC_CREAT: usize = 0o1000;
const IPC_EXCL: usize = 0o2000;
const SHM_HUGETLB: usize = 0o4000;
const SHM_DEST: u32 = 0o1000;
const SHM_RDONLY: usize = 0o10000;
const SHM_EXEC: usize = 0o100000;
const EINVAL: isize = -22;
const ENOMEM: isize = -12;
const EACCES: isize = -13;

fn seconds() -> u64 {
    crate::timer::realtime_ns() / 1_000_000_000
}

fn current_pid() -> Option<u32> {
    crate::task::current_task().map(|task| task.tgid() as u32)
}

struct Metadata {
    key: i32,
    uid: u32,
    gid: u32,
    mode: u32,
    nattch: usize,
    atime: u64,
    dtime: u64,
    ctime: u64,
    last_pid: u32,
}

struct Segment {
    id: i32,
    size: usize,
    creator: u32,
    frames: Vec<FrameTracker>,
    meta: UPSafeCell<Metadata>,
}

impl Segment {
    fn key(&self) -> i32 {
        self.meta.exclusive_access().key
    }

    fn require(&self, permissions: u32) -> Result<(), isize> {
        // All suite processes have the same effective UID and GID, and do not
        // hold CAP_IPC_OWNER. Select owner permission bits for these segments.
        let owner = (self.meta.exclusive_access().mode >> 6) & 7;
        if permissions & !owner == 0 {
            Ok(())
        } else {
            Err(EACCES)
        }
    }

    fn status(&self) -> [u8; 112] {
        // RV64 asm-generic ipc64_perm + shmid64_ds. Reserved fields are zero.
        let meta = self.meta.exclusive_access();
        let mut buf = [0; 112];
        buf[0..4].copy_from_slice(&meta.key.to_le_bytes());
        let uid = (super::SUITE_UID as u32).to_le_bytes();
        let gid = (super::SUITE_GID as u32).to_le_bytes();
        buf[4..8].copy_from_slice(&meta.uid.to_le_bytes());
        buf[8..12].copy_from_slice(&meta.gid.to_le_bytes());
        buf[12..16].copy_from_slice(&uid);
        buf[16..20].copy_from_slice(&gid);
        buf[20..24].copy_from_slice(&meta.mode.to_le_bytes());
        buf[48..56].copy_from_slice(&self.size.to_le_bytes());
        buf[56..64].copy_from_slice(&meta.atime.to_le_bytes());
        buf[64..72].copy_from_slice(&meta.dtime.to_le_bytes());
        buf[72..80].copy_from_slice(&meta.ctime.to_le_bytes());
        buf[80..84].copy_from_slice(&self.creator.to_le_bytes());
        buf[84..88].copy_from_slice(&meta.last_pid.to_le_bytes());
        buf[88..96].copy_from_slice(&meta.nattch.to_le_bytes());
        buf
    }
}

// The ID lookup survives RMID while an address space still holds the segment.
enum Entry {
    Live(Arc<Segment>),
    Removed(Weak<Segment>),
}

impl Entry {
    fn segment(&self) -> Option<Arc<Segment>> {
        match self {
            Self::Live(seg) => Some(Arc::clone(seg)),
            Self::Removed(seg) => seg
                .upgrade()
                .filter(|s| s.meta.exclusive_access().nattch != 0),
        }
    }
}

struct Namespace {
    next_id: i32,
    entries: Vec<Entry>,
}

// SAFETY: only one hart runs disk-suite syscalls; no user access or scheduler
// call is made while the table is borrowed.
static NAMESPACE: UPSafeCell<Namespace> = unsafe {
    UPSafeCell::new(Namespace {
        next_id: 0,
        entries: Vec::new(),
    })
};

impl Namespace {
    fn lookup(&self, id: i32) -> Result<Arc<Segment>, isize> {
        self.entries
            .iter()
            .filter_map(Entry::segment)
            .find(|s| s.id == id)
            .ok_or(EINVAL)
    }

    fn get(&mut self, key: i32, size: usize, flags: usize) -> Result<isize, isize> {
        self.entries
            .retain(|entry| !matches!(entry, Entry::Removed(seg) if seg.strong_count() == 0));
        if key != 0 {
            for entry in &self.entries {
                if let Entry::Live(seg) = entry
                    && seg.key() == key
                {
                    if flags & (IPC_CREAT | IPC_EXCL) == IPC_CREAT | IPC_EXCL {
                        return Err(-17);
                    }
                    if size > seg.size {
                        return Err(EINVAL);
                    }
                    let bits = flags as u32;
                    seg.require((bits | (bits >> 3) | (bits >> 6)) & 7)?;
                    return Ok(seg.id as isize);
                }
            }
            if flags & IPC_CREAT == 0 {
                return Err(-2);
            }
        }
        if size == 0 {
            return Err(EINVAL);
        }
        if flags & SHM_HUGETLB != 0 {
            return Err(-95);
        }
        let next_id = self.next_id.checked_add(1).ok_or(-28isize)?;
        // Linux SHMMNI. The physical allocator bounds the total resident pages.
        if self.entries.len() >= 4096 {
            return Err(-28);
        }
        let count = size.div_ceil(PAGE_SIZE);
        if count > free_frames() {
            return Err(ENOMEM);
        }
        self.entries.try_reserve(1).map_err(|_| ENOMEM)?;
        let mut frames = Vec::new();
        frames.try_reserve_exact(count).map_err(|_| ENOMEM)?;
        for _ in 0..count {
            frames.push(alloc_shared_anon().ok_or(ENOMEM)?);
        }
        let id = self.next_id;
        // SAFETY: segment metadata is accessed only by the single disk-suite hart.
        let meta = unsafe {
            UPSafeCell::new(Metadata {
                key,
                uid: super::SUITE_UID as u32,
                gid: super::SUITE_GID as u32,
                mode: (flags & 0o777) as u32,
                nattch: 0,
                atime: 0,
                dtime: 0,
                ctime: seconds(),
                last_pid: 0,
            })
        };
        let creator = current_pid().expect("shmget from current task");
        self.entries.push(Entry::Live(Arc::new(Segment {
            id,
            size,
            creator,
            frames,
            meta,
        })));
        self.next_id = next_id;
        Ok(id as isize)
    }

    fn remove(&mut self, id: i32) -> Result<(), isize> {
        for entry in &mut self.entries {
            if let Some(segment) = entry.segment()
                && id == segment.id
            {
                let mut m = segment.meta.exclusive_access();
                m.key = 0;
                m.mode |= SHM_DEST;
                *entry = Entry::Removed(Arc::downgrade(&segment));
                return Ok(());
            }
        }
        Err(EINVAL)
    }
}

/// A provisional handle does not publish an attach if VM preflight fails.
pub(super) struct Attachment {
    segment: Arc<Segment>,
    owner: u32,
    active: bool,
}

/// A futex key can outlive its VMA. Pin the segment independently of its
/// attachment count, so a recycled physical frame cannot match an old waiter.
#[derive(Clone)]
pub(super) struct SegmentPage {
    pub(super) ppn: PhysPageNum,
    _segment: Arc<Segment>,
}

impl Attachment {
    pub(super) fn pages(&self) -> impl ExactSizeIterator<Item = SegmentPage> + '_ {
        self.segment.frames.iter().map(|frame| SegmentPage {
            ppn: frame.ppn,
            _segment: Arc::clone(&self.segment),
        })
    }

    fn record_attach(&mut self, operator: u32) {
        debug_assert!(!self.active);
        self.active = true;
        let mut m = self.segment.meta.exclusive_access();
        m.nattch += 1;
        m.atime = seconds();
        m.last_pid = operator;
    }

    pub(super) fn activate(&mut self) {
        self.record_attach(self.owner);
    }

    /// fork installs the child's VMA while the parent is still the caller.
    /// Later teardown, including implicit detach on exit, belongs to the child.
    pub(super) fn inherit(&self, child_pid: usize) -> Self {
        debug_assert!(self.active);
        let mut child = Self {
            segment: Arc::clone(&self.segment),
            owner: child_pid as u32,
            active: false,
        };
        child.record_attach(self.owner);
        child
    }
}

impl Drop for Attachment {
    fn drop(&mut self) {
        if self.active {
            let mut m = self.segment.meta.exclusive_access();
            m.nattch -= 1;
            m.dtime = seconds();
            m.last_pid = self.owner;
        }
    }
}

pub(super) fn attachment(id: i32, flags: usize) -> Result<Attachment, isize> {
    let segment = NAMESPACE.exclusive_access().lookup(id)?;
    let perms = if flags & SHM_RDONLY != 0 { 4 } else { 6 };
    segment.require(perms | u32::from(flags & SHM_EXEC != 0))?;
    Ok(Attachment {
        segment,
        owner: current_pid().expect("shmat from current task"),
        active: false,
    })
}

pub(crate) fn get(key: i32, size: usize, flags: usize) -> isize {
    NAMESPACE
        .exclusive_access()
        .get(key, size, flags)
        .unwrap_or_else(|e| e)
}

pub(crate) fn control(id: i32, cmd: usize, addr: usize) -> isize {
    fn operation(id: i32, cmd: usize, addr: usize) -> Result<(), isize> {
        match cmd as i32 {
            0 => NAMESPACE.exclusive_access().remove(id), // IPC_RMID
            1 => {
                // IPC_SET
                let segment = NAMESPACE.exclusive_access().lookup(id)?;
                let mut buf = [0; 112];
                super::copy_from_user(
                    crate::task::current_user_token(),
                    addr as *const u8,
                    &mut buf,
                )
                .ok_or(-14isize)?;
                let field =
                    |offset| u32::from_le_bytes(buf[offset..offset + 4].try_into().unwrap());
                let (uid, gid) = (field(4), field(8));
                if uid == u32::MAX || gid == u32::MAX {
                    return Err(EINVAL);
                }
                let mut meta = segment.meta.exclusive_access();
                meta.uid = uid;
                meta.gid = gid;
                meta.mode = (meta.mode & !0o777) | (field(20) & 0o777);
                meta.ctime = seconds();
                Ok(())
            }
            2 => {
                // IPC_STAT
                let segment = NAMESPACE.exclusive_access().lookup(id)?;
                segment.require(4)?;
                super::copy_to_user(
                    crate::task::current_user_token(),
                    addr as *mut u8,
                    &segment.status(),
                )
                .ok_or(-14isize)
            }
            _ => Err(EINVAL),
        }
    }
    operation(id, cmd, addr).map_or_else(|e| e, |()| 0)
}
