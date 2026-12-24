// SPDX-License-Identifier: GPL-3.0-only
//! Single-hart adapter for Linux file syscalls in the RV disk profile.
//!
//! 文件系统调用跨越三个阶段。先在当前任务的地址空间内检查参数，再持有 FILES
//! 执行一次操作，最后释放借用并处理通知或休眠。等待返回后重新检查描述符和
//! 用户缓冲区，不能把上一次尝试中的裸指针带到下一次调度。
use super::vfs::{PipeReaders, PipeWake};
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
    if let Some((tgid, pid, cred)) = crate::task::with_current_task_ref(|task| {
        (
            task.tgid(),
            task.getpid(),
            *task.credentials.exclusive_access(),
        )
    }) {
        files.select_task(tgid, pid)?;
        files.credentials = cred;
    }
    let pressure = crate::ipv4::pressure_epoch();
    let before = crate::ipv4::tcp::local_progress();
    let result = op(&mut files);
    drop(files);
    let progress = crate::ipv4::tcp::local_progress() != before;
    if progress || pressure != crate::ipv4::pressure_epoch() {
        NETWORK_POLLERS.wake_matching(|wait| wait.changed());
    }
    if progress {
        TCP_WAITERS.wake_matching(|(id, send)| crate::ipv4::tcp::retry_ready(*id, *send));
    }
    result
}

// Batch-scoped 8-entry direct-mapped 16-byte software TLB and cached batch
// identity for single-hart RV resident calls. Cleared on every
// prepare_resident_batch(); only resident_zero_store may replace a leaf during a batch.
#[derive(Clone, Copy)]
struct ResidentTlbEntry {
    va_page: usize,
    // Low 3 bits: bit 0 = read, bit 1 = write, bit 2 = exec; upper bits = phys_page.
    phys_and_perm: usize,
}

impl ResidentTlbEntry {
    const EMPTY: Self = Self {
        va_page: usize::MAX,
        phys_and_perm: 0,
    };
}

struct ResidentBatch {
    paths: super::vfs::PathWindow,
    tlb: [ResidentTlbEntry; 8],
    fd: super::vfs::FastRamFd,
    token: usize,
    fsize_limit: usize,
    seek_fd: usize,
    seek_off_ptr: usize,
}

static mut RESIDENT_BATCH: ResidentBatch = ResidentBatch {
    paths: super::vfs::PathWindow::new(),
    tlb: [ResidentTlbEntry::EMPTY; 8],
    fd: super::vfs::FastRamFd::EMPTY,
    token: 0,
    fsize_limit: usize::MAX,
    seek_fd: usize::MAX,
    seek_off_ptr: 0,
};

#[inline]
pub(crate) fn resident_seek_hint() -> (usize, usize) {
    // SAFETY: single hart, interrupts masked during resident batch.
    let batch = unsafe { &*core::ptr::addr_of!(RESIDENT_BATCH) };
    (batch.seek_fd, batch.seek_off_ptr)
}

#[inline]
fn sync_resident_seek_hint(files: &mut FileState, batch: &mut ResidentBatch) {
    // 同一批次内描述符没有变化时，已登记的偏移地址仍然有效。
    if !batch.fd.matches(batch.seek_fd)
        && let Some((fd, ptr)) = files.fast_ram_offset_ptr(&batch.fd)
    {
        batch.seek_fd = fd;
        batch.seek_off_ptr = ptr as usize;
    }
}

#[cold]
#[inline(never)]
fn resident_tlb_fill(
    batch: &mut ResidentBatch,
    slot: usize,
    va_page: usize,
    start: usize,
    len: usize,
    offset: usize,
    access: UserAccess,
    need: usize,
) -> Option<(*mut u8, bool)> {
    let (raw_ptr, is_exec) = mm::resident_user_slice(batch.token, start, len, access)?;
    let phys_page = raw_ptr.expose_provenance() - offset;
    let mut perm = need | if is_exec { 4 } else { 0 };
    if matches!(access, UserAccess::Write) {
        // Writable user pages in Linux/Sv39 are also readable in this kernel.
        perm |= 1;
    }
    batch.tlb[slot] = ResidentTlbEntry {
        va_page,
        phys_and_perm: phys_page | perm,
    };
    Some((raw_ptr, is_exec))
}

#[inline]
fn resident_tlb_slice(
    batch: &mut ResidentBatch,
    start: usize,
    len: usize,
    access: UserAccess,
) -> Option<(*mut u8, bool)> {
    const PAGE: usize = crate::config::PAGE_SIZE;
    let offset = start & (PAGE - 1);
    if len == 0 || len > PAGE - offset {
        return None;
    }
    let va_page = start & !(PAGE - 1);
    let slot = (va_page >> 12) & 7;
    let need = match access {
        UserAccess::Read => 1usize,
        UserAccess::Write => 2usize,
    };
    let entry = batch.tlb[slot];
    if entry.va_page == va_page && entry.phys_and_perm & need == need {
        let phys_page = entry.phys_and_perm & !(PAGE - 1);
        return Some((
            core::ptr::with_exposed_provenance_mut(phys_page + offset),
            entry.phys_and_perm & 4 != 0,
        ));
    }
    resident_tlb_fill(batch, slot, va_page, start, len, offset, access, need)
}

// 建立驻留调用所需的进程、线程、权限与地址空间上下文。连续调用只有在
// 这些条件保持一致时才能复用缓存，同一个虚拟地址不能跨 token 直接沿用。
/// Pre-select the active task, credentials, user page table token and fsize
/// limit once before entering a single-hart resident batch.
pub(crate) fn prepare_resident_batch(
    tgid: usize,
    pid: usize,
    cred: crate::linux_credentials::Credentials,
    token: usize,
    fsize_limit: usize,
) -> bool {
    // SAFETY: single hart, interrupts masked before returning to user mode.
    unsafe {
        let batch = &mut *core::ptr::addr_of_mut!(RESIDENT_BATCH);
        batch.paths.clear();
        batch.tlb = [ResidentTlbEntry::EMPTY; 8];
        batch.fd = super::vfs::FastRamFd::EMPTY;
        batch.token = token;
        batch.fsize_limit = fsize_limit;
        batch.seek_fd = usize::MAX;
        batch.seek_off_ptr = 0;
    }
    let mut files = FILES.exclusive_access();
    if files.select_task(tgid, pid).is_err() {
        return false;
    }
    files.credentials = cred;
    true
}

lazy_static! {
    static ref POLL_WAITERS: WaitQueue<super::vfs::LocalFdWait> = WaitQueue::new();
    static ref TCP_WAITERS: WaitQueue<(crate::ipv4::SocketId, bool)> = WaitQueue::new();
    static ref UDP_READERS: WaitQueue<crate::ipv4::SocketId> = WaitQueue::new();
    static ref PIPE_WAITERS: WaitQueue = WaitQueue::new();
    static ref NETWORK_POLLERS: WaitQueue<super::vfs::select::SocketWatch> = WaitQueue::new();
}

// SAFETY: 同 FILES，仅在单核运行的同步操作期间借用，不跨调度持有。
static READERS: UPSafeCell<PipeReaders> = unsafe { UPSafeCell::new(PipeReaders::EMPTY) };

fn notify_pipe_change(before: u64, after: u64) {
    notify_transfer(before, after, None);
}

fn notify_transfer(before: u64, after: u64, short: Option<(u64, bool)>) {
    if before != after {
        while PIPE_WAITERS.wake_one() {}
        NETWORK_POLLERS.wake_matching(|_| true);
        notify_poll_change(short);
    }
}

pub(crate) fn discard_group_file_waiters(tgid: usize) {
    TCP_WAITERS.discard_group(tgid);
    UDP_READERS.discard_group(tgid);
    PIPE_WAITERS.discard_group(tgid);
    NETWORK_POLLERS.discard_group(tgid);
    POLL_WAITERS.discard_group(tgid);
}

fn notify_poll_change(short: Option<(u64, bool)>) {
    let count = POLL_WAITERS.len();
    if count == 0 {
        return;
    }
    let files = FILES.exclusive_access();
    let mut readers = READERS.exclusive_access();
    if let Some((before, write)) = short {
        match readers.transfer(&files, count, before, write) {
            PipeWake::Quiet => return,
            PipeWake::Reader(q) => {
                // 索引只给出候选。实际事件仍由原订阅核实，未命中时全查。
                if POLL_WAITERS
                    .wake_unique(|wait| wait.read_queue(&files) == Some(q) && wait.changed(&files))
                {
                    return;
                }
            }
            PipeWake::Scan => {}
        }
    }

    readers.reset(&files);
    let mut kept = 0;
    POLL_WAITERS.wake_matching(|wait| {
        if wait.changed(&files) {
            return true;
        }
        readers.insert(&files, wait, kept);
        kept += 1;
        false
    });
}

pub(crate) fn discard_file_waiters() {
    TCP_WAITERS.clear();
    UDP_READERS.clear();
    PIPE_WAITERS.clear();
    NETWORK_POLLERS.clear();
    POLL_WAITERS.clear();
    *READERS.exclusive_access() = PipeReaders::EMPTY;
}

// A zero-page store changes the leaf shared by the shadow and user roots.
// Drop the old read translation too, before another resident write can use it.
pub(crate) fn resident_zero_store(address: usize) -> bool {
    // SAFETY: sole hart, interrupts masked, outside any file transfer.
    let batch = unsafe { &mut *core::ptr::addr_of_mut!(RESIDENT_BATCH) };
    if FILES.exclusive_access().cgroup_memory_active()
        || !mm::inline_zero_store(batch.token, address)
    {
        return false;
    }
    batch.tlb[(address / crate::config::PAGE_SIZE) & 7] = ResidentTlbEntry::EMPTY;
    true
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

fn socket_lookup(token: usize) -> impl Fn(usize, usize, bool) -> Option<*mut u8> {
    move |p, n, write| {
        let access = if write {
            UserAccess::Write
        } else {
            UserAccess::Read
        };
        mm::socket_fragment(token, p, n, access)
    }
}

pub(crate) fn resident_socket_io(id: usize, args: [usize; 6]) -> Option<usize> {
    with_process_files(|files| {
        let token = current_user_token();
        // SAFETY: Supervisor entry on the single hart.
        // No user execution or address-space edits in this VFS operation.
        Ok(unsafe { files.resident_socket_io(id, args, socket_lookup(token)) })
    })
    .ok()?
}

// The full task stack owns the wakeup and any scheduling point. Resolve
// every user fragment only once the queue can complete the entire request.
fn page_pipe_io(
    fd: usize,
    ptr: usize,
    len: usize,
    write: bool,
    retry: Option<super::vfs::LocalFdWait>,
) -> Option<usize> {
    let (before, after, count, turn) = {
        let mut files = FILES.exclusive_access();
        let task = crate::task::current_task()?;
        if !files.selected_task(task.tgid(), task.getpid()) {
            files.select_task(task.tgid(), task.getpid()).ok()?;
        }
        let before = files.pipe_generation();
        if retry.is_some_and(|wait| !wait.same_pipe_reader(&files, fd)) {
            return None;
        }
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

fn small_io(fd: usize, ptr: usize, len: usize, write: bool) -> Option<usize> {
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
        let (before, after, count, poll) = {
            // SAFETY: a checked, resident single-page translation with no
            // switch or VM edit between lookup and copy. Do not alias a
            // shared file page with the RAM pool while borrowing the VFS.
            let page = mm::resident_ptr(current_user_token(), ptr, len, access)?;
            if write {
                unsafe { page.copy_to_nonoverlapping(buf.as_mut_ptr(), len) };
            }
            let mut transfer = |files: &mut FileState| {
                let before = files.pipe_generation();
                let poll = files.local_poll_generation().0;
                let count = if files.resident_device_io(fd, buf, write) {
                    Some(len)
                } else {
                    files.resident_pipe_io(fd, buf, write)
                };
                if count.is_none() && !write {
                    park = files.empty_pipe_wait(fd);
                }
                (before, files.pipe_generation(), count, poll)
            };
            let result = {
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
        if let Some(n) = count {
            notify_transfer(before, after, Some((poll, write)));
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

pub(crate) fn resident_fs(op: usize, args: [usize; 6]) -> Option<usize> {
    // Open, unlink and close can invalidate both pinned pages and offset hints.
    let batch = unsafe { &mut *core::ptr::addr_of_mut!(RESIDENT_BATCH) };
    batch.fd = super::vfs::FastRamFd::EMPTY;
    batch.seek_fd = usize::MAX;
    batch.seek_off_ptr = 0;
    if op == 57 {
        return FILES.exclusive_access().resident_close(args[0]);
    }
    let mut bytes = [0; 128];
    let path = resident_name(batch, args[1], &mut bytes)?;
    let now = sample_vfs_time(false)?;
    FILES
        .exclusive_access()
        .resident_path::<UserMemory>(&mut batch.paths, op, args, path, now)
}

#[inline]
fn resident_name<'a>(
    batch: &mut ResidentBatch,
    ptr: usize,
    bytes: &'a mut [u8; 128],
) -> Option<&'a str> {
    let n = bytes
        .len()
        .min(crate::config::PAGE_SIZE - ptr % crate::config::PAGE_SIZE);
    let (src, _) = resident_tlb_slice(batch, ptr, n, UserAccess::Read)?;
    // SAFETY: one checked user page, no switch. Take a snapshot before
    // borrowing the VFS; the source can itself be file-backed.
    let src = unsafe { core::slice::from_raw_parts(src, n) };
    super::vfs::PathWindow::snapshot(bytes, src)
}

// 此层返回 None 表示留给其他系统调用分发器。它与文件层内部的阻塞重试
// 语义不同，已处理的错误码和短传输也要作为本层最终结果返回。
pub(crate) fn file_syscall(id: usize, args: [usize; 6]) -> Option<isize> {
    if matches!(id, 63 | 64)
        && let Some(value) = match args[2] {
            1..=128 => small_io(args[0], args[1], args[2], id == 64),
            n if n >= 4096 && n.is_multiple_of(4096) => {
                page_pipe_io(args[0], args[1], n, id == 64, None)
            }
            _ => None,
        }
    {
        return Some(value as isize);
    }
    if matches!(id, 62 | 63 | 64 | 67 | 68 | 82 | 83) {
        let fast = with_process_files(|files| match id {
            62 => files.try_ram_lseek(args[0], args[1] as i64, args[2]),
            63 => files.try_ram_read_at::<UserMemory>(
                args[0],
                args[1],
                args[2],
                None,
                UserMemory::realtime,
            ),
            64 => files.try_ram_write_at::<UserMemory>(
                args[0],
                args[1],
                args[2],
                None,
                UserMemory::realtime,
            ),
            67 => files.try_ram_read_at::<UserMemory>(
                args[0],
                args[1],
                args[2],
                Some(args[3] as i64),
                UserMemory::realtime,
            ),
            68 => files.try_ram_write_at::<UserMemory>(
                args[0],
                args[1],
                args[2],
                Some(args[3] as i64),
                UserMemory::realtime,
            ),
            82 | 83 => files.try_ram_sync(args[0]),
            _ => Ok(None),
        });
        match fast {
            Ok(Some(value)) => return Some(value as isize),
            Err(error) => return Some(error),
            Ok(None) => {}
        }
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

/// Only a ready, single regular-file set without a mask or nonzero timeout.
/// The original syscall handles faults, mixed sets and any need to sleep.
#[inline(never)]
pub(crate) fn resident_select(
    [n, read, write, except, time, sigarg]: [usize; 6],
) -> Option<(usize, bool)> {
    if !(1..=super::vfs::MAX_FDS).contains(&n) || except != 0 || (read == 0) == (write == 0) {
        return None;
    }
    let token = current_user_token();
    if sigarg != 0 {
        let (sig_ptr, _) = mm::resident_user_slice(token, sigarg, 16, UserAccess::Read)?;
        // SAFETY: validated 16-byte readable slice on this stopped hart.
        let mask_ptr = unsafe { sig_ptr.cast::<usize>().read_unaligned() };
        if mask_ptr != 0 {
            return None;
        }
    }
    let ptr = read | write;
    let len = n.div_ceil(64) * 8;
    if time != 0 {
        // The full path also writes back the remaining duration last.
        if ptr < time.checked_add(16)? && time < ptr.checked_add(len)? {
            return None;
        }
        let (ts_ptr, _) = mm::resident_user_slice(token, time, 16, UserAccess::Read)?;
        // SAFETY: validated 16-byte readable slice on this stopped hart.
        let ts = unsafe { core::slice::from_raw_parts(ts_ptr, 16) };
        if ts != [0; 16] {
            return None;
        }
    }
    let (set_ptr, is_exec) = mm::resident_user_slice(token, ptr, len, UserAccess::Write)?;
    // Verify read permission too (in case of write-only mapping).
    mm::resident_user_slice(token, ptr, len, UserAccess::Read)?;
    let mut buf = [0; super::vfs::MAX_FDS.div_ceil(64) * 8];
    let set = &mut buf[..len];
    // SAFETY: validated readable/writable slice on this stopped hart.
    unsafe { core::ptr::copy_nonoverlapping(set_ptr, set.as_mut_ptr(), len) };
    let ready = FILES.exclusive_access().regular_ready(n, set)?;
    // SAFETY: validated writable slice on this stopped hart.
    unsafe { core::ptr::copy_nonoverlapping(set.as_ptr(), set_ptr, len) };
    Some((ready, is_exec))
}

// 不同 ABI 把超时和临时信号掩码放在不同参数中。先规范化等待条件，
// 再反复检查就绪项，避免一次无关唤醒把相对等待时间重新算满。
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
        if sockets && let Some(s) = select {
            let mut watch = super::vfs::select::SocketWatch::default();
            watch.watch(&FILES.exclusive_access(), s);
            NETWORK_POLLERS.park_with_interest(watch, wake_at, || {
                FILES.exclusive_access().pipe_generation() == generation
                    && !signals::current_has_deliverable()
            });
        } else {
            park_file_waiter(generation, wake_at, interest);
        }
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
                // 进程目录按需生成。快照过期时先更新再以原参数重做查询，
                // 这条路径没有可等待的设备事件，不能把它挂到管道队列。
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
            notify_poll_change(None);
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
        // Only retry a read which has not transferred any bytes.
        // Re-select the caller, revalidate the endpoint and resolve the entire
        // user destination again. Partial data, EOF, signals, changed mappings
        // or a replaced fd still go through the regular retry above.
        if id == 63
            && args[2] >= crate::config::PAGE_SIZE
            && args[2].is_multiple_of(crate::config::PAGE_SIZE)
            && interest.is_some()
            && unix_wait.is_none()
            && wake_at.is_none()
            && !signals::current_has_deliverable()
            && let Some(count) = page_pipe_io(args[0], args[1], args[2], false, interest)
        {
            return Ok(count as isize);
        }
    }
}

// 准备休眠前最后核对一次事件代次。若检查就绪状态之后已经发生变化，
// 直接返回上层重新观察，避免错过刚到达的通知。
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
        POLL_WAITERS.park_with_interest(wait, deadline, || {
            if !unchanged() {
                return false;
            }
            // 只有确定进入等待的任务才加入索引，引用在实际调度前释放。
            READERS
                .exclusive_access()
                .insert(&FILES.exclusive_access(), &wait, POLL_WAITERS.len());
            true
        });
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
            if matches!(id, 206 | 207) && (1..=crate::config::PAGE_SIZE).contains(&args[2]) {
                // SAFETY: the current root cannot change until this attempt
                // has returned and released the file and network borrows.
                if let Some(done) = unsafe {
                    files.checked_socket_io(id, args, expected, socket_lookup(current_user_token()))
                } {
                    return Ok((done, before, files.pipe_generation()));
                }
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
            Attempt::Yield(count) => {
                task::suspend_current_and_run_next();
                return Some(count as isize);
            }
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
            Attempt::Wait {
                socket,
                tcp_send,
                timeout_us,
            } => {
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
                let starting =
                    id == 203 && expected.is_none() && crate::ipv4::tcp::connecting_locally(socket);
                let reply = expected.is_none()
                    && deadline.is_none()
                    && matches!(id, 63 | 65 | 207 | 212)
                    && crate::ipv4::take_local_turn(socket);
                expected = Some(socket);
                if reply || starting {
                    // Let another runnable local endpoint make progress once.
                    // A reply or completed handshake needs an immediate retry.
                    task::suspend_current_and_run_next();
                    if reply || !crate::ipv4::tcp::connecting_locally(socket) {
                        continue;
                    }
                }
                // A SYN still queued after that turn uses the normal TCP
                // waiter. listen() installs its passive slots before polling.
                // With no listener the next regular network poll delivers
                // the RST. Never resubmit a failed active open.
                let next = network_deadline(deadline);
                if let Some(send) = tcp_send {
                    TCP_WAITERS.park_with_interest((socket, send), Some(next), || {
                        !signals::current_has_deliverable()
                    });
                } else if matches!(id, 63 | 65 | 207 | 212 | 243)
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

// 比较变更前后的管道代次，在释放 FILES 排他借用之后才通知等待者。
// 被唤醒任务重新检查条件时也需要这份文件状态。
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

struct VfsClock {
    hz: usize,
    ns_per_tick: u64,
    resync: usize,
    base_ticks: usize,
    base_sec: u64,
    base_nsec: u32,
    last_sec: u64,
    last_nsec: u32,
}

static mut VFS_CLOCK: VfsClock = VfsClock {
    hz: 0,
    ns_per_tick: 0,
    resync: 1,
    base_ticks: 0,
    base_sec: 0,
    base_nsec: 0,
    last_sec: 0,
    last_nsec: 0,
};

#[cold]
#[inline(never)]
fn sample_vfs_time_slow(clk: &mut VfsClock, refresh: bool, now_ticks: usize) -> Option<(i64, u32)> {
    if clk.hz == 0 {
        let hz = timer::frequency();
        if hz == 0 {
            let ns = refresh.then(timer::realtime_ns)?;
            return Some(((ns / 1_000_000_000) as i64, (ns % 1_000_000_000) as u32));
        }
        clk.hz = hz;
        clk.ns_per_tick = if 1_000_000_000usize.is_multiple_of(hz) {
            (1_000_000_000usize / hz) as u64
        } else {
            0
        };
        clk.resync = (hz / 20).max(1);
    }
    if clk.base_sec != 0 && now_ticks >= clk.base_ticks && now_ticks - clk.base_ticks < clk.resync {
        let dt = (now_ticks - clk.base_ticks) as u64;
        let delta_ns = ((u128::from(dt) * 1_000_000_000) / clk.hz as u128) as u64;
        let mut sec = clk.base_sec;
        let mut nsec = u64::from(clk.base_nsec) + delta_ns;
        if nsec >= 1_000_000_000 {
            sec = sec.saturating_add(1);
            nsec -= 1_000_000_000;
        }
        let nsec = nsec as u32;
        if (sec, nsec) < (clk.last_sec, clk.last_nsec) {
            return Some((clk.last_sec as i64, clk.last_nsec));
        }
        clk.last_sec = sec;
        clk.last_nsec = nsec;
        return Some((sec as i64, nsec));
    }
    let sampled = refresh.then(timer::realtime_ns)?;
    let sec = sampled / 1_000_000_000;
    let nsec = (sampled % 1_000_000_000) as u32;
    let (sec, nsec) = if (sec, nsec) < (clk.last_sec, clk.last_nsec) {
        (clk.last_sec, clk.last_nsec)
    } else {
        (sec, nsec)
    };
    clk.base_sec = sec;
    clk.base_nsec = nsec;
    clk.base_ticks = now_ticks;
    clk.last_sec = sec;
    clk.last_nsec = nsec;
    Some((sec as i64, nsec))
}

#[inline]
fn sample_vfs_time_at(refresh: bool, now_ticks: usize) -> Option<(i64, u32)> {
    // SAFETY: single hart with interrupts masked during kernel/resident syscalls.
    let clk = unsafe { &mut *core::ptr::addr_of_mut!(VFS_CLOCK) };
    if clk.ns_per_tick != 0
        && clk.base_sec != 0
        && now_ticks >= clk.base_ticks
        && now_ticks - clk.base_ticks < clk.resync
    {
        let delta_ns = ((now_ticks - clk.base_ticks) as u64).wrapping_mul(clk.ns_per_tick);
        let mut sec = clk.base_sec;
        let mut nsec = u64::from(clk.base_nsec) + delta_ns;
        if nsec >= 1_000_000_000 {
            sec = sec.saturating_add(1);
            nsec -= 1_000_000_000;
        }
        let nsec = nsec as u32;
        if (sec, nsec) < (clk.last_sec, clk.last_nsec) {
            return Some((clk.last_sec as i64, clk.last_nsec));
        }
        clk.last_sec = sec;
        clk.last_nsec = nsec;
        return Some((sec as i64, nsec));
    }
    sample_vfs_time_slow(clk, refresh, now_ticks)
}

#[inline]
fn sample_vfs_time(refresh: bool) -> Option<(i64, u32)> {
    sample_vfs_time_at(refresh, timer::get_time())
}

// Memory devices need no file timestamps. Check the live descriptor and
// notification guards after preflighting the entire user range, even when
// the VFS clock needs a refresh. A cached regular RAM fd cannot be a device.
#[inline]
fn resident_device(
    files: &FileState,
    batch: &ResidentBatch,
    fd: usize,
    len: usize,
    offset: Option<i64>,
    write: bool,
) -> bool {
    offset.is_none() && !batch.fd.matches(fd) && files.resident_device_fd(fd, len, write)
}

// The supervisor window has RAM only. FILES already has the active task and
// credentials selected by prepare_resident_batch(). Fall back cleanly before
// touching file state if the timestamp needs RTC or a buffer needs a fault.
#[inline(never)]
pub(crate) fn resident_lseek(fd: usize, delta: i64, whence: usize) -> Option<(usize, bool)> {
    // SAFETY: single hart, interrupts masked; RESIDENT_BATCH cleared on every batch entry.
    let batch = unsafe { &mut *core::ptr::addr_of_mut!(RESIDENT_BATCH) };
    let mut files = FILES.exclusive_access();
    let res = files.fast_ram_lseek(&mut batch.fd, fd, delta, whence);
    sync_resident_seek_hint(&mut files, batch);
    match res {
        Ok(Some(pos)) => Some((pos, false)),
        Err(errno) => Some((errno as usize, false)),
        Ok(None) => None,
    }
}

#[inline(never)]
pub(crate) fn resident_sync(fd: usize) -> Option<(usize, bool)> {
    // SAFETY: single hart, interrupts masked; RESIDENT_BATCH cleared on every batch entry.
    let batch = unsafe { &mut *core::ptr::addr_of_mut!(RESIDENT_BATCH) };
    match FILES.exclusive_access().fast_ram_sync(&mut batch.fd, fd) {
        Ok(Some(val)) => Some((val, false)),
        Err(errno) => Some((errno as usize, false)),
        Ok(None) => None,
    }
}

#[cold]
#[inline(never)]
fn resident_ram_rw_crosspage(
    batch: &mut ResidentBatch,
    fd: usize,
    ptr: usize,
    len: usize,
    offset: Option<i64>,
    write: bool,
    access: UserAccess,
    now_ticks: usize,
) -> Option<(usize, bool)> {
    const MAX_INLINE_SLICES: usize = 16;
    let mut slices = [(core::ptr::null_mut::<u8>(), 0usize); MAX_INLINE_SLICES];
    let mut count = 0usize;
    let mut wrote_exec = false;
    if !push_resident_slices(
        batch,
        ptr,
        len,
        access,
        !write,
        &mut slices,
        &mut count,
        &mut wrote_exec,
    ) {
        return None;
    }
    let mut files = FILES.exclusive_access();
    if resident_device(&files, batch, fd, len, offset, write) {
        if !write {
            for &(dst, n) in &slices[..count] {
                // SAFETY: all slices were preflighted as writable above.
                unsafe { super::vfs::fast_zero_bytes(dst, n) };
            }
        }
        return Some((len, wrote_exec));
    }
    let now = sample_vfs_time_at(false, now_ticks)?;
    let fsize = if write { batch.fsize_limit } else { usize::MAX };
    // SAFETY: every slice in `slices[..count]` was validated resident with required permission.
    let res = unsafe {
        files.fast_ram_vector_raw(
            &mut batch.fd,
            fd,
            &slices[..count],
            write,
            offset,
            fsize,
            || Some(now),
        )
    };
    sync_resident_seek_hint(&mut files, batch);
    match res {
        Ok(Some(n)) => Some((n, wrote_exec)),
        Err(errno) => Some((errno as usize, false)),
        Ok(None) => None,
    }
}

#[inline(never)]
pub(crate) fn resident_ram_read(
    fd: usize,
    ptr: usize,
    len: usize,
    offset: Option<i64>,
    now_ticks: usize,
) -> Option<(usize, bool)> {
    if len == 0 {
        return None;
    }
    // SAFETY: single hart, interrupts masked; RESIDENT_BATCH cleared on every batch entry.
    let batch = unsafe { &mut *core::ptr::addr_of_mut!(RESIDENT_BATCH) };
    let Some((raw_ptr, is_exec)) = resident_tlb_slice(batch, ptr, len, UserAccess::Write) else {
        return resident_ram_rw_crosspage(
            batch,
            fd,
            ptr,
            len,
            offset,
            false,
            UserAccess::Write,
            now_ticks,
        );
    };
    let mut files = FILES.exclusive_access();
    if resident_device(&files, batch, fd, len, offset, false) {
        // SAFETY: validated writable slice, only /dev/zero reads reach here.
        unsafe { super::vfs::fast_zero_bytes(raw_ptr, len) };
        return Some((len, is_exec));
    }
    let now = sample_vfs_time_at(false, now_ticks)?;
    // SAFETY: `raw_ptr..raw_ptr+len` is a validated resident writable single user page.
    let res =
        unsafe { files.fast_ram_read_raw(&mut batch.fd, fd, raw_ptr, len, offset, || Some(now)) };
    sync_resident_seek_hint(&mut files, batch);
    match res {
        Ok(Some(n)) => Some((n, is_exec)),
        Err(errno) => Some((errno as usize, false)),
        Ok(None)
            if offset.is_none()
                && len <= 128
                && PIPE_WAITERS.is_empty()
                && POLL_WAITERS.is_empty()
                && NETWORK_POLLERS.is_empty() =>
        {
            let mut scratch = [0u8; 128];
            let buf = &mut scratch[..len];
            let n = files.resident_pipe_io(fd, buf, false)?;
            unsafe { buf.as_ptr().copy_to_nonoverlapping(raw_ptr, n) };
            Some((n, is_exec))
        }
        Ok(None) => None,
    }
}

#[inline(never)]
pub(crate) fn resident_ram_write(
    fd: usize,
    ptr: usize,
    len: usize,
    offset: Option<i64>,
    now_ticks: usize,
) -> Option<(usize, bool)> {
    if len == 0 {
        return None;
    }
    // SAFETY: single hart, interrupts masked; RESIDENT_BATCH cleared on every batch entry.
    let batch = unsafe { &mut *core::ptr::addr_of_mut!(RESIDENT_BATCH) };
    let Some((raw_ptr, _)) = resident_tlb_slice(batch, ptr, len, UserAccess::Read) else {
        return resident_ram_rw_crosspage(
            batch,
            fd,
            ptr,
            len,
            offset,
            true,
            UserAccess::Read,
            now_ticks,
        );
    };
    let mut files = FILES.exclusive_access();
    if resident_device(&files, batch, fd, len, offset, true) {
        return Some((len, false));
    }
    let now = sample_vfs_time_at(false, now_ticks)?;
    // SAFETY: `raw_ptr..raw_ptr+len` is a validated resident readable single user page.
    let res = unsafe {
        files.fast_ram_write_raw(
            &mut batch.fd,
            fd,
            raw_ptr.cast_const(),
            len,
            offset,
            batch.fsize_limit,
            || Some(now),
        )
    };
    sync_resident_seek_hint(&mut files, batch);
    match res {
        Ok(Some(n)) => Some((n, false)),
        Err(errno) => Some((errno as usize, false)),
        Ok(None)
            if offset.is_none()
                && len <= 128
                && PIPE_WAITERS.is_empty()
                && POLL_WAITERS.is_empty()
                && NETWORK_POLLERS.is_empty() =>
        {
            let mut scratch = [0u8; 128];
            let buf = &mut scratch[..len];
            unsafe { crate::user_copy::copy(raw_ptr, buf.as_mut_ptr(), len) };
            files.resident_pipe_io(fd, buf, true).map(|n| (n, false))
        }
        Ok(None) => None,
    }
}

// 按页裁剪每段长度，保留原请求的访问方向。连续的虚拟区间可能落在不同
// 物理页上，写入用户页时还要记录是否触及可执行映射。
#[allow(clippy::too_many_arguments)]
fn push_resident_slices(
    batch: &mut ResidentBatch,
    mut base: usize,
    mut rem: usize,
    access: UserAccess,
    track_exec: bool,
    slices: &mut [(*mut u8, usize)],
    count: &mut usize,
    wrote_exec: &mut bool,
) -> bool {
    while rem > 0 {
        if *count >= slices.len() {
            return false;
        }
        let step = rem.min(crate::config::PAGE_SIZE - (base & (crate::config::PAGE_SIZE - 1)));
        let Some((raw_ptr, is_exec)) = resident_tlb_slice(batch, base, step, access) else {
            return false;
        };
        slices[*count] = (raw_ptr, step);
        *count += 1;
        if track_exec && is_exec {
            *wrote_exec = true;
        }
        base = match base.checked_add(step) {
            Some(next) => next,
            None => return false,
        };
        rem -= step;
    }
    true
}

#[inline(never)]
pub(crate) fn resident_ram_iov(
    fd: usize,
    ptr: usize,
    vectors: usize,
    offset: Option<i64>,
    write: bool,
    now_ticks: usize,
) -> Option<(usize, bool)> {
    const MAX_INLINE_IOV: usize = 8;
    const MAX_INLINE_SLICES: usize = 16;
    if vectors == 0 || vectors > MAX_INLINE_IOV {
        return None;
    }
    // SAFETY: single hart, interrupts masked; RESIDENT_BATCH cleared on every batch entry.
    let batch = unsafe { &mut *core::ptr::addr_of_mut!(RESIDENT_BATCH) };
    let iov_bytes = vectors * 16;
    let mut iov_buf = [0u8; MAX_INLINE_IOV * 16];
    if let Some((iov_ptr, _)) = resident_tlb_slice(batch, ptr, iov_bytes, UserAccess::Read) {
        // SAFETY: validated `iov_bytes` readable iovec array in one resident page.
        unsafe { core::ptr::copy_nonoverlapping(iov_ptr, iov_buf.as_mut_ptr(), iov_bytes) };
    } else {
        // Handle an iovec array spanning a page boundary without faulting.
        let mut iov_slices = [(core::ptr::null_mut::<u8>(), 0usize); 2];
        let mut iov_count = 0usize;
        let mut dummy = false;
        if !push_resident_slices(
            batch,
            ptr,
            iov_bytes,
            UserAccess::Read,
            false,
            &mut iov_slices,
            &mut iov_count,
            &mut dummy,
        ) {
            return None;
        }
        let mut copied = 0usize;
        for &(src, step) in &iov_slices[..iov_count] {
            // SAFETY: validated readable resident slices totaling `iov_bytes`.
            unsafe { core::ptr::copy_nonoverlapping(src, iov_buf.as_mut_ptr().add(copied), step) };
            copied += step;
        }
    }
    let access = if write {
        UserAccess::Read
    } else {
        UserAccess::Write
    };
    let mut slices = [(core::ptr::null_mut::<u8>(), 0usize); MAX_INLINE_SLICES];
    let mut count = 0usize;
    let mut wrote_exec = false;
    for i in 0..vectors {
        let entry = &iov_buf[i * 16..(i + 1) * 16];
        let base = usize::from_le_bytes(entry[..8].try_into().unwrap());
        let part = usize::from_le_bytes(entry[8..16].try_into().unwrap());
        if part > isize::MAX as usize {
            return Some((-22isize as usize, false)); // EINVAL
        }
        if part != 0
            && !push_resident_slices(
                batch,
                base,
                part,
                access,
                !write,
                &mut slices,
                &mut count,
                &mut wrote_exec,
            )
        {
            return None;
        }
    }
    let now = sample_vfs_time_at(false, now_ticks)?;
    let fsize = if write { batch.fsize_limit } else { usize::MAX };
    let mut files = FILES.exclusive_access();
    // SAFETY: every slice in `slices[..count]` was validated resident with required permission.
    let res = unsafe {
        files.fast_ram_vector_raw(
            &mut batch.fd,
            fd,
            &slices[..count],
            write,
            offset,
            fsize,
            || Some(now),
        )
    };
    sync_resident_seek_hint(&mut files, batch);
    match res {
        Ok(Some(n)) => Some((n, wrote_exec)),
        Err(errno) => Some((errno as usize, false)),
        Ok(None) => None,
    }
}

#[inline(never)]
pub(crate) fn resident_stat(
    fd: usize,
    path: Option<(usize, usize)>,
    out: usize,
) -> Option<(usize, bool)> {
    // SAFETY: single hart, interrupts masked; RESIDENT_BATCH cleared on every batch entry.
    let batch = unsafe { &mut *core::ptr::addr_of_mut!(RESIDENT_BATCH) };
    let (dst, is_exec) = resident_tlb_slice(batch, out, 128, UserAccess::Write)?;
    let bytes = if let Some((addr, flags)) = path {
        let mut buf = [0; 128];
        let name = resident_name(batch, addr, &mut buf)?;
        FILES
            .exclusive_access()
            .resident_stat_at(&mut batch.paths, fd, name, flags)?
    } else {
        FILES.exclusive_access().resident_stat(fd)?
    };
    // SAFETY: validated 128-byte writable user slice.
    unsafe { super::vfs::fast_copy_bytes(bytes.as_ptr(), dst, 128) };
    Some((0, is_exec))
}

#[inline(never)]
pub(crate) fn resident_statx(
    fd: usize,
    path: usize,
    flags: usize,
    mask: usize,
    out: usize,
) -> Option<(usize, bool)> {
    // SAFETY: single hart, interrupts masked; RESIDENT_BATCH cleared on every batch entry.
    let batch = unsafe { &mut *core::ptr::addr_of_mut!(RESIDENT_BATCH) };
    let mut buf = [0; 128];
    let name = resident_name(batch, path, &mut buf)?;
    let (dst, is_exec) = resident_tlb_slice(batch, out, 256, UserAccess::Write)?;
    let bytes =
        FILES
            .exclusive_access()
            .resident_statx_at(&mut batch.paths, fd, name, flags, mask)?;
    // SAFETY: validated 256-byte writable user slice.
    unsafe { super::vfs::fast_copy_bytes(bytes.as_ptr(), dst, 256) };
    Some((0, is_exec))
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
        mm::check_user_range(current_user_token(), address, len, access)
    }

    fn load(address: usize, output: &mut [u8]) -> Result<(), isize> {
        mm::copy_from_user(current_user_token(), address as *const u8, output).ok_or(-14)
    }

    fn store(address: usize, input: &[u8]) -> Result<(), isize> {
        mm::copy_to_user(current_user_token(), address as *mut u8, input).ok_or(-14isize)
    }

    fn zero_user(address: usize, len: usize) -> Result<(), isize> {
        mm::zero_user(current_user_token(), address as *mut u8, len).ok_or(-14isize)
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
        sample_vfs_time(true)
    }

    fn console_write(bytes: &[u8]) {
        for &byte in bytes {
            crate::sbi::console_putchar(usize::from(byte));
        }
    }
}
