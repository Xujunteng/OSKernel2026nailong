// SPDX-License-Identifier: GPL-3.0-only
//! Linux fanotify descriptors (fanotify_init, fanotify_mark).
use super::pipe::{IoError, IoResult};
use super::{
    AT_FDCWD, EAGAIN, EBADF, EFAULT, EINVAL, ENFILE, ENOMEM, ENOTDIR, Ext4, FileState, MAX_PATH,
    Metadata, O_APPEND, O_CLOEXEC, O_DIRECT, O_DSYNC, O_LARGEFILE, O_NOATIME, O_NONBLOCK, O_PATH,
    O_SYNC, Object, OpenName, POLLIN, POLLRDNORM, PathRef, ReadAt, Result, User,
};
use alloc::collections::VecDeque;
use alloc::vec::Vec;

const HANDLE_BYTES: usize = 16;

const SLOTS: usize = 32;
pub(super) const FIRST_INODE: u32 = super::inotify::FIRST_INODE - SLOTS as u32;

// Event bits
pub(super) const FAN_ACCESS: u64 = 0x0000_0001;
pub(super) const FAN_MODIFY: u64 = 0x0000_0002;
pub(super) const FAN_ATTRIB: u64 = 0x0000_0004;
pub(super) const FAN_CLOSE_WRITE: u64 = 0x0000_0008;
pub(super) const FAN_CLOSE_NOWRITE: u64 = 0x0000_0010;
pub(super) const FAN_OPEN: u64 = 0x0000_0020;
pub(super) const FAN_MOVED_FROM: u64 = 0x0000_0040;
pub(super) const FAN_MOVED_TO: u64 = 0x0000_0080;
pub(super) const FAN_CREATE: u64 = 0x0000_0100;
pub(super) const FAN_DELETE: u64 = 0x0000_0200;
pub(super) const FAN_DELETE_SELF: u64 = 0x0000_0400;
pub(super) const FAN_MOVE_SELF: u64 = 0x0000_0800;
pub(super) const FAN_OPEN_EXEC: u64 = 0x0000_1000;
const FAN_Q_OVERFLOW: u64 = 0x0000_4000;
const FAN_OPEN_PERM: u64 = 0x0001_0000;
const FAN_ACCESS_PERM: u64 = 0x0002_0000;
const FAN_OPEN_EXEC_PERM: u64 = 0x0004_0000;
const FAN_EVENT_ON_CHILD: u64 = 0x0800_0000;
const FAN_RENAME: u64 = 0x1000_0000;
const FAN_ONDIR: u64 = 0x4000_0000;

const FAN_PERM_EVENTS: u64 = FAN_OPEN_PERM | FAN_ACCESS_PERM | FAN_OPEN_EXEC_PERM;
const FAN_DIR_ONLY_EVENTS: u64 =
    FAN_CREATE | FAN_DELETE | FAN_MOVED_FROM | FAN_MOVED_TO | FAN_RENAME;
const FAN_FID_ONLY_EVENTS: u64 = FAN_DIR_ONLY_EVENTS | FAN_ATTRIB | FAN_DELETE_SELF | FAN_MOVE_SELF;
const FAN_ALL_VALID_EVENTS: u64 = FAN_ACCESS
    | FAN_MODIFY
    | FAN_ATTRIB
    | FAN_CLOSE_WRITE
    | FAN_CLOSE_NOWRITE
    | FAN_OPEN
    | FAN_MOVED_FROM
    | FAN_MOVED_TO
    | FAN_CREATE
    | FAN_DELETE
    | FAN_DELETE_SELF
    | FAN_MOVE_SELF
    | FAN_OPEN_EXEC
    | FAN_PERM_EVENTS
    | FAN_EVENT_ON_CHILD
    | FAN_RENAME
    | FAN_ONDIR;

// Init flags
const FAN_CLOEXEC: u32 = 0x0000_0001;
const FAN_NONBLOCK: u32 = 0x0000_0002;
const FAN_CLASS_NOTIF: u32 = 0x0000_0000;
const FAN_CLASS_CONTENT: u32 = 0x0000_0004;
const FAN_CLASS_PRE_CONTENT: u32 = 0x0000_0008;
const FAN_ALL_CLASS_BITS: u32 = FAN_CLASS_CONTENT | FAN_CLASS_PRE_CONTENT;
const FAN_UNLIMITED_QUEUE: u32 = 0x0000_0010;
const FAN_UNLIMITED_MARKS: u32 = 0x0000_0020;
const FAN_ENABLE_AUDIT: u32 = 0x0000_0040;
const FAN_REPORT_PIDFD: u32 = 0x0000_0080;
const FAN_REPORT_TID: u32 = 0x0000_0100;
const FAN_REPORT_FID: u32 = 0x0000_0200;
const FAN_REPORT_DIR_FID: u32 = 0x0000_0400;
const FAN_REPORT_NAME: u32 = 0x0000_0800;
const FAN_REPORT_TARGET_FID: u32 = 0x0000_1000;
const FAN_REPORT_FD_ERROR: u32 = 0x0000_2000;
const FAN_ALL_INIT_KNOWN: u32 = FAN_CLOEXEC
    | FAN_NONBLOCK
    | FAN_ALL_CLASS_BITS
    | FAN_UNLIMITED_QUEUE
    | FAN_UNLIMITED_MARKS
    | FAN_ENABLE_AUDIT
    | FAN_REPORT_PIDFD
    | FAN_REPORT_TID
    | FAN_REPORT_FID
    | FAN_REPORT_DIR_FID
    | FAN_REPORT_NAME
    | FAN_REPORT_TARGET_FID
    | FAN_REPORT_FD_ERROR;

// Mark flags
const FAN_MARK_ADD: u32 = 0x0000_0001;
const FAN_MARK_REMOVE: u32 = 0x0000_0002;
const FAN_MARK_DONT_FOLLOW: u32 = 0x0000_0004;
const FAN_MARK_ONLYDIR: u32 = 0x0000_0008;
const FAN_MARK_MOUNT: u32 = 0x0000_0010;
const FAN_MARK_IGNORED_MASK: u32 = 0x0000_0020;
const FAN_MARK_IGNORED_SURV_MODIFY: u32 = 0x0000_0040;
const FAN_MARK_FLUSH: u32 = 0x0000_0080;
const FAN_MARK_FILESYSTEM: u32 = 0x0000_0100;
const FAN_MARK_EVICTABLE: u32 = 0x0000_0200;
const FAN_MARK_IGNORE: u32 = 0x0000_0400;
const FAN_MARK_ALL_KNOWN: u32 = FAN_MARK_ADD
    | FAN_MARK_REMOVE
    | FAN_MARK_DONT_FOLLOW
    | FAN_MARK_ONLYDIR
    | FAN_MARK_MOUNT
    | FAN_MARK_IGNORED_MASK
    | FAN_MARK_IGNORED_SURV_MODIFY
    | FAN_MARK_FLUSH
    | FAN_MARK_FILESYSTEM
    | FAN_MARK_EVICTABLE
    | FAN_MARK_IGNORE;

const FAN_EVENT_INFO_TYPE_FID: u8 = 1;
const FAN_EVENT_INFO_TYPE_DFID_NAME: u8 = 2;
const FAN_EVENT_INFO_TYPE_DFID: u8 = 3;

const METADATA_LEN: usize = 24;
const DEFAULT_MAX_QUEUED: usize = 16384;
const DEFAULT_MAX_MARKS: usize = 8192;

#[derive(Clone, Copy, PartialEq, Eq)]
enum MarkTarget {
    Inode(u32),
    Mount(u32),
    Filesystem(u32),
}

#[derive(Clone, Copy)]
struct Mark {
    target: MarkTarget,
    filesystem: u32,
    mask: u64,
    ignored_mask: u64,
    surv_modify: bool,
    ignore_ondir: bool,
}

#[derive(Clone)]
struct FanEvent {
    waiter: Option<usize>,
    inode: u32,
    parent: u32,
    mount: u32,
    fsid: u64,
    generation: u32,
    parent_generation: u32,
    mask: u64,
    pid: i32,
    name: Vec<u8>,
}

impl FanEvent {
    fn is_overflow(&self) -> bool {
        self.mask == FAN_Q_OVERFLOW && self.inode == 0
    }

    fn reported_fid(&self, init_flags: u32) -> (u32, u32) {
        let report_dfid = init_flags & FAN_REPORT_DIR_FID != 0;
        if !report_dfid && self.mask & FAN_DIR_ONLY_EVENTS != 0 && self.parent != 0 {
            (self.parent, self.parent_generation)
        } else {
            (self.inode, self.generation)
        }
    }

    fn encoded_len(&self, init_flags: u32) -> usize {
        if self.is_overflow() {
            return METADATA_LEN;
        }
        let mut total = METADATA_LEN;
        let report_fid = init_flags & FAN_REPORT_FID != 0;
        let report_dfid = init_flags & FAN_REPORT_DIR_FID != 0;
        let report_name = init_flags & FAN_REPORT_NAME != 0;
        if report_dfid {
            let name_bytes = if report_name { self.name.len() + 1 } else { 0 };
            // hdr(4) + fsid(8) + file_handle(8 + 16) + optional name, 4-byte aligned.
            let rec = (4 + 8 + 8 + HANDLE_BYTES + name_bytes).next_multiple_of(4);
            total += rec;
        }
        if report_fid && (!report_dfid || self.inode != self.parent) {
            let rec = (4 + 8 + 8 + HANDLE_BYTES).next_multiple_of(4);
            total += rec;
        }
        total.next_multiple_of(8)
    }
}

#[derive(PartialEq, Eq)]
enum Decision {
    Queued,
    Delivered(i32),
    Allow,
    Deny,
}

// One outstanding read per task per group. Event fds can be reused before
// an answer, so retain delivery order and keep the reader's identity separate.
struct Permission {
    group: usize,
    tid: usize,
    slot: usize,
    inode: u32,
    state: Decision,
}

struct Instance {
    used: bool,
    init_flags: u32,
    event_f_flags: usize,
    read_epoch: u64,
    marks: Vec<Mark>,
    queue: VecDeque<FanEvent>,
}

impl Instance {
    const EMPTY: Self = Self {
        used: false,
        init_flags: 0,
        event_f_flags: 0,
        read_epoch: 0,
        marks: Vec::new(),
        queue: VecDeque::new(),
    };

    fn is_fid_mode(&self) -> bool {
        self.init_flags & (FAN_REPORT_FID | FAN_REPORT_DIR_FID) != 0
    }

    fn push_event(&mut self, event: FanEvent) -> bool {
        // 权限事件各自对应一个等待答复的请求。即使目标相同也不能只留下
        // 一份通知，否则其中一个等待者将失去对应的答复。
        let can_merge = event.waiter.is_none()
            && !event.is_overflow()
            && self.init_flags & (FAN_REPORT_DIR_FID | FAN_REPORT_NAME) == 0
            && event.mask & FAN_DELETE_SELF == 0;
        if can_merge {
            let new_fid = event.reported_fid(self.init_flags);
            let new_ondir = event.mask & FAN_ONDIR;
            for existing in self.queue.iter_mut().rev().take(128) {
                if existing.waiter.is_some()
                    || existing.is_overflow()
                    || existing.mask & FAN_DELETE_SELF != 0
                {
                    continue;
                }
                if existing.pid == event.pid
                    && existing.fsid == event.fsid
                    && existing.reported_fid(self.init_flags) == new_fid
                    && (existing.mask & FAN_ONDIR) == new_ondir
                {
                    existing.mask |= event.mask;
                    self.read_epoch = self.read_epoch.wrapping_add(1);
                    return false;
                }
            }
        }
        let unlimited = self.init_flags & FAN_UNLIMITED_QUEUE != 0;
        if !unlimited && self.queue.len() >= DEFAULT_MAX_QUEUED {
            if self.queue.back().is_none_or(|back| !back.is_overflow()) {
                let _ = self.queue.try_reserve(1);
                self.queue.push_back(FanEvent {
                    waiter: None,
                    inode: 0,
                    parent: 0,
                    mount: 0,
                    fsid: 0,
                    generation: 0,
                    parent_generation: 0,
                    mask: FAN_Q_OVERFLOW,
                    pid: 0,
                    name: Vec::new(),
                });
                self.read_epoch = self.read_epoch.wrapping_add(1);
                return true;
            }
            return false;
        }
        if self.queue.try_reserve(1).is_err() {
            return false;
        }
        self.queue.push_back(event);
        self.read_epoch = self.read_epoch.wrapping_add(1);
        true
    }
}

pub(super) struct Fanotifies {
    slots: [Instance; SLOTS],
    mark_count: usize,
    pending: Vec<Permission>,
}

impl Fanotifies {
    pub(super) const fn new() -> Self {
        Self {
            slots: [const { Instance::EMPTY }; SLOTS],
            mark_count: 0,
            pending: Vec::new(),
        }
    }

    pub(super) fn reset(&mut self) {
        for slot in &mut self.slots {
            *slot = Instance::EMPTY;
        }
        self.mark_count = 0;
        self.pending.clear();
    }

    pub(super) fn has_marks(&self) -> bool {
        self.mark_count != 0
    }

    // A listener can answer a permission event and remove its last mark
    // before the blocked reader retries. The decision still binds.
    pub(super) fn guards_access(&self) -> bool {
        self.has_marks() || !self.pending.is_empty()
    }

    pub(super) fn open(&mut self, init_flags: u32, event_f_flags: usize) -> Result<usize> {
        let index = self
            .slots
            .iter()
            .position(|slot| !slot.used)
            .ok_or(ENFILE)?;
        self.slots[index].used = true;
        self.slots[index].init_flags = init_flags;
        self.slots[index].event_f_flags = event_f_flags;
        self.slots[index].read_epoch = 0;
        self.slots[index].marks.clear();
        self.slots[index].queue.clear();
        Ok(index)
    }

    #[allow(dead_code)]
    pub(super) fn read_epoch(&self, index: usize) -> u64 {
        self.slots[index].read_epoch
    }

    pub(super) fn close(&mut self, index: usize) {
        self.mark_count = self
            .mark_count
            .saturating_sub(self.slots[index].marks.len());
        // Once answered the result belongs to the waiting syscall. Closing
        // the group releases only unanswered requests, never a prior denial.
        for req in &mut self.pending {
            if req.group == index && matches!(req.state, Decision::Queued | Decision::Delivered(_))
            {
                req.state = Decision::Allow;
            }
        }
        self.slots[index] = Instance::EMPTY;
    }

    pub(super) fn events(&self, index: usize) -> (u16, u16) {
        if self.slots[index].queue.is_empty() {
            (0, 0)
        } else {
            (POLLIN | POLLRDNORM, 0)
        }
    }

    pub(super) fn queued_bytes(&self, index: usize) -> usize {
        let inst = &self.slots[index];
        inst.queue
            .iter()
            .map(|e| e.encoded_len(inst.init_flags))
            .sum()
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

fn validate_event_f_flags(event_f_flags: u32) -> Result<usize> {
    let flags = event_f_flags as usize;
    if flags & 3 == 3 {
        return Err(EINVAL);
    }
    let allowed = 3
        | O_NONBLOCK
        | O_APPEND
        | O_DSYNC
        | O_SYNC
        | O_DIRECT
        | O_LARGEFILE
        | O_NOATIME
        | O_CLOEXEC;
    if flags & !allowed != 0 {
        return Err(EINVAL);
    }
    Ok(flags)
}

fn write_fid_record(
    buf: &mut Vec<u8>,
    info_type: u8,
    fsid: u64,
    mount_id: u32,
    inode: u32,
    generation: u32,
    name: Option<&[u8]>,
) -> Result<()> {
    let start = buf.len();
    let name_len = name.map_or(0, |n| n.len() + 1);
    let rec_len = (4 + 8 + 8 + HANDLE_BYTES + name_len).next_multiple_of(4);
    buf.try_reserve(rec_len).map_err(|_| ENOMEM)?;
    // fanotify_event_info_header
    buf.push(info_type);
    buf.push(0);
    buf.extend_from_slice(&(rec_len as u16).to_le_bytes());
    // __kernel_fsid_t (8 bytes)
    buf.extend_from_slice(&fsid.to_le_bytes());
    // struct file_handle: handle_bytes(4) + handle_type(4) + f_handle(16)
    buf.extend_from_slice(&(HANDLE_BYTES as u32).to_le_bytes());
    buf.extend_from_slice(&1i32.to_le_bytes());
    buf.extend_from_slice(&mount_id.to_le_bytes());
    buf.extend_from_slice(&inode.to_le_bytes());
    buf.extend_from_slice(&generation.to_le_bytes());
    buf.extend_from_slice(&0u32.to_le_bytes());
    if let Some(n) = name {
        buf.extend_from_slice(n);
        buf.push(0);
    }
    while buf.len() - start < rec_len {
        buf.push(0);
    }
    Ok(())
}

impl FileState {
    pub(super) fn fanotify_init<U: User>(
        &mut self,
        flags: u32,
        event_f_flags: u32,
    ) -> Result<usize> {
        if !self
            .credentials
            .capable(crate::linux_credentials::CAP_SYS_ADMIN)
        {
            return Err(-1); // EPERM
        }
        if flags & !FAN_ALL_INIT_KNOWN != 0 {
            return Err(EINVAL);
        }
        let class = flags & FAN_ALL_CLASS_BITS;
        if class == FAN_ALL_CLASS_BITS {
            return Err(EINVAL);
        }
        if flags & FAN_REPORT_NAME != 0 && flags & FAN_REPORT_DIR_FID == 0 {
            return Err(EINVAL);
        }
        if flags & FAN_REPORT_TARGET_FID != 0
            && (flags & (FAN_REPORT_FID | FAN_REPORT_DIR_FID | FAN_REPORT_NAME))
                != (FAN_REPORT_FID | FAN_REPORT_DIR_FID | FAN_REPORT_NAME)
        {
            return Err(EINVAL);
        }
        if flags & FAN_REPORT_PIDFD != 0 && flags & FAN_REPORT_TID != 0 {
            return Err(EINVAL);
        }
        if class != FAN_CLASS_NOTIF && flags & (FAN_REPORT_FID | FAN_REPORT_DIR_FID) != 0 {
            return Err(EINVAL);
        }
        let eff = validate_event_f_flags(event_f_flags)?;
        let fd = self.next_open_fd::<U>()?;
        let index = self.fanotifies.open(flags, eff)?;
        let open_flags =
            2 | if flags & FAN_CLOEXEC != 0 {
                O_CLOEXEC
            } else {
                0
            } | if flags & FAN_NONBLOCK != 0 {
                O_NONBLOCK
            } else {
                0
            };
        self.install(fd, Object::Fanotify(index), open_flags);
        Ok(fd)
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn fanotify_mark<U: User, R: ReadAt>(
        &mut self,
        fs: &mut Ext4<'_, R>,
        fanotify_fd: usize,
        flags: u32,
        mask: u64,
        dirfd: usize,
        pathname: usize,
    ) -> Result<usize> {
        let (_, file) = self.open_file(fanotify_fd)?;
        if file.flags & O_PATH != 0 {
            return Err(EBADF);
        }
        let Object::Fanotify(index) = file.object else {
            return Err(EINVAL);
        };
        if flags & !FAN_MARK_ALL_KNOWN != 0 {
            return Err(EINVAL);
        }
        let actions = flags & (FAN_MARK_ADD | FAN_MARK_REMOVE | FAN_MARK_FLUSH);
        if actions.count_ones() != 1 {
            return Err(EINVAL);
        }
        if flags & FAN_MARK_MOUNT != 0 && flags & FAN_MARK_FILESYSTEM != 0 {
            return Err(EINVAL);
        }
        if flags & FAN_MARK_IGNORE != 0 && flags & FAN_MARK_IGNORED_MASK != 0 {
            return Err(EINVAL);
        }
        if flags & FAN_MARK_EVICTABLE != 0 && flags & (FAN_MARK_MOUNT | FAN_MARK_FILESYSTEM) != 0 {
            return Err(EINVAL);
        }
        let init_flags = self.fanotifies.slots[index].init_flags;
        let is_fid = init_flags & (FAN_REPORT_FID | FAN_REPORT_DIR_FID) != 0;
        let class = init_flags & FAN_ALL_CLASS_BITS;
        let is_ignore = flags & (FAN_MARK_IGNORED_MASK | FAN_MARK_IGNORE) != 0;

        if actions == FAN_MARK_FLUSH {
            let flush_target = flags & (FAN_MARK_MOUNT | FAN_MARK_FILESYSTEM);
            let inst = &mut self.fanotifies.slots[index];
            let before = inst.marks.len();
            inst.marks.retain(|m| match flush_target {
                FAN_MARK_MOUNT => !matches!(m.target, MarkTarget::Mount(_)),
                FAN_MARK_FILESYSTEM => !matches!(m.target, MarkTarget::Filesystem(_)),
                _ => !matches!(m.target, MarkTarget::Inode(_)),
            });
            self.fanotifies.mark_count = self
                .fanotifies
                .mark_count
                .saturating_sub(before - inst.marks.len());
            return Ok(0);
        }

        if mask == 0 || mask & !FAN_ALL_VALID_EVENTS != 0 {
            return Err(EINVAL);
        }
        if mask & FAN_PERM_EVENTS != 0 && class == FAN_CLASS_NOTIF {
            return Err(EINVAL);
        }
        if mask & FAN_FID_ONLY_EVENTS != 0 && !is_fid {
            return Err(EINVAL);
        }
        if flags & FAN_MARK_MOUNT != 0 && mask & FAN_FID_ONLY_EVENTS != 0 {
            return Err(EINVAL);
        }
        if mask & FAN_RENAME != 0
            && (init_flags & (FAN_REPORT_DIR_FID | FAN_REPORT_NAME))
                != (FAN_REPORT_DIR_FID | FAN_REPORT_NAME)
        {
            return Err(EINVAL);
        }
        if flags & FAN_MARK_IGNORE != 0
            && flags & (FAN_MARK_MOUNT | FAN_MARK_FILESYSTEM) != 0
            && flags & FAN_MARK_IGNORED_SURV_MODIFY == 0
        {
            return Err(EINVAL);
        }

        // Resolve target path or dirfd.
        let dirfd_norm = dirfd as i32 as isize as usize;
        let located = if pathname == 0 {
            if dirfd_norm as isize == AT_FDCWD {
                self.located(fs, self.paths[self.fs_index].cwd)?
            } else {
                let (_, f) = self.open_file(dirfd_norm)?;
                let Object::Node(inode) = f.object else {
                    return Err(EINVAL);
                };
                self.located(
                    fs,
                    PathRef {
                        inode,
                        mount: f.mount,
                    },
                )?
            }
        } else {
            let mut buf = [0u8; MAX_PATH];
            let path = U::path(pathname, &mut buf)?;
            if path.is_empty() {
                return Err(super::ENOENT);
            }
            let base = self.base(fs, dirfd_norm, path)?;
            self.resolve(fs, base, path, flags & FAN_MARK_DONT_FOLLOW == 0)?
        };
        if flags & FAN_MARK_ONLYDIR != 0 && !located.is_directory() {
            return Err(ENOTDIR);
        }
        if flags & FAN_MARK_IGNORE != 0
            && located.is_directory()
            && flags & FAN_MARK_IGNORED_SURV_MODIFY == 0
        {
            return Err(super::EISDIR);
        }
        // Directory-only events require a directory on inode marks;
        // FAN_MARK_IGNORE and FAN_REPORT_TARGET_FID also reject FAN_ONDIR / FAN_EVENT_ON_CHILD on non-directories.
        if actions == FAN_MARK_ADD
            && flags & (FAN_MARK_MOUNT | FAN_MARK_FILESYSTEM) == 0
            && !located.is_directory()
        {
            if !is_ignore && mask & FAN_DIR_ONLY_EVENTS != 0 {
                return Err(ENOTDIR);
            }
            if (flags & FAN_MARK_IGNORE != 0 || init_flags & FAN_REPORT_TARGET_FID != 0)
                && mask & (FAN_DIR_ONLY_EVENTS | FAN_ONDIR | FAN_EVENT_ON_CHILD) != 0
            {
                return Err(ENOTDIR);
            }
        }

        let fs_id = self.filesystem_id(located.inode);
        let target = if flags & FAN_MARK_MOUNT != 0 {
            MarkTarget::Mount(located.mount)
        } else if flags & FAN_MARK_FILESYSTEM != 0 {
            MarkTarget::Filesystem(fs_id)
        } else {
            MarkTarget::Inode(located.inode)
        };

        let inst = &mut self.fanotifies.slots[index];
        let pos = inst.marks.iter().position(|m| m.target == target);
        if actions == FAN_MARK_ADD {
            let surv = flags & FAN_MARK_IGNORED_SURV_MODIFY != 0;
            let ign_dir = flags & FAN_MARK_IGNORE != 0 && mask & FAN_ONDIR != 0;
            if let Some(i) = pos {
                let m = &mut inst.marks[i];
                if is_ignore {
                    m.ignored_mask |= mask;
                    if surv {
                        m.surv_modify = true;
                    }
                    if ign_dir {
                        m.ignore_ondir = true;
                    }
                } else {
                    m.mask |= mask;
                }
            } else {
                let unlimited = inst.init_flags & FAN_UNLIMITED_MARKS != 0;
                if !unlimited && self.fanotifies.mark_count >= DEFAULT_MAX_MARKS {
                    return Err(-28); // ENOSPC
                }
                inst.marks.try_reserve(1).map_err(|_| ENOMEM)?;
                inst.marks.push(Mark {
                    target,
                    filesystem: fs_id,
                    mask: if is_ignore { 0 } else { mask },
                    ignored_mask: if is_ignore { mask } else { 0 },
                    surv_modify: surv,
                    ignore_ondir: ign_dir,
                });
                self.fanotifies.mark_count += 1;
            }
        } else {
            // FAN_MARK_REMOVE
            let Some(i) = pos else {
                return Err(super::ENOENT);
            };
            let m = &mut inst.marks[i];
            if is_ignore {
                m.ignored_mask &= !mask;
            } else {
                m.mask &= !mask;
            }
            if m.mask == 0 && m.ignored_mask == 0 {
                inst.marks.swap_remove(i);
                self.fanotifies.mark_count = self.fanotifies.mark_count.saturating_sub(1);
            }
        }
        Ok(0)
    }

    // 一次读取至少要容纳完整事件头。调用者依赖记录长度定位下一项，
    // 因剩余空间不足而无法返回的记录不能只交付半个头部。
    pub(super) fn read_fanotify<U: User>(
        &mut self,
        index: usize,
        nonblock: bool,
        ptr: usize,
        len: usize,
    ) -> IoResult {
        if len < METADATA_LEN {
            return Err(EINVAL.into());
        }
        let init_flags = self.fanotifies.slots[index].init_flags;
        let event_f_flags = self.fanotifies.slots[index].event_f_flags;
        let is_fid = self.fanotifies.slots[index].is_fid_mode();
        if self.fanotifies.slots[index].queue.is_empty() {
            return Err(if nonblock {
                IoError::Errno(EAGAIN)
            } else {
                IoError::WouldBlock
            });
        }
        let mut written = 0usize;
        while let Some(event) = self.fanotifies.slots[index].queue.front() {
            let need = event.encoded_len(init_flags);
            if need > len - written {
                if written == 0 {
                    return Err(EINVAL.into());
                }
                break;
            }
            let event = self.fanotifies.slots[index].queue.pop_front().unwrap();
            let event_fd: i32 = if event.is_overflow() || is_fid {
                -1
            } else {
                match self.next_open_fd::<U>() {
                    Ok(new_fd) => {
                        let slot = self.install(new_fd, Object::Node(event.inode), event_f_flags);
                        let open_file = self.files[slot].as_mut().unwrap();
                        open_file.mount = event.mount;
                        open_file.nonotify = true;
                        if !event.name.is_empty() {
                            self.open_names[slot] = OpenName::from_parts(event.parent, &event.name);
                        }
                        new_fd as i32
                    }
                    Err(err) => {
                        if init_flags & FAN_REPORT_FD_ERROR != 0 {
                            err as i32
                        } else {
                            self.fanotifies.slots[index].queue.push_front(event);
                            if written == 0 {
                                return Err(err.into());
                            }
                            break;
                        }
                    }
                }
            };

            let mut record = Vec::new();
            if record.try_reserve(need).is_err() {
                if event_fd >= 0 {
                    let _ = self.close(event_fd as usize);
                }
                self.fanotifies.slots[index].queue.push_front(event);
                return Err(ENOMEM.into());
            }
            // struct fanotify_event_metadata (24 bytes)
            record.extend_from_slice(&(need as u32).to_le_bytes());
            record.push(3u8); // FANOTIFY_METADATA_VERSION
            record.push(0u8);
            record.extend_from_slice(&(METADATA_LEN as u16).to_le_bytes());
            record.extend_from_slice(&event.mask.to_le_bytes());
            record.extend_from_slice(&event_fd.to_le_bytes());
            record.extend_from_slice(&event.pid.to_le_bytes());

            if !event.is_overflow() && is_fid {
                let report_fid = init_flags & FAN_REPORT_FID != 0;
                let report_dfid = init_flags & FAN_REPORT_DIR_FID != 0;
                let report_name = init_flags & FAN_REPORT_NAME != 0;
                if report_dfid {
                    let info_type = if report_name {
                        FAN_EVENT_INFO_TYPE_DFID_NAME
                    } else {
                        FAN_EVENT_INFO_TYPE_DFID
                    };
                    let dir_ino = if event.parent != 0 {
                        event.parent
                    } else {
                        event.inode
                    };
                    let dir_gen = if event.parent != 0 {
                        event.parent_generation
                    } else {
                        event.generation
                    };
                    let name_opt = report_name.then_some(event.name.as_slice());
                    if write_fid_record(
                        &mut record,
                        info_type,
                        event.fsid,
                        event.mount,
                        dir_ino,
                        dir_gen,
                        name_opt,
                    )
                    .is_err()
                    {
                        self.fanotifies.slots[index].queue.push_front(event);
                        return Err(ENOMEM.into());
                    }
                }
                if report_fid && (!report_dfid || event.inode != event.parent) {
                    let (fid_ino, fid_gen) = if !report_dfid
                        && event.mask & FAN_DIR_ONLY_EVENTS != 0
                        && event.parent != 0
                    {
                        (event.parent, event.parent_generation)
                    } else {
                        (event.inode, event.generation)
                    };
                    if write_fid_record(
                        &mut record,
                        FAN_EVENT_INFO_TYPE_FID,
                        event.fsid,
                        event.mount,
                        fid_ino,
                        fid_gen,
                        None,
                    )
                    .is_err()
                    {
                        self.fanotifies.slots[index].queue.push_front(event);
                        return Err(ENOMEM.into());
                    }
                }
            }
            while record.len() < need {
                record.push(0);
            }
            let real_len = record.len() as u32;
            record[0..4].copy_from_slice(&real_len.to_le_bytes());
            if let Err(err) = ptr
                .checked_add(written)
                .ok_or(EFAULT)
                .and_then(|dst| U::store(dst, &record))
            {
                if event_fd >= 0 {
                    let _ = self.close(event_fd as usize);
                }
                self.fanotifies.slots[index].queue.push_front(event);
                if written == 0 {
                    return Err(err.into());
                }
                break;
            }
            // Do not accept replies until the entire record reached userspace.
            if let Some(tid) = event.waiter
                && let Some(req) = self
                    .fanotifies
                    .pending
                    .iter_mut()
                    .find(|req| req.group == index && req.tid == tid)
            {
                req.state = Decision::Delivered(event_fd);
            }
            written += record.len();
        }
        if written > 0 {
            self.pipes.generation = self.pipes.generation.wrapping_add(1);
            self.pipes.poll_generation = self.pipes.poll_generation.wrapping_add(1);
        }
        Ok(written)
    }

    pub(crate) fn cancel_fanotify_read(&mut self, tid: usize) {
        self.cancel_permissions(|req| req.tid == tid);
    }

    pub(super) fn cancel_fanotify_slot(&mut self, slot: usize) {
        self.cancel_permissions(|req| req.slot == slot);
    }

    fn cancel_permissions(&mut self, cancel: impl Fn(&Permission) -> bool) {
        let Fanotifies { slots, pending, .. } = &mut self.fanotifies;
        pending.retain(|req| {
            if !cancel(req) {
                return true;
            }
            if req.state == Decision::Queued {
                slots[req.group]
                    .queue
                    .retain(|ev| ev.waiter != Some(req.tid));
                self.pipes.poll_generation = self.pipes.poll_generation.wrapping_add(1);
            }
            false
        });
    }

    pub(super) fn fanotify_reply<U: User>(
        &mut self,
        index: usize,
        ptr: usize,
        len: usize,
    ) -> IoResult {
        if len < 8 {
            return Err(EINVAL.into());
        }
        let mut raw = [0u8; 8];
        U::load(ptr, &mut raw)?;
        let fd = i32::from_le_bytes(raw[..4].try_into().unwrap());
        let answer = match u32::from_le_bytes(raw[4..].try_into().unwrap()) {
            1 => Decision::Allow,
            2 => Decision::Deny,
            _ => return Err(EINVAL.into()),
        };
        let req = self
            .fanotifies
            .pending
            .iter_mut()
            .find(|req| req.group == index && req.state == Decision::Delivered(fd))
            .ok_or(super::ENOENT)?;
        req.state = answer;
        self.pipes.generation = self.pipes.generation.wrapping_add(1);
        Ok(8)
    }

    // 同一个线程可能在等待授权期间丢失原描述符。重试时用打开描述槽与 inode
    // 重新核对请求身份，避免旧对象的许可被另一次读操作消费。
    pub(super) fn fanotify_access(
        &mut self,
        slot: usize,
        inode: u32,
    ) -> core::result::Result<(), IoError> {
        if !self.fanotifies.guards_access() {
            return Ok(());
        }
        let tid = self.tasks[self.current].tid;
        let mut allowed = false;
        let mut waiting = false;
        for req in self.fanotifies.pending.iter().filter(|req| req.tid == tid) {
            if (req.slot, req.inode) != (slot, inode) {
                self.cancel_fanotify_read(tid);
                return Err(EBADF.into());
            }
            match req.state {
                Decision::Deny => {
                    self.cancel_fanotify_read(tid);
                    return Err((-1).into());
                }
                Decision::Allow => allowed = true,
                _ => waiting = true,
            }
        }
        if waiting {
            return Err(IoError::WouldBlock);
        }
        if allowed {
            self.cancel_fanotify_read(tid);
            return Ok(());
        }
        if !self.fanotifies.has_marks() {
            return Ok(());
        }
        let opened = self.open_names[slot];
        let parent = if inode >= super::FIRST_INODE {
            self.ram.borrow().parent(inode).unwrap_or(0)
        } else {
            opened.parent
        };
        match self.fanotify_dispatch(inode, parent, None, FAN_ACCESS_PERM, false, Some(slot)) {
            Ok(true) => Err(IoError::WouldBlock),
            Ok(false) => Ok(()),
            Err(e) => {
                self.cancel_fanotify_read(tid);
                Err(e.into())
            }
        }
    }

    pub(super) fn fanotify_exec(&mut self, exe: &super::ExecIdentity) {
        let _ = self.fanotify_dispatch(
            exe.inode,
            exe.parent,
            Some(&exe.name[..exe.len as usize]),
            FAN_OPEN | FAN_OPEN_EXEC,
            false,
            None,
        );
    }

    pub(super) fn fanotify_emit(
        &mut self,
        inode: u32,
        parent: u32,
        name: Option<&[u8]>,
        in_mask: u32,
        is_dir: bool,
    ) {
        // Only the low 12 bits are common to inotify and fanotify.
        let _ = self.fanotify_dispatch(
            inode,
            parent,
            name,
            u64::from(in_mask & 0x0fff),
            is_dir,
            None,
        );
    }

    fn fanotify_dispatch(
        &mut self,
        inode: u32,
        parent: u32,
        name: Option<&[u8]>,
        base_mask: u64,
        is_dir: bool,
        access_slot: Option<usize>,
    ) -> Result<bool> {
        if !self.fanotifies.has_marks() || base_mask == 0 {
            return Ok(false);
        }
        let reader = self.tasks[self.current].tid;
        let fs_id = self.filesystem_id(inode);
        let mount_id = self.mount_id(inode);
        let tgid = self.processes[self.active].pid as i32;
        let tid = self.tasks[self.current].tid as i32;
        let ino_gen = if inode >= super::FIRST_INODE {
            self.ram.borrow().node_generation(inode).unwrap_or(0)
        } else {
            0
        };
        let parent_gen = if parent >= super::FIRST_INODE {
            self.ram.borrow().node_generation(parent).unwrap_or(0)
        } else {
            0
        };
        let fsid = self.fsid_for(inode);
        let is_modify = base_mask & FAN_MODIFY != 0;

        let mut emitted = false;
        for (group, inst) in self.fanotifies.slots.iter_mut().enumerate() {
            if !inst.used || inst.marks.is_empty() {
                continue;
            }
            let is_fid = inst.is_fid_mode();
            let mut matched_mask = 0u64;
            let mut ignored_mask = 0u64;
            for mark in &mut inst.marks {
                let hit = match mark.target {
                    MarkTarget::Inode(target_ino) => {
                        if target_ino == inode {
                            true
                        } else if parent != 0 && target_ino == parent {
                            (mark.mask & FAN_EVENT_ON_CHILD != 0
                                && (!is_dir || mark.mask & FAN_ONDIR != 0))
                                || (mark.mask & FAN_DIR_ONLY_EVENTS != 0
                                    && base_mask & FAN_DIR_ONLY_EVENTS != 0)
                        } else {
                            false
                        }
                    }
                    MarkTarget::Mount(m) => m == mount_id,
                    MarkTarget::Filesystem(f) => f == fs_id,
                };
                if !hit {
                    continue;
                }
                if is_modify && !mark.surv_modify {
                    mark.ignored_mask = 0;
                }
                if is_dir && mark.mask & FAN_ONDIR == 0 && base_mask & FAN_DIR_ONLY_EVENTS == 0 {
                    // Non-dir-specific events on directories require FAN_ONDIR.
                } else {
                    matched_mask |= mark.mask & base_mask;
                }
                if !is_dir || mark.ignore_ondir || mark.ignored_mask & FAN_ONDIR != 0 {
                    ignored_mask |= mark.ignored_mask;
                }
            }
            let mut deliver = matched_mask & !ignored_mask;
            if !is_fid {
                deliver &= !FAN_FID_ONLY_EVENTS;
            }
            if deliver == 0 {
                continue;
            }
            if is_dir && is_fid {
                deliver |= FAN_ONDIR;
            }
            let pid = if inst.init_flags & FAN_REPORT_TID != 0 && tid != 0 {
                tid
            } else {
                tgid
            };
            let mut name_vec = Vec::new();
            if let Some(n) = name
                && name_vec.try_reserve_exact(n.len()).is_ok()
            {
                name_vec.extend_from_slice(n);
            }
            if let Some(slot) = access_slot {
                // A permission request must never merge or become an overflow
                // notification: either publish a real request or fail the read.
                if inst.init_flags & FAN_UNLIMITED_QUEUE == 0
                    && inst.queue.len() >= DEFAULT_MAX_QUEUED
                {
                    return Err(ENOMEM);
                }
                self.fanotifies.pending.try_reserve(1).map_err(|_| ENOMEM)?;
                inst.queue.try_reserve(1).map_err(|_| ENOMEM)?;
                self.fanotifies.pending.push(Permission {
                    group,
                    tid: reader,
                    slot,
                    inode,
                    state: Decision::Queued,
                });
            }
            emitted |= inst.push_event(FanEvent {
                waiter: access_slot.map(|_| reader),
                inode,
                parent,
                mount: mount_id,
                fsid,
                generation: ino_gen,
                parent_generation: parent_gen,
                mask: deliver,
                pid,
                name: name_vec,
            });
        }
        if emitted {
            self.pipes.generation = self.pipes.generation.wrapping_add(1);
            self.pipes.poll_generation = self.pipes.poll_generation.wrapping_add(1);
        }
        Ok(emitted)
    }

    pub(super) fn fanotify_remove_inode(&mut self, inode: u32) {
        if !self.fanotifies.has_marks() {
            return;
        }
        for inst in &mut self.fanotifies.slots {
            if !inst.used {
                continue;
            }
            let before = inst.marks.len();
            inst.marks.retain(|m| m.target != MarkTarget::Inode(inode));
            self.fanotifies.mark_count = self
                .fanotifies
                .mark_count
                .saturating_sub(before - inst.marks.len());
        }
    }

    pub(super) fn fanotify_unmount_fs(&mut self, fs_id: u32) {
        if !self.fanotifies.has_marks() {
            return;
        }
        for inst in &mut self.fanotifies.slots {
            if !inst.used {
                continue;
            }
            let before = inst.marks.len();
            inst.marks.retain(|m| m.filesystem != fs_id);
            self.fanotifies.mark_count = self
                .fanotifies
                .mark_count
                .saturating_sub(before - inst.marks.len());
        }
    }
}
