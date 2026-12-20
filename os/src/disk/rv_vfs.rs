// SPDX-License-Identifier: GPL-3.0-only
//! Single-hart adapter for Linux file syscalls in the RV disk profile.
use super::{
    DISK, ext4,
    vfs::{
        FilePages, FileState, MappingSource, PendingSignal, RamStorage, SignalTarget, User,
        is_blocking_record_lock, select::Select,
    },
};
use crate::mm::{self, UserAccess, UserStringError};
use crate::sync::UPSafeCell;
use crate::task::disk_suite::signals;
use crate::task::{WaitQueue, current_user_token};
use crate::timer;
use lazy_static::lazy_static;

const EPOLL_PWAIT: usize = 22;
const PSELECT6: usize = 72;
const PPOLL: usize = 73;
const EPOLL_PWAIT2: usize = 441;
const EINTR: isize = -4;
const EINVAL: isize = -22;
const EPIPE: isize = -32;

static mut FILE_PAGES: FilePages = FilePages::new();
// SAFETY: FILES exclusively owns the static page pool. Only this hart's boot
// runner and synchronous syscalls operate on FILES, with the user task stopped.
static RAM: RamStorage = unsafe { RamStorage::new(&mut *core::ptr::addr_of_mut!(FILE_PAGES)) };
static FILES: UPSafeCell<FileState> =
    unsafe { UPSafeCell::new(FileState::new(&RAM).with_vm_memory(mm::frame_memory)) };

use ext4::ReadAt;

// The read-only EXT4 geometry is independent of the shared VirtIO queue. A
// user buffer may itself require EXT4 page-in during a VFS syscall.
struct DiskView;

impl ReadAt for DiskView {
    fn drop_read_cache(&mut self) {
        crate::mm::select_exec_text(None);
        crate::task::disk_suite::clear_exec_cache();
        if let Some(disk) = DISK.exclusive_access().as_mut() {
            disk.drop_read_cache();
        }
    }

    fn size_bytes(&self) -> u64 {
        DISK.exclusive_access()
            .as_ref()
            .map_or(0, ReadAt::size_bytes)
    }

    fn read_at(&mut self, offset: u64, out: &mut [u8]) -> Result<(), ext4::Error> {
        DISK.exclusive_access()
            .as_mut()
            .ok_or(ext4::Error::Io)?
            .read_at(offset, out)
    }

    fn can_write(&self) -> bool {
        DISK.exclusive_access()
            .as_ref()
            .is_some_and(ReadAt::can_write)
    }

    fn write_sector(&mut self, sector: u64, data: &[u8; 512]) -> Result<(), ext4::Error> {
        let mut disk = DISK.exclusive_access();
        ReadAt::write_sector(disk.as_mut().ok_or(ext4::Error::Io)?, sector, data)
    }

    fn flush(&mut self) -> Result<(), ext4::Error> {
        let mut disk = DISK.exclusive_access();
        ReadAt::flush(disk.as_mut().ok_or(ext4::Error::Io)?)
    }
}

// SAFETY: the suite opens filesystem views on one hart and never schedules
// while a view is used. Page-in borrows the device directly through DiskView.
static VOLUME: UPSafeCell<ext4::MountedVolume<DiskView>> =
    unsafe { UPSafeCell::new(ext4::MountedVolume::new(DiskView)) };

pub(crate) fn start_case(path: &str, workspace: Option<&'static str>) -> Result<(), ext4::Error> {
    let mut volume = VOLUME.exclusive_access();
    let mut fs = volume.remount()?;
    if !FileState::supports(&fs) {
        return Err(ext4::Error::UnsupportedLayout);
    }
    let node = fs.resolve(ext4::ROOT, path, true)?;
    if !node.is_directory() {
        return Err(ext4::Error::NotDirectory);
    }
    let mut files = FILES.exclusive_access();
    #[cfg(feature = "rv-musl-lp64d")]
    let lp64d: Option<&'static [u8]> = Some(include_bytes!(concat!(
        env!("OUT_DIR"),
        "/ld-musl-riscv64.so.1"
    )));
    #[cfg(not(feature = "rv-musl-lp64d"))]
    let lp64d = None;
    #[cfg(feature = "rv-glibc-runtime")]
    let unwind: Option<&'static [u8]> =
        Some(include_bytes!(concat!(env!("OUT_DIR"), "/libgcc_s.so.1")));
    #[cfg(not(feature = "rv-glibc-runtime"))]
    let unwind = None;
    files.start_rv_case(&mut fs, node.inode, workspace, read_rtc, lp64d, unwind)?;
    #[cfg(feature = "rv-entropy")]
    let entropy = Some(read_entropy as super::vfs::rtc::EntropySource);
    #[cfg(not(feature = "rv-entropy"))]
    let entropy = None;
    files.attach_entropy(entropy);
    Ok(())
}

#[cfg(feature = "rv-entropy")]
fn read_entropy(output: &mut [u8]) -> Result<usize, isize> {
    use crate::entropy::{Error, fill};
    // The disk suite dispatches reads on the boot hart with interrupts masked.
    // The shared device code supplies a kernel buffer and consumes only the
    // completed prefix.
    match unsafe { fill(output) } {
        Ok(count) => Ok(count),
        Err(Error::Unavailable) => {
            // Use the same private FDT key and monotonic counter as AT_RANDOM.
            for chunk in output.chunks_mut(16) {
                let block = crate::device_tree::exec_random().ok_or(-19isize)?;
                chunk.copy_from_slice(&block[..chunk.len()]);
            }
            Ok(output.len())
        }
        Err(Error::TimedOut) => Err(-110), // ETIMEDOUT
        Err(Error::Setup | Error::InvalidCompletion) => Err(-5), // EIO
    }
}

fn read_rtc() -> Option<[u8; 36]> {
    super::vfs::rtc::calendar_from_epoch(timer::rtc_ns() / 1_000_000_000)
}

fn with_files<T>(
    op: impl FnOnce(&mut FileState, &mut ext4::Ext4<'_, DiskView>) -> Result<T, isize>,
) -> Result<T, isize> {
    let mut volume = VOLUME.exclusive_access();
    let mut fs = volume.filesystem().map_err(|_| -5isize)?;
    with_process_files(|files| op(files, &mut fs))
}

fn with_process_files<T>(op: impl FnOnce(&mut FileState) -> Result<T, isize>) -> Result<T, isize> {
    let mut files = FILES.exclusive_access();
    // While loading the first task, start_case has selected its fresh table.
    // Each retry must use the caller's fd table, including a detached worker.
    if let Some(task) = crate::task::current_task() {
        files.select_task(task.tgid(), task.getpid())?;
        files.credentials = *task.credentials.exclusive_access();
    }
    op(&mut files)
}

lazy_static! {
    static ref POLL_WAITERS: WaitQueue<super::vfs::LocalFdWait> = WaitQueue::new();
    static ref UDP_READERS: WaitQueue<crate::ipv4::SocketId> = WaitQueue::new();
    static ref PIPE_WAITERS: WaitQueue = WaitQueue::new();
}

fn notify_pipe_change(before: u64, after: u64) {
    if before != after {
        while PIPE_WAITERS.wake_one() {}
        if !POLL_WAITERS.is_empty() {
            notify_poll_change();
        }
    }
}

pub(crate) fn discard_group_file_waiters(tgid: usize) {
    UDP_READERS.discard_group(tgid);
    PIPE_WAITERS.discard_group(tgid);
    POLL_WAITERS.discard_group(tgid);
}

fn notify_poll_change() {
    let files = FILES.exclusive_access();
    POLL_WAITERS.wake_matching(|wait| wait.changed(&files));
}

pub(crate) fn discard_file_waiters() {
    UDP_READERS.clear();
    PIPE_WAITERS.clear();
    POLL_WAITERS.clear();
}

pub(crate) fn memory_accounting_active() -> bool {
    FILES.exclusive_access().cgroup_memory_active()
}

pub(crate) fn sync_current_memcg() {
    let mut files = FILES.exclusive_access();
    if !files.cgroup_memory_active() {
        return;
    }
    if let Some(task) = crate::task::current_task() {
        let _ = files.select_task(task.tgid(), task.getpid());
    }
}

pub(crate) fn file_syscall(id: usize, args: [usize; 6]) -> Option<isize> {
    if matches!(id, 63 | 64)
        && let Some(value) = match args[2] {
            1..=128 => small_io(args[0], args[1], args[2], id == 64, None),
            n if n >= 4096 && n.is_multiple_of(4096) => page_pipe_io(args[0], args[1], n, id == 64),
            _ => None,
        }
    {
        return Some(value as isize);
    }
    if matches!(id, 63..=66 | 198 | 200..=212 | 242 | 243 | 269)
        && let Some(value) = socket_call(id, args)
    {
        return Some(value);
    }
    if matches!(id, PSELECT6 | PPOLL | EPOLL_PWAIT | EPOLL_PWAIT2) {
        return Some(wait_fds(id, args).unwrap_or_else(|error| error));
    }
    FileState::handles(id).then(|| file_transfer(id, args).unwrap_or_else(|error| error))
}

// For read-only descriptor queries and anonymous pipes only. Neither
// depends on credentials or on the current file-page charge owner. After
// a task switch the usual path must reselect the table before a transfer.
fn selected<T>(op: impl FnOnce(&mut FileState) -> Option<T>) -> Option<T> {
    let mut files = FILES.exclusive_access();
    let task = crate::task::current_task()?;
    if files.selected_task(task.tgid(), task.getpid()) {
        op(&mut files)
    } else {
        None
    }
}

/// Only a ready, single regular-file set without a mask or nonzero timeout.
/// The original syscall handles faults, mixed sets and any need to sleep.
pub(crate) fn resident_select(
    token: usize,
    [n, read, write, except, time, sigarg]: [usize; 6],
) -> Option<usize> {
    if !(1..=super::vfs::MAX_FDS).contains(&n) || except != 0 || (read == 0) == (write == 0) {
        return None;
    }
    // SAFETY: each pointer is confined to one checked resident page.
    // Snapshot inputs before the only store, with no VFS borrow or alias
    // into the user's mapping alive during copyout. A miss stores nothing.
    unsafe {
        if sigarg != 0 {
            let pair = mm::resident_ptr(token, sigarg, 16, UserAccess::Read)?;
            if pair.cast::<usize>().read_unaligned() != 0 {
                return None;
            }
        }
        let ptr = read | write;
        let len = n.div_ceil(64) * 8;
        if time != 0 {
            let ts = mm::resident_ptr(token, time, 16, UserAccess::Read)?;
            if (ptr < time.checked_add(16)? && time < ptr.checked_add(len)?)
                || ts.cast::<[u8; 16]>().read() != [0; 16]
            {
                return None;
            }
        }
        let p = mm::resident_ptr(token, ptr, len, UserAccess::Read)?;
        mm::resident_ptr(token, ptr, len, UserAccess::Write)?;
        let mut buf = [0; super::vfs::MAX_FDS.div_ceil(64) * 8];
        let set = &mut buf[..len];
        p.copy_to_nonoverlapping(set.as_mut_ptr(), len);
        let ready = selected(|files| files.regular_ready(n, set))?;
        set.as_ptr().copy_to_nonoverlapping(p, len);
        Some(ready)
    }
}

fn wait_fds(id: usize, mut args: [usize; 6]) -> Result<isize, isize> {
    let [nfds, r, w, e, time, sigarg] = args;
    let is_epoll = matches!(id, EPOLL_PWAIT | EPOLL_PWAIT2);
    let (select, timeout, duration, sigmask, sigsetsize) = if id == PSELECT6 {
        let (mask, size) = Select::signal_arg::<UserMemory>(sigarg)?;
        let duration = FileState::poll_timeout::<UserMemory>(time)?;
        (
            Some(Select::load::<UserMemory>(nfds, [r, w, e])?),
            time,
            duration,
            mask,
            size,
        )
    } else if id == PPOLL {
        // Linux ppoll takes an unsigned int count and checks it before user pointers.
        args[1] = args[1] as u32 as usize;
        if args[1] > UserMemory::nofile_limit() {
            return Err(EINVAL);
        }
        let duration = FileState::poll_timeout::<UserMemory>(args[2])?;
        (None, args[2], duration, args[3], args[4])
    } else {
        let maxevents = args[2] as i32;
        if maxevents <= 0 {
            return Err(EINVAL);
        }
        args[2] = maxevents as usize;
        let duration = if id == EPOLL_PWAIT {
            let ms = args[3] as i32;
            (ms >= 0).then(|| core::time::Duration::from_millis(ms as u64))
        } else {
            FileState::poll_timeout::<UserMemory>(args[3])?
        };
        (None, 0, duration, args[4], args[5])
    };
    let start = timer::get_time();
    let frequency = timer::frequency() as u128;
    let deadline = duration.map(|limit| {
        let ticks = (limit.as_nanos() * frequency).div_ceil(1_000_000_000);
        (start as u128 + ticks).min(usize::MAX as u128) as usize
    });
    let old_mask = signals::begin_poll_mask(sigmask, sigsetsize)?;
    let result = poll_until(select.as_ref(), is_epoll, args, deadline);
    signals::end_poll_mask(old_mask, result == Err(EINTR));

    if !is_epoll && let Some(limit) = duration {
        let elapsed_ticks = timer::get_time().saturating_sub(start) as u128;
        let nanos = limit
            .as_nanos()
            .saturating_sub(elapsed_ticks * 1_000_000_000 / frequency);
        let mut remaining = [0; 16];
        remaining[..8].copy_from_slice(&((nanos / 1_000_000_000) as i64).to_le_bytes());
        remaining[8..].copy_from_slice(&((nanos % 1_000_000_000) as i64).to_le_bytes());
        // Raw Linux pselect6/ppoll updates a writable timeout, including on EINTR. If
        // the input was read-only, preserve the result of the poll itself.
        let _ = UserMemory::store(timeout, &remaining);
    }
    result
}

fn poll_until(
    select: Option<&Select>,
    is_epoll: bool,
    args: [usize; 6],
    deadline: Option<usize>,
) -> Result<isize, isize> {
    loop {
        let expired = deadline.is_some_and(|end| timer::get_time() >= end);
        let interrupted = signals::current_has_deliverable();
        let (ready, sockets, generation, timerfd_wait_ns, interest) =
            with_process_files(|files| {
                let (ready, sockets) = if let Some(select) = select {
                    // Keep the supplied fd sets untouched on EINTR.
                    select.ready::<UserMemory>(files, expired && !interrupted)?
                } else if is_epoll {
                    files.epoll_ready::<UserMemory>(
                        args[0],
                        args[1],
                        args[2],
                        expired || interrupted,
                    )?
                } else {
                    files.poll_ready::<UserMemory>(args[0], args[1], expired || interrupted)?
                };
                let timerfd_wait_ns = if ready.is_none() {
                    files.next_timerfd_wait_ns()
                } else {
                    None
                };
                let interest = if ready.is_some() || sockets || is_epoll {
                    None
                } else if let Some(set) = select {
                    set.pipe_interest(files)
                } else if args[1] == 1 {
                    Some(files.local_poll_wait::<UserMemory>(args[0]))
                } else {
                    None
                };
                Ok((
                    ready,
                    sockets,
                    files.pipe_generation(),
                    timerfd_wait_ns,
                    interest,
                ))
            })?;
        if ready.unwrap_or(0) == 0 && interrupted {
            return Err(EINTR);
        }
        if let Some(count) = ready {
            return Ok(count as isize);
        }
        let mut wake_at = if sockets {
            Some(network_deadline(deadline))
        } else {
            deadline
        };
        if let Some(rem_ns) = timerfd_wait_ns {
            let ticks = (u128::from(rem_ns) * timer::frequency() as u128).div_ceil(1_000_000_000);
            let tfd_wake = (timer::get_time() as u128 + ticks).min(usize::MAX as u128) as usize;
            wake_at = Some(wake_at.map_or(tfd_wake, |cur| cur.min(tfd_wake)));
        }
        park_file_waiter(generation, wake_at, interest);
    }
}

fn deliver_pending_signals() {
    loop {
        let pending = FILES.exclusive_access().take_pending_signal();
        let Some(PendingSignal {
            target,
            signo,
            si_fd,
        }) = pending
        else {
            break;
        };
        // Release FILES before calling the task/signal layer.
        match (target, si_fd) {
            (SignalTarget::Pid(pid), Some(fd)) => {
                let _ = signals::send_sigpoll_pid(pid, signo, fd);
            }
            (SignalTarget::Tid(tid), Some(fd)) => {
                let _ = signals::send_sigpoll_tid(tid, signo, fd);
            }
            (SignalTarget::Pgrp(pgid), Some(fd)) => {
                let _ = signals::send_sigpoll_pgrp(pgid, signo, fd);
            }
            (SignalTarget::Pid(pid), None) => {
                let _ = signals::kill(pid, signo);
            }
            (SignalTarget::Tid(tid), None) => {
                let _ = signals::tkill(None, tid, signo);
            }
            (SignalTarget::Pgrp(pgid), None) => {
                let _ = signals::kill((-(pgid as isize)) as usize, signo);
            }
        }
    }
}

fn file_transfer(id: usize, args: [usize; 6]) -> Result<isize, isize> {
    let mut unix_wait = None;
    let lock_wait = id == 25 && is_blocking_record_lock(args[1] as u32);
    // Regular-file writes and truncates may queue SIGXFSZ for the caller.
    let tid = crate::task::current_task().unwrap().getpid();
    loop {
        let (result, before, after, truncation, lease_deadline, interest) =
            with_files(|files, fs| {
                if let Some(wait) = unix_wait {
                    files.check_unix_wait(wait, id, &args)?;
                }
                let before = files.pipe_generation();
                if let Some(pid) = files.proc_maps_request(id, args) {
                    crate::task::disk_suite::usage::publish_proc_stats(files);
                    files.set_proc_maps(pid, crate::task::disk_suite::proc_maps(pid));
                    files.mark_proc_fresh();
                } else {
                    files.begin_lazy_proc();
                }
                let mut result = files.syscall_may_block::<UserMemory, _>(fs, id, args, tid);
                if files.take_needs_proc_retry() {
                    crate::task::disk_suite::usage::publish_proc_stats(files);
                    files.mark_proc_fresh();
                    result = files.syscall_may_block::<UserMemory, _>(fs, id, args, tid);
                }
                let wait_rem_ns = if result.is_none() && matches!(id, 45 | 56 | 265 | 437) {
                    files
                        .next_lease_deadline_ns()
                        .map(|deadline_ns| deadline_ns.saturating_sub(timer::realtime_ns()))
                } else if result.is_none() && matches!(id, 63 | 65) {
                    files.timerfd_wait_ns(args[0])
                } else {
                    None
                };
                Ok((
                    result,
                    before,
                    files.pipe_generation(),
                    files.take_file_truncation(),
                    wait_rem_ns,
                    if result.is_none() {
                        unix_wait = files.unix_wait(id, &args);
                        files.local_io_wait(id, args[0])
                    } else {
                        None
                    },
                ))
            })?;
        if let Some((file, first)) = truncation {
            crate::task::disk_suite::invalidate_file(super::FileInvalidation::Truncate(
                file, first,
            ));
        }
        deliver_pending_signals();
        notify_pipe_change(before, after);
        // close and dup3 can invalidate a descriptor without closing the
        // underlying endpoint when another description still references it.
        if before == after && matches!(id, 24 | 57) {
            notify_poll_change();
        }
        if let Some(value) = result {
            // sendto(MSG_NOSIGNAL) returns EPIPE without raising SIGPIPE.
            if value == EPIPE
                && match id {
                    206 => args[3] & 0x4000 == 0,
                    269 => args[3] & 0x4000 == 0,
                    211 => args[2] & 0x4000 == 0,
                    _ => true,
                }
            {
                signals::broken_pipe();
            }
            return Ok(value);
        }
        if signals::current_has_deliverable() {
            if lock_wait {
                FILES.exclusive_access().cancel_record_lock_wait(tid);
            } else if id == 56 {
                cancel_fifo_open(tid);
            } else if matches!(id, 63 | 65 | 67 | 69 | 286) {
                FILES.exclusive_access().cancel_fanotify_read(tid);
            }
            // trap return decides between restarting this transfer and EINTR
            // according to the action of the signal actually delivered.
            return Err(signals::ERESTARTSYS);
        }
        let wake_at = lease_deadline.map(|rem_ns| {
            let ticks = (u128::from(rem_ns) * timer::frequency() as u128).div_ceil(1_000_000_000);
            (timer::get_time() as u128 + ticks).min(usize::MAX as u128) as usize
        });
        park_file_waiter(after, wake_at, interest);
    }
}

fn park_file_waiter(
    generation: u64,
    deadline: Option<usize>,
    interest: Option<super::vfs::LocalFdWait>,
) {
    // The descriptor snapshot was taken while the caller's table was active.
    // Recheck the event before parking, without holding the VFS across a switch.
    let unchanged = || {
        FILES.exclusive_access().pipe_generation() == generation
            && !signals::current_has_deliverable()
    };
    if let Some(wait) = interest {
        POLL_WAITERS.park_with_interest(wait, deadline, unchanged);
    } else {
        PIPE_WAITERS.park_if_until(deadline, unchanged);
    }
}

fn network_deadline(deadline: Option<usize>) -> usize {
    // The VirtIO driver is polled; let other tasks run between polls.
    let now = crate::timer::get_time();
    let next = now.saturating_add((crate::timer::frequency() / 1000).max(1));
    deadline.unwrap_or(usize::MAX).min(next)
}

/// Wait outside both the VFS and network borrows so another thread can send.
/// Check the original socket ID after waking in case its fd was closed/reused.
fn socket_call(id: usize, args: [usize; 6]) -> Option<isize> {
    use super::vfs::rv_socket::{Attempt, ReceiveBatch};
    let mut batch = ReceiveBatch::default();
    use crate::{task, timer};
    let mut expected = None;
    let mut unix_wait = None;
    let mut deadline = None;
    loop {
        let mut interest = None;
        let result = with_process_files(|files| {
            if id == 64
                && expected.is_none()
                && unix_wait.is_none()
                && let Some(n) = files.try_ram_write::<UserMemory>(args[0], args[1], args[2])?
            {
                let generation = files.pipe_generation();
                return Ok((Ok(Some(Attempt::Done(n))), generation, generation));
            }
            let before = files.pipe_generation();
            if let Some(wait) = unix_wait {
                files.check_unix_wait(wait, id, &args)?;
            }
            let attempt = if id == 243 {
                files.receive_many::<UserMemory>(
                    args,
                    expected,
                    &mut batch,
                    timer::frequency() as u64,
                    || timer::get_time() as u64,
                )
            } else {
                files.socket_call::<UserMemory>(id, args, expected)
            };
            if matches!(attempt, Ok(Some(Attempt::WaitLocal(_)))) {
                unix_wait = files.unix_wait(id, &args);
                interest = files.local_io_wait(id, args[0]);
            }
            Ok((attempt, before, files.pipe_generation()))
        })
        .and_then(|(attempt, before, after)| {
            notify_pipe_change(before, after);
            attempt
        });
        let attempt = match result {
            Ok(attempt) => attempt?,
            Err(_) if batch.done != 0 => return Some(batch.done as isize),
            Err(e) => return Some(e),
        };
        match attempt {
            Attempt::Done(count) => return Some(count as isize),
            Attempt::Batch(n, datagrams) => {
                let mut pressure = false;
                for sent in datagrams {
                    if let Some(receiver) = sent.readable {
                        UDP_READERS.wake_matching(|id| *id == receiver);
                    }
                    pressure |= sent.pressure;
                }
                if pressure {
                    task::suspend_current_and_run_next();
                }
                return Some(n as isize);
            }
            Attempt::Datagram(sent) => {
                if let Some(receiver) = sent.readable {
                    UDP_READERS.wake_matching(|id| *id == receiver);
                }
                // Do not hold the VFS or network borrow over a context switch.
                if sent.pressure {
                    task::suspend_current_and_run_next();
                }
                return Some(sent.bytes as isize);
            }
            Attempt::WaitLocal(generation) => {
                if task::disk_suite::signals::current_has_deliverable() {
                    if batch.done != 0 {
                        return Some(batch.done as isize);
                    }
                    return Some(task::disk_suite::signals::ERESTARTSYS);
                }
                park_file_waiter(generation, batch.end.map(|t| t as usize), interest);
            }
            Attempt::Wait { socket, timeout_us } => {
                let now = timer::get_time();
                if expected.is_none()
                    && let Some(timeout_us) = timeout_us
                {
                    let ticks = (u128::from(timeout_us) * timer::frequency() as u128)
                        .div_ceil(1_000_000)
                        .min(usize::MAX as u128) as usize;
                    deadline = Some(now.saturating_add(ticks));
                }
                if let Some(end) = batch.end {
                    deadline = Some(deadline.map_or(end as usize, |d| d.min(end as usize)));
                }
                if deadline.is_some_and(|end| now >= end) {
                    if batch.done != 0 {
                        return Some(batch.done as isize);
                    }
                    return Some(if id == 203 { -115 } else { -11 });
                }
                if task::disk_suite::signals::current_has_deliverable() {
                    if batch.done != 0 {
                        return Some(batch.done as isize);
                    }
                    return Some(if deadline.is_some() {
                        -4
                    } else {
                        task::disk_suite::signals::ERESTARTSYS
                    });
                }
                expected = Some(socket);
                let next = network_deadline(deadline);
                if matches!(id, 63 | 65 | 207 | 212 | 243)
                    && crate::ipv4::udp::queued(socket).is_some()
                {
                    // Keep the bounded wake for wire traffic, close and signals.
                    UDP_READERS.park_with_interest(socket, Some(next), || {
                        crate::ipv4::udp::queued(socket) == Some(false)
                    });
                } else {
                    task::sleep_until(next);
                }
            }
        }
    }
}

#[cfg(feature = "ltp-job-groups")]
pub(crate) fn begin_scratch(pid: usize) {
    FILES.exclusive_access().begin_scratch(pid);
}
#[cfg(feature = "ltp-job-groups")]
pub(crate) fn take_scratch(allow: bool) -> Option<alloc::string::String> {
    with_process_files(|files| Ok(files.take_scratch(allow)))
        .ok()
        .flatten()
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn clone_files(
    parent_tgid: usize,
    parent_tid: usize,
    child_tid: usize,
    thread: bool,
    share_files: bool,
    share_fs: bool,
    (new_net, new_cgroup, new_mnt, into): (bool, bool, bool, Option<usize>),
) -> Result<(), isize> {
    let mut files = FILES.exclusive_access();
    if thread {
        files.clone_files(
            parent_tgid,
            parent_tid,
            child_tid,
            true,
            share_files,
            share_fs,
        )
    } else {
        files.clone_process_files(
            parent_tgid,
            parent_tid,
            child_tid,
            share_files,
            share_fs,
            new_net,
            new_mnt,
        )?;
        let mut prepare = || -> Result<(), isize> {
            if let Some(fd) = into {
                let caller = crate::task::current_task().ok_or(-3isize)?;
                let credentials = *caller.credentials.exclusive_access();
                files.cgroup_move_child(child_tid, fd, credentials)?;
            }
            if new_cgroup {
                files.cgroup_new_namespace(child_tid)?;
            }
            Ok(())
        };
        if let Err(e) = prepare() {
            files.exit_process(child_tid);
            files.select_task(parent_tgid, parent_tid)?;
            return Err(e);
        }
        Ok(())
    }
}

fn update_files(op: impl FnOnce(&mut FileState)) {
    let mut files = FILES.exclusive_access();
    let before = files.pipe_generation();
    op(&mut files);
    let after = files.pipe_generation();
    drop(files);
    notify_pipe_change(before, after);
}

fn cancel_fifo_open(tid: usize) {
    update_files(|files| files.cancel_fifo_open(tid));
}

pub(crate) fn exit_thread_files(tid: usize) {
    update_files(|files| {
        files.cancel_fifo_open(tid);
        files.cancel_record_lock_wait(tid);
        files.exit_task(tid);
    });
}

pub(crate) fn exit_files(pid: usize) {
    update_files(|files| files.exit_process(pid));
}

pub(crate) fn write_core(bytes: &[u8]) -> Result<(), isize> {
    with_files(|files, fs| files.write_core(fs, bytes))
}

pub(crate) fn load_exec_at(
    at: (usize, usize),
    path: &str,
    output: &mut [u8],
    cached: &mut Option<(u32, usize)>,
) -> Result<(usize, super::vfs::ExecIdentity), isize> {
    with_files(|files, fs| files.load_exec_at(fs, at, path, output, cached))
}

pub(crate) fn load_exec_cached(
    at: (usize, usize),
    path: &str,
    buffer: &mut [u8],
    cache: &mut crate::linux_exec::ExecBufferCache,
) -> Result<crate::linux_exec::CachedExec<usize, super::vfs::ExecIdentity>, isize> {
    with_files(|files, fs| files.load_exec_cached(fs, at, path, buffer, cache))
}

pub(crate) fn exec_identity(path: &str) -> Result<super::vfs::ExecIdentity, isize> {
    with_files(|files, fs| files.exec_identity(fs, path))
}

pub(crate) fn prepare_exec_files() -> Result<super::vfs::ExecFiles, isize> {
    with_process_files(|files| files.prepare_exec_files())
}

pub(crate) fn commit_exec(
    identity: super::vfs::ExecIdentity,
    interpreter: Option<super::vfs::ExecIdentity>,
    prepared: super::vfs::ExecFiles,
) {
    // Sibling teardown can change the selected table after ELF resolution.
    // Rebind the leader before detaching its table and applying FD_CLOEXEC.
    let (before, after) = with_process_files(|files| {
        let before = files.pipe_generation();
        files.set_exec_identity(identity, interpreter);
        files.commit_exec_files(prepared);
        Ok((before, files.pipe_generation()))
    })
    .expect("exec requires a live file table");
    notify_pipe_change(before, after);
}

pub(crate) fn load_user_bytes(address: usize, output: &mut [u8]) -> Result<(), isize> {
    UserMemory::load(address, output)
}

/// One open-file-independent reference shared by all pages of a mapping.
pub(crate) struct MappedNode(pub(crate) MappingSource);

impl MappedNode {
    pub(crate) fn remove(&self, offset: usize, len: usize) -> Result<(), isize> {
        FILES
            .exclusive_access()
            .remove_mapped::<UserMemory>(&self.0, offset, len)
    }

    pub(crate) fn open(fd: usize, shared: bool, prot: u8) -> Result<Self, isize> {
        with_files(|files, fs| files.map_source_prot(fs, fd, shared, prot).map(Self))
    }
}

impl Drop for MappedNode {
    fn drop(&mut self) {
        FILES.exclusive_access().release_mapping(&self.0);
    }
}

pub(crate) fn read_mapped_ext4(
    file: &ext4::MappedFile,
    offset: u64,
    output: &mut [u8; crate::config::PAGE_SIZE],
) -> Result<(), ext4::Error> {
    file.read_page(&mut DiskView, offset, output)
}

pub(crate) fn sysinfo(address: usize) -> isize {
    let uptime = timer::get_time().div_ceil(timer::frequency()) as u64;
    let tasks = crate::task::disk_suite::process_count();
    let pages = FILES.exclusive_access().memory();
    UserMemory::store(address, &pages.sysinfo(uptime, tasks)).map_or_else(|error| error, |()| 0)
}

pub(crate) fn read_syslog(action: i32, address: usize, len: i32) -> isize {
    super::syslog::syslog::<UserMemory>(action, address, len, mm::USER_END)
}

fn sample_vfs_time(refresh: bool) -> Option<u64> {
    use core::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
    static BASE_NS: AtomicU64 = AtomicU64::new(0);
    static BASE_TICKS: AtomicUsize = AtomicUsize::new(0);
    static LAST_NS: AtomicU64 = AtomicU64::new(0);
    static HZ: AtomicUsize = AtomicUsize::new(0);

    let mut hz = HZ.load(Ordering::Relaxed);
    if hz == 0 {
        hz = timer::frequency();
        if hz == 0 {
            return refresh.then(timer::realtime_ns);
        }
        HZ.store(hz, Ordering::Relaxed);
    }
    let now_ticks = timer::get_time();
    let base_ns = BASE_NS.load(Ordering::Relaxed);
    let base_ticks = BASE_TICKS.load(Ordering::Relaxed);
    let resync = (hz / 20).max(1);
    if base_ns != 0 && now_ticks >= base_ticks && now_ticks - base_ticks < resync {
        // The resync interval is 50 ms. Use native division for short
        // deltas without sacrificing precision on high-frequency clocks.
        let ticks = (now_ticks - base_ticks) as u64;
        let delta_ns = match ticks.checked_mul(1_000_000_000) {
            Some(scaled) => scaled / hz as u64,
            None => (ticks as u128 * 1_000_000_000 / hz as u128) as u64,
        };
        let est = base_ns.saturating_add(delta_ns);
        let last = LAST_NS.load(Ordering::Relaxed);
        let ns = est.max(last);
        LAST_NS.store(ns, Ordering::Relaxed);
        return Some(ns);
    }
    let sampled = refresh.then(timer::realtime_ns)?;
    let last = LAST_NS.load(Ordering::Relaxed);
    let ns = sampled.max(last);
    BASE_NS.store(ns, Ordering::Relaxed);
    BASE_TICKS.store(now_ticks, Ordering::Relaxed);
    LAST_NS.store(ns, Ordering::Relaxed);
    Some(ns)
}

// Use the ordinary ABI encoder only for fully resident RAM metadata.
pub(crate) fn resident_stat(
    token: usize,
    id: usize,
    [fd, path, arg, mask, out, _]: [usize; 6],
) -> Option<usize> {
    // SAFETY: interrupts stay masked and both translations remain pinned
    // until the result is copied. Read the entire empty path first, so it
    // can alias the destination. Paths and COW faults use the full VFS.
    unsafe {
        if id != 80 && mm::resident_ptr(token, path, 1, UserAccess::Read)?.read() != 0 {
            return None;
        }
        if id == 291 {
            let dst = mm::resident_ptr(token, out, 256, UserAccess::Write)?;
            let bytes = selected(|fs| fs.resident_statx(fd, arg, mask))?;
            dst.cast::<[u8; 256]>().write(bytes);
        } else {
            let ptr = match id {
                80 => path,
                79 if matches!(mask, 0x1000 | 0x1800) => arg,
                _ => return None,
            };
            let dst = mm::resident_ptr(token, ptr, 128, UserAccess::Write)?;
            let bytes = selected(|fs| fs.resident_stat(fd))?;
            dst.cast::<[u8; 128]>().write(bytes);
        }
    }
    Some(0)
}

// The full task stack owns the wakeup and any scheduling point. Resolve
// every user fragment only once the queue can complete the entire request.
fn page_pipe_io(fd: usize, ptr: usize, len: usize, write: bool) -> Option<usize> {
    let (before, after, count, turn) = {
        let mut files = FILES.exclusive_access();
        let task = crate::task::current_task()?;
        if !files.selected_task(task.tgid(), task.getpid()) {
            files.select_task(task.tgid(), task.getpid()).ok()?;
        }
        let before = files.pipe_generation();
        let count = files.page_pipe_io(fd, len, write, || {
            let token = task.inner_exclusive_access().get_user_token();
            let access = if write {
                UserAccess::Read
            } else {
                UserAccess::Write
            };
            // SAFETY: resolving resident pages never faults or upgrades COW.
            // The single hart cannot switch or remap them until the callback
            // finishes. Pipe slots are never exposed through user mappings.
            unsafe {
                crate::user_copy::page_stream(ptr, len, !write, move |at, n| {
                    mm::resident_ptr(token, at, n, access)
                })
            }
        })?;
        (
            before,
            files.pipe_generation(),
            count,
            files.pipe_at_boundary(fd, write),
        )
    };
    notify_pipe_change(before, after);
    if turn {
        crate::task::yield_at_pipe_boundary();
    }
    Some(count)
}

// Keep a single implementation for inline calls and the full kernel
// stack. Only the latter may wake another task or park the current one.
fn small_io(
    fd: usize,
    ptr: usize,
    len: usize,
    write: bool,
    window: Option<usize>,
) -> Option<usize> {
    let inline = window.is_some();
    const SMALL: usize = 128;
    if len == 0 || len > SMALL {
        return None;
    }
    let access = if write {
        UserAccess::Read
    } else {
        UserAccess::Write
    };
    let mut scratch = [0u8; SMALL];
    let buf = &mut scratch[..len];
    loop {
        let mut park = None;
        let (before, after, count) = {
            // SAFETY: a checked, resident single-page translation with no
            // switch or VM edit between lookup and copy. Do not alias a
            // shared file page with the RAM pool while borrowing the VFS.
            let page =
                mm::resident_ptr(window.unwrap_or_else(current_user_token), ptr, len, access)?;
            if write {
                unsafe { page.copy_to_nonoverlapping(buf.as_mut_ptr(), len) };
            }
            let mut transfer = |files: &mut FileState| {
                let before = files.pipe_generation();
                let count = if files.resident_device_io(fd, buf, write) {
                    Some(len)
                } else {
                    files.resident_pipe_io(fd, buf, write)
                };
                if count.is_none() && !inline && !write {
                    park = files.empty_pipe_wait(fd);
                }
                (before, files.pipe_generation(), count)
            };
            let result = if inline {
                selected(|files| Some(transfer(files)))?
            } else {
                // Only descriptor identity matters for these operations.
                // Neither anonymous pipe pages nor zero/null charge files.
                let mut files = FILES.exclusive_access();
                let caller = crate::task::current_task()?;
                if !files.selected_task(caller.tgid(), caller.getpid()) {
                    files.select_task(caller.tgid(), caller.getpid()).ok()?;
                }
                transfer(&mut files)
            };
            if !write && let Some(n) = result.2 {
                // SAFETY: the VFS borrow has ended. The page is still
                // writable, and peek only initialized the returned prefix.
                unsafe { buf.as_ptr().copy_to_nonoverlapping(page, n) };
            }
            result
        };
        if inline {
            return count;
        }
        if let Some(n) = count {
            notify_pipe_change(before, after);
            return Some(n);
        }
        let interest = park?;
        if signals::current_has_deliverable() {
            return Some(signals::ERESTARTSYS as usize);
        }
        park_file_waiter(after, None, Some(interest));
        // After a wake, repeat both the page walk and the fd lookup.
    }
}

// One hart. Start a new window after any slow call, fault or dispatch,
// before the first bounded series of resident syscalls.
static PATH_WINDOW: UPSafeCell<super::vfs::PathWindow> =
    unsafe { UPSafeCell::new(super::vfs::PathWindow::new()) };

pub(crate) fn start_path_window() {
    PATH_WINDOW.exclusive_access().clear();
}

pub(crate) fn resident_fs(token: usize, op: usize, args: [usize; 6]) -> Option<usize> {
    if op == 57 {
        return selected(|files| files.resident_close(args[0]));
    }
    let ptr = args[1];
    let mut bytes = [0u8; 128];
    let n = bytes
        .len()
        .min(crate::config::PAGE_SIZE - ptr % crate::config::PAGE_SIZE);
    let src = mm::resident_ptr(token, ptr, n, UserAccess::Read)?;
    // SAFETY: one checked user page, no switch. Take a snapshot before
    // borrowing the VFS; the source can itself be file-backed.
    unsafe { src.copy_to_nonoverlapping(bytes.as_mut_ptr(), n) };
    let end = bytes[..n].iter().position(|&b| b == 0)?;
    let path = core::str::from_utf8(&bytes[..end]).ok()?;
    let now = sample_vfs_time(false)?;
    let timestamp = ((now / 1_000_000_000) as i64, (now % 1_000_000_000) as u32);
    with_process_files(|files| {
        let mut window = PATH_WINDOW.exclusive_access();
        Ok(files.resident_path::<UserMemory>(&mut window, op, args, path, timestamp))
    })
    .ok()?
}

pub(crate) fn resident_io(token: usize, op: usize, args: [usize; 6]) -> Option<usize> {
    let [fd, ptr, len, ..] = args;
    if matches!(op, 63 | 64) && len <= 128 {
        if (!PIPE_WAITERS.is_empty() || !POLL_WAITERS.is_empty())
            && !selected(|files| Some(files.node_descriptor(fd)))?
        {
            return None;
        }
        if let Some(n) = small_io(fd, ptr, len, op == 64, Some(token)) {
            return Some(n);
        }
    }

    let timestamp = || {
        let now = sample_vfs_time(false)?;
        Some(((now / 1_000_000_000) as i64, (now % 1_000_000_000) as u32))
    };
    with_process_files(|files| files.resident_ram::<UserMemory>(op, args, timestamp))
        .unwrap_or_else(|errno| Some(errno as usize))
}

struct UserMemory;

impl User for UserMemory {
    fn independent_ram_buffer(ptr: usize, len: usize, store: bool) -> bool {
        let access = if store {
            UserAccess::Write
        } else {
            UserAccess::Read
        };
        mm::resident_user_buffer(current_user_token(), ptr, len, access)
    }

    fn fsize_limit() -> usize {
        crate::task::disk_suite::rlimit::fsize_soft_limit()
    }

    fn nofile_limit() -> usize {
        crate::task::disk_suite::rlimit::nofile_soft_limit()
    }

    fn check(address: usize, len: usize, write: bool) -> bool {
        let access = if write {
            UserAccess::Write
        } else {
            UserAccess::Read
        };
        mm::translated_byte_buffer(current_user_token(), address as *const u8, len, access)
            .is_some()
    }

    fn load(address: usize, output: &mut [u8]) -> Result<(), isize> {
        mm::copy_from_user(current_user_token(), address as *const u8, output).ok_or(-14)
    }

    fn store(address: usize, input: &[u8]) -> Result<(), isize> {
        mm::copy_to_user(current_user_token(), address as *mut u8, input).ok_or(-14isize)
    }

    fn path(address: usize, output: &mut [u8]) -> Result<&str, isize> {
        let bytes = mm::read_user_c_string(current_user_token(), address as *const u8, output)
            .map_err(|error| match error {
                UserStringError::Fault => -14isize,
                UserStringError::TooLong => -36,
            })?;
        core::str::from_utf8(bytes).map_err(|_| -22)
    }

    fn realtime() -> Option<(i64, u32)> {
        let now = sample_vfs_time(true)?;
        Some(((now / 1_000_000_000) as i64, (now % 1_000_000_000) as u32))
    }

    fn console_write(bytes: &[u8]) {
        for &byte in bytes {
            crate::sbi::console_putchar(usize::from(byte));
        }
    }
}
