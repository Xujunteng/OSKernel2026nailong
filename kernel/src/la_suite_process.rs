// SPDX-License-Identifier: GPL-3.0-only
//! Single-hart disk-suite processes and threads. Switching address spaces maps
//! the target's resident image and stack. Threads in a group share that
//! backing and save their GPR/FPU contexts independently.
//!
//! 读本文件时先区分任务槽、线程组首领与地址空间。`slot` 定位寄存器和等待原因，
//! `group` 定位组级资源，首领的 `vm` 决定应安装的映射。共享内存不等于共享寄存器。
//! `run` 外层负责选取可运行任务和处理阻塞，内层只处理能在当前地址空间完成的请求。
//! 判断一次重试是否正确，先看用户 PC 是否已经推进，再看页翻译和文件提示是否仍有效。
use super::*;
use crate::la::{constant_clock, timer};
use crate::la_signals::{Actions, Pending, SIGCONT, SIGSTOP, SignalInfo, Signals, validate_kill};
use crate::la_user_elf::ImageMapping;
use crate::linux_times::{CpuTimes, clock_ticks, itimer::CpuTimers};
use crate::vfs::User;

#[path = "la_suite_idle.rs"]
mod idle;
#[path = "la_suite_itimer.rs"]
mod itimer;

#[path = "la_suite_clock.rs"]
mod clock;
#[path = "la_core_dump.rs"]
mod core_dump;

pub(super) const LIMIT: usize = image_pool::PROCESSES; // Number of independent address spaces.
#[path = "la_suite_select.rs"]
mod select;
#[path = "la_suite_socket.rs"]
mod socket;
// Leaders need an image-pool slot; workers only need a task context.
// The extra contexts remain available even with a full process table.
pub(crate) const TASKS: usize = LIMIT + 24;
use crate::linux_altstack as altstack;
#[path = "la_suite_job_control.rs"]
mod job_control;
// arch/loongarch/include/uapi/asm/signal.h
type AltStack = altstack::AltStack<4096>;
#[path = "la_suite_platform.rs"]
mod platform;
#[path = "la_suite_sigframe.rs"]
mod sigframe;
#[path = "la_suite_threads.rs"]
mod threads;
#[path = "la_suite_wait.rs"]
mod wait;
use crate::rt_window::{RtPhase, RtWindow};
use sched::Scheduling;
pub(super) use sigframe::map_sigreturn;
// No page faults, COW or lazy stack population while the user translations
// stay installed. The returned pointer is valid only until the next user entry.
fn resident(ptr: usize, len: usize, write: bool) -> Option<*mut u8> {
    // SAFETY: only the active hart enters this path with PLV3 stopped.
    let offset = unsafe { (&*addr_of!(CURRENT_MAPPING)).private_offset(ptr)? };
    if len == 0 || len > PAGE_SIZE - offset % PAGE_SIZE {
        return None;
    }
    let backing = active_view();
    // SAFETY: private_offset bounds the byte offset in the image/stack pool.
    unsafe {
        let access = (*backing.flags)[offset / PAGE_SIZE];
        if access & (if write { 2 } else { 4 }) == 0 {
            return None;
        }
        if offset < IMAGE_BYTES {
            Some(backing.image_at(offset))
        } else if access & STACK_RESIDENT != 0 {
            Some(backing.stack_at(offset - IMAGE_BYTES))
        } else {
            None
        }
    }
}

// Only an already backed fragment can participate in inline socket I/O.
fn socket_buffer(ptr: usize, len: usize, write: bool) -> Option<*mut u8> {
    if len == 0 || len > PAGE_SIZE - ptr % PAGE_SIZE {
        return None;
    }
    resident(ptr, len, write).or_else(|| suite_vm::resident_anon(ptr, write))
}

#[inline]
fn resident_any(ptr: usize, len: usize, write: bool) -> Option<*mut u8> {
    resident(ptr, len, write).or_else(|| suite_vm::resident_slice(ptr, len, write))
}

// Read and write permissions are independent. Keep both after each has
// been checked for the same translation in the current batch.
type InlineTlb = [(usize, *mut u8, u8); 8];

// 单页提示只适用于本次访问范围。地址位于同一页只解决了边界问题，
// 用户读权限与写权限仍需分别匹配，尤其是首次写入只读零页时。
#[inline]
fn resident_cached(ptr: usize, len: usize, write: bool, tlb: &mut InlineTlb) -> Option<*mut u8> {
    let offset = ptr & (PAGE_SIZE - 1);
    if len == 0 || len > PAGE_SIZE - offset {
        return None;
    }
    let va_page = ptr & !(PAGE_SIZE - 1);
    let slot = (va_page >> 12) & 7;
    let entry = tlb[slot];
    if entry.0 == va_page && entry.2 & (1 << u8::from(write)) != 0 {
        // SAFETY: `offset + len <= PAGE_SIZE`, cached within this single-hart non-VM batch.
        return Some(unsafe { entry.1.add(offset) });
    }
    resident_cached_fill(ptr, len, offset, va_page, slot, write, tlb)
}

#[cold]
#[inline(never)]
fn resident_cached_fill(
    ptr: usize,
    len: usize,
    offset: usize,
    va_page: usize,
    slot: usize,
    write: bool,
    tlb: &mut InlineTlb,
) -> Option<*mut u8> {
    let raw_ptr = resident_any(ptr, len, write)?;
    // SAFETY: `raw_ptr` is `offset` bytes inside its resident physical page.
    let phys_page = unsafe { raw_ptr.sub(offset) };
    let entry = &mut tlb[slot];
    if entry.0 != va_page || entry.1 != phys_page {
        *entry = (va_page, phys_page, 0);
    }
    entry.2 |= 1 << u8::from(write);
    Some(raw_ptr)
}

// 将连续的用户虚拟区间拆成驻留片段。虚拟地址相邻不保证后备页相邻，
// 片段数组耗尽或有页未驻留时，调用方应放弃本次收集，不能先提交已经找到的前缀。
fn push_resident_slices(
    mut base: usize,
    mut rem: usize,
    write: bool,
    tlb: &mut InlineTlb,
    slices: &mut [(*mut u8, usize)],
    count: &mut usize,
) -> bool {
    while rem > 0 {
        if *count >= slices.len() {
            return false;
        }
        let step = rem.min(PAGE_SIZE - (base & (PAGE_SIZE - 1)));
        let Some(raw_ptr) = resident_cached(base, step, write, tlb) else {
            return false;
        };
        slices[*count] = (raw_ptr, step);
        *count += 1;
        base = match base.checked_add(step) {
            Some(next) => next,
            None => return false,
        };
        rem -= step;
    }
    true
}

// 偏移提示保存的是打开描述中的字段地址。它只在对应槽仍归该文件时有效，
// 恢复另一份寄存器现场或复用槽位前要同时撤销编号和指针。
#[inline]
fn sync_la_seek_hint(
    files: &mut crate::vfs::FileState,
    fast_fd: &crate::vfs::FastRamFd,
    ctx: &mut Context,
) {
    if let Some((fd, ptr)) = files.fast_ram_offset_ptr(fast_fd) {
        if ctx.seek_fd != fd {
            ctx.seek_fd = fd;
            ctx.seek_off_ptr = ptr as usize;
        }
    }
}

/// # Safety
/// Keep the trapped address space active and its cached translations valid until
/// the last slice is consumed. `write` means file output, so only a file read
/// requires writable user pages. The file cache must belong to `files`.
#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
unsafe fn inline_rw_slow(
    files: &mut crate::vfs::FileState,
    fast_fd: &mut crate::vfs::FastRamFd,
    inline_tlb: &mut InlineTlb,
    ctx: &mut Context,
    call: usize,
    fd: usize,
    ptr: usize,
    len: usize,
    write: bool,
    off: Option<i64>,
    fsize_limit: usize,
    ticks: u64,
) -> Option<usize> {
    if len == 0 {
        return None;
    }
    const MAX_INLINE_SLICES: usize = 16;
    let mut slices = [(core::ptr::null_mut::<u8>(), 0usize); MAX_INLINE_SLICES];
    let mut count = 0usize;
    if !push_resident_slices(ptr, len, !write, inline_tlb, &mut slices, &mut count) {
        return None;
    }
    // A single resident slice already tried the scalar RAM operation.
    if count > 1 {
        // SAFETY: every slice was validated resident with required permission.
        let res = unsafe {
            files.fast_ram_vector_raw(
                fast_fd,
                fd,
                &slices[..count],
                write,
                off,
                fsize_limit,
                || super::vfs_realtime_at(ticks),
            )
        };
        sync_la_seek_hint(files, fast_fd, ctx);
        match res {
            Ok(Some(n)) => return Some(n),
            Err(e) => return Some(e as usize),
            Ok(None) => {}
        }
    }
    if !matches!(call, 63 | 64) || !files.resident_device_fd(fd, len, write) {
        return None;
    }
    if !write {
        for &(dst, n) in &slices[..count] {
            // SAFETY: all destinations passed writable resident checks above.
            unsafe { crate::vfs::fast_zero_bytes(dst, n) };
        }
    }
    Some(len)
}

/// # Safety
/// Use the stopped caller’s register frame, file table and translation cache as a
/// single snapshot. Neither descriptor slots nor mapped pages may be recycled
/// between reading the iovec array and consuming the last validated slice.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
unsafe fn inline_iov(
    files: &mut crate::vfs::FileState,
    fast_fd: &mut crate::vfs::FastRamFd,
    inline_tlb: &mut InlineTlb,
    ctx: &mut Context,
    call: usize,
    fsize_limit: usize,
) -> Option<usize> {
    const MAX_INLINE_IOV: usize = 8;
    const MAX_INLINE_SLICES: usize = 16;
    let [fd, ptr, vectors] = [ctx.regs[4], ctx.regs[5], ctx.regs[6]];
    if vectors == 0 || vectors > MAX_INLINE_IOV {
        return None;
    }
    let write = matches!(call, 66 | 70);
    let off = (call >= 69).then_some(ctx.regs[7] as i64);
    let iov_bytes = vectors * 16;
    let mut iov_buf = [0u8; MAX_INLINE_IOV * 16];
    if let Some(iov_ptr) = resident_cached(ptr, iov_bytes, false, inline_tlb) {
        // SAFETY: validated readable iovec array in one resident page.
        unsafe { core::ptr::copy_nonoverlapping(iov_ptr, iov_buf.as_mut_ptr(), iov_bytes) };
    } else {
        let mut iov_slices = [(core::ptr::null_mut::<u8>(), 0usize); 2];
        let mut iov_count = 0usize;
        if !push_resident_slices(
            ptr,
            iov_bytes,
            false,
            inline_tlb,
            &mut iov_slices,
            &mut iov_count,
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
    let mut slices = [(core::ptr::null_mut::<u8>(), 0usize); MAX_INLINE_SLICES];
    let mut count = 0usize;
    for i in 0..vectors {
        let entry = &iov_buf[i * 16..(i + 1) * 16];
        let base = usize::from_le_bytes(entry[..8].try_into().unwrap());
        let part = usize::from_le_bytes(entry[8..16].try_into().unwrap());
        if part > isize::MAX as usize {
            return Some(-22isize as usize);
        }
        if part != 0
            && !push_resident_slices(base, part, !write, inline_tlb, &mut slices, &mut count)
        {
            return None;
        }
    }
    let ticks = ctx.trap_ticks();
    // SAFETY: every slice was validated resident with required permission.
    let res = unsafe {
        files.fast_ram_vector_raw(
            fast_fd,
            fd,
            &slices[..count],
            write,
            off,
            fsize_limit,
            || super::vfs_realtime_at(ticks),
        )
    };
    sync_la_seek_hint(files, fast_fd, ctx);
    match res {
        Ok(Some(n)) => Some(n),
        Err(e) => Some(e as usize),
        Ok(None) => None,
    }
}

#[inline]
fn resident_name<'a>(ptr: usize, tlb: &mut InlineTlb, bytes: &'a mut [u8; 128]) -> Option<&'a str> {
    let n = bytes.len().min(PAGE_SIZE - ptr % PAGE_SIZE);
    let src = resident_cached(ptr, n, false, tlb)?;
    // SAFETY: PLV3 is stopped. Snapshot one checked readable page fragment
    // before any output, including a stat buffer aliased with the name.
    crate::vfs::PathWindow::snapshot(bytes, unsafe { core::slice::from_raw_parts(src, n) })
}

// Keep pathname snapshots and stat buffers off the ordinary I/O stack.
#[inline(never)]
fn inline_stat(
    files: &crate::vfs::FileState,
    paths: &mut crate::vfs::PathWindow,
    inline_tlb: &mut InlineTlb,
    ctx: &Context,
) -> Option<usize> {
    match ctx.regs[11] {
        291 => {
            let mut buf = [0; 128];
            let name = resident_name(ctx.regs[5], inline_tlb, &mut buf)?;
            let out = resident_cached(ctx.regs[8], 256, true, inline_tlb)?;
            let bytes =
                files.resident_statx_at(paths, ctx.regs[4], name, ctx.regs[6], ctx.regs[7])?;
            // SAFETY: validated 256-byte writable resident slice.
            unsafe { crate::vfs::fast_copy_bytes(bytes.as_ptr(), out, 256) };
            Some(0)
        }
        79 => {
            let mut buf = [0; 128];
            let name = resident_name(ctx.regs[5], inline_tlb, &mut buf)?;
            let out = resident_cached(ctx.regs[6], 128, true, inline_tlb)?;
            let bytes = files.resident_stat_at(paths, ctx.regs[4], name, ctx.regs[7])?;
            // SAFETY: validated 128-byte writable resident slice.
            unsafe { crate::vfs::fast_copy_bytes(bytes.as_ptr(), out, 128) };
            Some(0)
        }
        80 => {
            let out = resident_cached(ctx.regs[5], 128, true, inline_tlb)?;
            let bytes = files.resident_stat(ctx.regs[4])?;
            // SAFETY: validated 128-byte writable resident slice.
            unsafe { crate::vfs::fast_copy_bytes(bytes.as_ptr(), out, 128) };
            Some(0)
        }
        _ => None,
    }
}

/// # Safety
/// Keep the calling task stopped and use its current mappings and descriptor cache.
/// `group` selects the leader’s action table. A private update requires exclusive
/// access to that table for the entire copy and commit.
#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
unsafe fn inline_other(
    files: &mut crate::vfs::FileState,
    fast_fd: &mut crate::vfs::FastRamFd,
    inline_tlb: &mut InlineTlb,
    ctx: &mut Context,
    task_id: ProcessIdentity,
    tgid: usize,
    hz: u64,
    private_actions: bool,
    signals: &mut Signals,
    actions: &mut [Actions; LIMIT],
    group: usize,
) -> Option<usize> {
    match ctx.regs[11] {
        172 => Some(tgid),
        173 => Some(task_id.parent_pid),
        178 => Some(task_id.pid),
        72 => select::resident_ready(files, &ctx.regs[4..10]),
        134 if private_actions => {
            let args: [usize; 6] = ctx.regs[4..10].try_into().ok()?;
            // 只有进程组首领持有动作表，工作线程的编号可能超过 LIMIT。
            let table = actions.get_mut(group)?;
            // SAFETY: 用户态暂停，两个参数按原有单页权限检查，期间不切换映射。
            unsafe {
                crate::resident_signal::with_buffers::<24, _>(args[1], args[2], resident, |io| {
                    signals.sigaction(table, args, |p, b| io.load(p, b), |p, b| io.store(p, b))
                        as usize
                })
            }
        }
        82 | 83 => match files.fast_ram_sync(fast_fd, ctx.regs[4]) {
            Ok(Some(v)) => Some(v),
            Err(e) => Some(e as usize),
            Ok(None) => None,
        },
        169 if ctx.regs[5] == 0 && ctx.regs[4] != 0 => {
            resident(ctx.regs[4], 16, true)?;
            Some(crate::linux_time_abi::gettimeofday(
                [ctx.regs[4], 0, 0],
                crate::la::rtc::unix_nanoseconds,
                UserMemory::store,
            ) as usize)
        }
        113 => {
            let out = resident_cached(ctx.regs[5], 16, true, inline_tlb)?;
            let ns = clock::sample(ctx.regs[4] as i32, hz)?;
            // SAFETY: validated 16-byte writable resident slice.
            unsafe { out.cast::<[u8; 16]>().write_unaligned(clock::timespec(ns)) };
            Some(0)
        }
        _ => None,
    }
}

const SHORT_IO_BYTES: usize = 128;

// Fast I/O still uses the regular pipe queue. When a peer might need
// a wake, commit only in the outer dispatcher, so it checks that peer
// before running another user instruction. Only the dispatcher can park.
fn short_io(
    files: &mut crate::vfs::FileState,
    fd: usize,
    ptr: usize,
    len: usize,
    write: bool,
) -> Option<usize> {
    let data = resident(ptr, len, !write)?;
    let mut scratch = [0; SHORT_IO_BYTES];
    // SAFETY: the resident translation is in private image or stack
    // storage and the task cannot run while we borrow this buffer.
    // A write source can be shared code, so do not borrow it mutably.
    let buf = unsafe {
        if write {
            let buf = scratch.get_mut(..len)?;
            data.copy_to_nonoverlapping(buf.as_mut_ptr(), len);
            buf
        } else {
            core::slice::from_raw_parts_mut(data, len)
        }
    };
    if files.resident_device_io(fd, buf, write) {
        return Some(len);
    }
    files.resident_pipe_io(fd, buf, write)
}

// The current task is stopped for the whole transfer. Resolve only
// existing image, stack and anonymous pages, disjoint from the VFS page
// pool. Any COW store, shared file or absent mapping goes to normal I/O.
fn pipe_pages(
    address: usize,
    len: usize,
    to_user: bool,
) -> Option<impl FnMut(usize, &mut [u8; PAGE_SIZE])> {
    // The task is stopped until either transfer or fallback. Only
    // resident, non-file pages can pass. None alias RAM pipe storage.
    unsafe {
        crate::user_copy::page_stream(address, len, to_user, move |at, n| {
            resident_any(at, n, to_user)
        })
    }
}

fn dispatch_pipe(
    files: &mut crate::vfs::FileState,
    id: usize,
    [fd, ptr, len, ..]: [usize; 6],
) -> Option<Result<usize, crate::vfs::LocalFdWait>> {
    if !matches!(id, 63 | 64) {
        return None;
    }
    if len >= PAGE_SIZE
        && let Some(n) = files.page_pipe_io(fd, len, id == 64, || pipe_pages(ptr, len, id == 63))
    {
        return Some(Ok(n));
    }
    if let Some(n) = short_io(files, fd, ptr, len, id == 64) {
        return Some(Ok(n));
    }
    if id == 63 && resident(ptr, len, true).is_some() {
        return files.empty_pipe_wait(fd).map(Err);
    }
    None
}

const SIGCHLD: usize = 17;
const CLONE_CHILD_CLEARTID: usize = 0x0020_0000;
const CLONE_CHILD_SETTID: usize = 0x0100_0000;

#[path = "la_suite_sched.rs"]
mod sched;

// Each diagnostic kernel records a host-supplied run ID. The trace is emitted
// directly to serial so that only committed kernel operations appear in it.
fn trace_process(event: core::fmt::Arguments<'_>) {
    if !cfg!(feature = "official")
        && let Some(run) = option_env!("NAILONG_LA_PROCESS_TRACE")
    {
        crate::suite::reportln!("\n[la-process-trace {}] {}", run, event);
    }
}

// 调度状态也记录恢复方式。到期、收到信号和资源就绪都可能让任务重新参与
// 调度，但只有完成请求后才能写回结果并越过系统调用指令。
#[derive(Clone, Copy, Debug, PartialEq)]
enum State {
    Free,
    Ready,
    Waiting,
    Sleeping(u64),
    ClockSleep {
        #[cfg(feature = "ltp-target-timeout")]
        relative_start: u64,
        deadline: clock::Deadline,
        remaining: usize,
    },
    PipeWait(u64),
    LocalIoWait(crate::vfs::LocalFdWait),
    RecordLockWait(u64),
    LeaseWait {
        seen: u64,
        deadline: u64,
    },
    SignalSuspend {
        old_mask: u64,
    },
    SignalWait {
        mask: u64,
        deadline: u64,
    },
    Futex {
        key: threads::FutexKey,
        mask: u32,
        deadline: clock::Deadline,
    },
    Exited(i32), // A leader that called SYS_exit while workers are still alive.
    Zombie(i32),
}

impl State {
    fn is_live(self) -> bool {
        !matches!(self, Self::Free | Self::Zombie(_))
    }
}

// 等待细节随任务保存。即使两个线程共享地址空间，它们也可能分别在等待
// 管道和套接字。重试所需的端点身份与进度不能从线程组首领推断。
struct Task {
    // Owned only while blocked on multiple keys. A child never inherits a wait.
    futex_vector: Option<alloc::boxed::Box<[threads::FutexKey]>>,
    retry_pipe_read: bool,
    select_wait: Option<select::Wait>,
    socket_wait: Option<socket::Retry>,
    // Keep a suspended syscall separate from calls made by a signal handler.
    unix_wait: Option<(usize, usize, crate::vfs::UnixWait)>,
    receive_batch: Option<crate::vfs::rv_socket::ReceiveBatch>,
    id: ProcessIdentity,
    group: usize,
    // Processes may share an image without sharing a thread group.
    vm: usize,
    // PID of the initial member, unique within a VM even if its slot is reused.
    // A shared VM alone does not imply shared signal dispositions.
    sighand: usize,
    sid: i32,
    pgid: i32,
    execed: bool,
    // A directed signal may request one fair turn after its handler.
    handoff_signal: Option<usize>,
    handoff_frame: Option<usize>,
    wait_pgid: Option<i32>,
    // Group leader's scheduler gate and last unconsumed job-control transition.
    stopped: bool,
    job_event: Option<i32>,
    shared_pending: Pending,
    clear_tid: usize,
    child_set_tid: usize,
    scheduling: Scheduling,
    robust: usize,
    context: Context,
    mapping: ImageMapping,
    credentials: crate::linux_credentials::Credentials,
    dumpable: bool, // Shared image, authoritative on the leader.
    limits: crate::linux_rlimit::Limits,
    state: State,
    signals: Signals,
    altstack: AltStack,
    started_at: u64,
    thread_cpu: CpuTimes,
    // Only the group leader owns these, even if its own thread has exited.
    cpu_timers: CpuTimers,
    // A vfork child has its own PID and files but borrows the caller's VM.
    vfork_parent: Option<usize>,
    vfork_wait: bool,
}

// Only one active hart can copy old userspace arguments at a time. Keep the
// bounded argument buffer in kernel BSS rather than on the trap stack.
static mut EXEC_INPUT: crate::linux_exec::ExecInput = crate::linux_exec::ExecInput::EMPTY;

impl Task {
    const EMPTY: Self = Self {
        futex_vector: None,
        retry_pipe_read: false,
        select_wait: None,
        socket_wait: None,
        unix_wait: None,
        receive_batch: None,
        group: 0,
        vm: 0,
        sighand: 0,
        sid: 1, // New suite jobs inherit the supervisor’s session and process group.
        pgid: 1,
        execed: false,
        handoff_signal: None,
        handoff_frame: None,
        wait_pgid: None,
        stopped: false,
        job_event: None,
        shared_pending: Pending::EMPTY,
        clear_tid: 0,
        child_set_tid: 0,
        scheduling: Scheduling::NORMAL,
        robust: 0,
        id: ProcessIdentity {
            pid: 0,
            parent_pid: 0,
        },
        context: Context::new(0, 0),
        mapping: ImageMapping::EMPTY,
        credentials: crate::linux_credentials::Credentials::ROOT,
        dumpable: true,
        limits: crate::linux_rlimit::Limits::new(
            STACK_BYTES,
            crate::vfs::MAX_FDS,
            TASKS / 2,
            TASKS,
        ),
        state: State::Free,
        signals: Signals::EMPTY,
        altstack: AltStack::DISABLED,
        started_at: 0,
        thread_cpu: CpuTimes::ZERO,
        cpu_timers: CpuTimers::EMPTY,
        vfork_parent: None,
        vfork_wait: false,
    };

    fn is_process(&self, slot: usize) -> bool {
        self.group == slot && !matches!(self.state, State::Free)
    }

    fn retrying_unix(&self) -> bool {
        self.unix_wait
            .is_some_and(|(pc, sp, _)| pc == self.context.pc && sp == self.context.regs[3])
    }

    fn save_unix_wait(&mut self, files: &crate::vfs::FileState, call: usize, args: &[usize; 6]) {
        if let Some(wait) = files.unix_wait(call, args) {
            self.unix_wait = Some((self.context.pc, self.context.regs[3], wait));
        }
    }

    // 在这条完成路径上，写回结果并跳过 syscall 指令。阻塞重试要保留原 PC 和参数，
    // 成功替换映像时则由新 ELF 入口决定下一条指令。
    fn complete_syscall(&mut self, value: isize) {
        self.wait_pgid = None;
        self.context.pc += 4;
        self.context.regs[4] = value as usize;
    }

    fn exec(
        &mut self,
        (slot, vm): (usize, usize),
        stack_limit: (usize, [usize; 4]),
        (id, args): (usize, [usize; 6]),
        space: &mut AddressSpace<'static>,
        fs: &mut SuiteFiles<'_, '_>,
    ) -> Result<(u64, bool), isize> {
        // SAFETY: PLV3 is stopped, there are no concurrent users of the
        // active task or EXEC_INPUT, and no input slice survives this call.
        let input = unsafe { &mut *addr_of_mut!(EXEC_INPUT) };
        let at = input.capture_call(id, args, UserMemory::load, UserMemory::read_c_string)?;
        #[cfg(feature = "ltp-job-groups")]
        input.default_tmpdir(|allow| fs.descriptors.take_scratch(allow));
        input.with_vectors(|path, argv, envp| {
            let filename = crate::linux_exec::exec_name(at.0, path);
            let mut headers = crate::linux_exec::shebang::ScriptHeaders::EMPTY;
            let (start, exe, identity, key) = headers.resolve_at_cached(
                at,
                path,
                &filename,
                fs.elf_buffer,
                |dir, name, buf| {
                    fs.descriptors
                        .load_exec_cached(fs.disk, dir, name, buf, &mut fs.exec_cache)
                },
            )?;
            let scratch_off = (fs.exec_cache.used().max(start + exe.size) + 15) & !15;
            exe.with_argv(argv, |argv| {
                // SAFETY: path/argv/envp now reside in kernel RAM. prepare_exec
                // validates everything before touching the stopped task's pages.
                let mut interpreter = None;
                let files = fs.descriptors.prepare_exec_files()?;
                let mut loader_key = None;
                let program = fs.load_program(
                    start,
                    exe.size,
                    scratch_off,
                    &mut interpreter,
                    &mut loader_key,
                )?;
                let user = image_pool::exec(
                    vm,
                    &filename,
                    argv,
                    envp,
                    stack_limit,
                    image_pool::ImageKeys {
                        main: key,
                        loader: loader_key,
                    },
                    program,
                )?;
                // Commit to the new image only after the path, ELF and initial
                // stack are valid. The current slot and parent/child IDs survive.
                if self.vm == vm {
                    suite_vm::exit(space, fs.descriptors);
                } else {
                    // Select the new empty layout before start_image sets its
                    // page limit. Never reset the still-shared old layout.
                    ACTIVE_GROUP.store(vm, Ordering::Relaxed);
                    suite_vm::select(vm, space);
                    self.vm = vm;
                }
                self.mapping = user.mapping;
                activate_image(space, self.mapping, Some(user.sp));
                fs.descriptors.set_exec_identity(identity, interpreter);
                fs.descriptors.commit_exec_files(files);
                fs.descriptors
                    .proc_exec(slot, &filename, argv.iter().copied());
                self.context = Context::new(user.entry, user.sp);
                self.socket_wait = None;
                self.unix_wait = None;
                self.receive_batch = None;
                self.credentials.after_exec();
                self.dumpable = self.credentials.normal_dumpability();
                fs.descriptors.credentials = self.credentials;
                self.execed = true;
                self.handoff_signal = None;
                self.handoff_frame = None;
                trace_process(format_args!(
                    "exec pid={} parent={} path={:?}",
                    self.id.pid, self.id.parent_pid, exe.path
                ));
                Ok((identity.image_key(), exe.path != filename))
            })
        })
    }
}

// Keep per-process tables off the boot stack. run() borrows them exclusively
// for one single-hart suite case at a time.
static mut SIGNAL_ACTIONS: [Actions; LIMIT] = [Actions::EMPTY; LIMIT];
static mut PROCESS_CPU: [CpuTimes; LIMIT] = [CpuTimes::ZERO; LIMIT];

#[path = "la_suite_parked.rs"]
mod parked;
#[path = "la_root_cache.rs"]
mod root_cache;
#[path = "la_suite_turns.rs"]
mod turns;
use turns::{DispatchQueue, Turns};

#[derive(Clone, Copy)]
struct Dispatch {
    slot: usize,
    queue: DispatchQueue,
    preempt: bool,
    deadline: u64,
}

// 仅用于唤醒后的本次选择，切换进程或再次进入用户态后必须重新计算。
struct WakeState {
    woke: bool,
    sleep: Option<u64>,
    ordinary_only: bool,
}

// A small bounded set of reusable page tables. Only the selected root
// participates in translations. The remaining metadata stays in the VM
// and file owners. Never make a parked root responsible for frame lifetime.
const LOW_STANDBY: usize = 7;
const STANDBY: usize = LOW_STANDBY + image_pool::EXTRA_ROOTS;
type Spare = Option<AddressSpace<'static>>;
static mut SPARE_TABLES: [[Table; TABLE_COUNT]; LOW_STANDBY] =
    [const { [const { Table::EMPTY }; TABLE_COUNT] }; LOW_STANDBY];

// A slot names a physical table bank. Keep its translation tag, sparse
// 各页表的存储位置保持不动，active 和 slots 记录当前用途。交换索引只改变
// 哪棵根表可供使用，地址空间的归属和软件视图仍需在 switch 中一起更新。
// leaves and dirty bitmap together, moving only indices on a switch.
// STANDBY denotes the primary bank supplied by the caller.
struct RootBanks<'a> {
    primary: &'a mut AddressSpace<'static>,
    spare: &'a mut [Spare; STANDBY],
    active: usize,
    slots: [usize; STANDBY],
}

impl<'a> RootBanks<'a> {
    fn new(primary: &'a mut AddressSpace<'static>) -> Self {
        static mut SPARE: [Spare; STANDBY] = [const { None }; STANDBY];
        // SAFETY: a single boot hart owns one case until finish and drop.
        // Keep the descriptors off the trap stack and initialize lazily.
        let spare = unsafe { &mut *addr_of_mut!(SPARE) };
        debug_assert!(spare.iter().all(Option::is_none));
        Self {
            primary,
            spare,
            active: STANDBY,
            slots: core::array::from_fn(|i| i),
        }
    }

    fn exchange(&mut self, bank: usize) {
        core::mem::swap(&mut self.active, &mut self.slots[bank]);
    }

    fn current(&mut self) -> &mut AddressSpace<'static> {
        let index = self.active;
        if index == STANDBY {
            self.primary
        } else {
            self.spare[index].get_or_insert_with(|| spare_tables(index))
        }
    }
}

impl Drop for RootBanks<'_> {
    fn drop(&mut self) {
        // The caller owns the primary bank. Release only the parked
        // descriptors before the next case can initialize their storage.
        self.spare.fill_with(|| None);
    }
}

fn spare_tables(index: usize) -> AddressSpace<'static> {
    // SAFETY: the sole hart creates one address space per disjoint bank.
    // No previous suite holds a live root here. Never initialize twice
    // while a bank may be selected as the active user page table.
    let mut root = if index < LOW_STANDBY {
        unsafe { AddressSpace::new(&mut (*addr_of_mut!(SPARE_TABLES))[index]) }
            .expect("LA standby tables")
    } else {
        // SAFETY: 每个物理表组只由 RootBanks 创建一次，当前进程独占。
        unsafe { image_pool::extra_root(index - LOW_STANDBY) }
    };
    root.reserve_sparse(
        crate::linux_vm::RESERVATION_START,
        crate::linux_vm::RESERVATION_BYTES,
    );
    root
}

struct Tasks<'a> {
    slots: &'a mut [Task; TASKS],
    actions: &'a mut [Actions; LIMIT],
    active: usize,
    turns: Turns,
    quiet: parked::Parked<{ TASKS.div_ceil(64) }>,
    readers: [Option<u16>; TASKS],
    supervisor_nice: i8,
    rt_window: RtWindow,
    idle_latency: idle::IdleLatency,
    dispatch_timer: timer::DispatchTimer,
    process_end: usize,
    thread_start: usize,
    thread_end: usize,
    // A process owns this total across worker exits and exec, up to its final reap.
    process_cpu: &'a mut [CpuTimes; LIMIT],
    real_timers: alloc::vec::Vec<itimer::RealTimer>,
    posix: crate::linux_posix_timers::Timers,
    timer_hz: u64,
    #[cfg(feature = "ltp-target-timeout")]
    target_budget: crate::suite::TargetBudget,
    // Start of the current CPU turn, shared by all syscalls in this turn.
    scheduled_at: u64,
    family_divisor: u64,
    reschedule_after_dispatch: bool,
    parked: root_cache::RootCache<LIMIT, STANDBY>,
    // The slot whose trap is being serviced. Paused before any scheduler idle.
    kernel_slice: Option<(usize, u64)>,
}

impl<'a> Tasks<'a> {
    fn proc_maps(&self, pid: u32) -> Result<crate::vfs::ProcMaps, isize> {
        use crate::vfs::{MapObject, ProcMaps};
        let mut rows = ProcMaps::default();
        let Some((_, task)) = self.slots[..LIMIT].iter().enumerate().find(|(slot, task)| {
            task.id.pid == pid as usize
                && task.is_process(*slot)
                && !matches!(task.state, State::Exited(_) | State::Zombie(_))
        }) else {
            return Ok(rows);
        };
        let slot = task.vm;
        let mapping = &task.mapping;
        // PLV3 is stopped. The process slot owns its logical protections even
        // when its pages are absent from the currently installed page tables.
        let flags = unsafe { &*image_pool::view(slot).flags };
        let prot = |access: u8| ((access & 4) >> 2) | (access & 2) | ((access & 1) << 2);
        for (index, segment) in mapping.segments().iter().enumerate() {
            let image = if index < mapping.executable_ranges {
                MapObject::Executable
            } else {
                MapObject::Interpreter
            };
            for addr in (segment.start..segment.end).step_by(PAGE_SIZE) {
                let displacement = addr - segment.start;
                let access = flags[(segment.offset + displacement) / PAGE_SIZE];
                let (object, offset) = if addr < segment.file_end {
                    (image, segment.file_offset + displacement)
                } else {
                    (MapObject::Anonymous, 0)
                };
                rows.push(addr, addr + PAGE_SIZE, prot(access), false, offset, object)?;
            }
        }
        let stack = &flags[IMAGE_BYTES / PAGE_SIZE..][..mapping.stack_bytes / PAGE_SIZE];
        for (index, &access) in stack.iter().enumerate() {
            let addr = STACK_BASE + index * PAGE_SIZE;
            rows.push(
                addr,
                addr + PAGE_SIZE,
                prot(access),
                false,
                0,
                MapObject::Stack,
            )?;
        }
        rows.push(
            sigframe::RESTORE,
            sigframe::RESTORE + PAGE_SIZE,
            5,
            false,
            0,
            MapObject::Anonymous,
        )?;
        suite_vm::proc_maps(slot, &mut rows)?;
        rows.sort();
        Ok(rows)
    }

    fn new(
        id: ProcessIdentity,
        context: Context,
        mapping: ImageMapping,
        hz: u64,
        actions: &'a mut [Actions; LIMIT],
        process_cpu: &'a mut [CpuTimes; LIMIT],
    ) -> Self {
        process_cpu.fill(CpuTimes::ZERO);
        // Only the boot hart enters a case. Keep the saved GPR/FPU contexts out of the trap stack.
        static mut SLOTS: [Task; TASKS] = [const { Task::EMPTY }; TASKS];
        let slots = unsafe { &mut *addr_of_mut!(SLOTS) };
        slots.fill_with(|| Task::EMPTY);
        slots[0] = Task {
            id,
            context,
            mapping,
            limits: Task::EMPTY.limits,
            state: State::Ready,
            signals: Signals::EMPTY,
            started_at: constant_clock::ticks(),
            ..Task::EMPTY
        };
        actions[0] = Actions::EMPTY;
        let now = constant_clock::ticks();
        Self {
            slots,
            active: 0,
            turns: Turns::new(),
            quiet: parked::Parked::default(),
            readers: [None; TASKS],
            supervisor_nice: 0,
            rt_window: RtWindow::new(now, hz, 8),
            idle_latency: idle::IdleLatency::new(hz),
            dispatch_timer: timer::DispatchTimer::default(),
            process_end: 1,
            thread_start: LIMIT,
            thread_end: LIMIT,
            process_cpu,
            real_timers: alloc::vec::Vec::new(),
            posix: crate::linux_posix_timers::Timers::new(),
            timer_hz: hz,
            #[cfg(feature = "ltp-target-timeout")]
            target_budget: crate::suite::TargetBudget::new(),
            scheduled_at: now,
            family_divisor: 1,
            reschedule_after_dispatch: false,
            parked: root_cache::RootCache::new(LOW_STANDBY + image_pool::extra_roots()),
            kernel_slice: None,
            actions,
        }
    }

    fn processes(&self) -> impl Iterator<Item = &Task> {
        self.slots[..self.process_end]
            .iter()
            .enumerate()
            .filter(|(slot, task)| task.is_process(*slot))
            .map(|(_, task)| task)
    }

    /// Snapshot the running thread group's limits before entering the shared VFS.
    fn current_limits(&self) -> crate::linux_rlimit::Limits {
        self.slots[self.slots[self.active].group].limits
    }

    fn charge_cpu(&mut self, slot: usize, user: u64, system: u64) {
        let thread = &mut self.slots[slot];
        thread.thread_cpu.add_user(user);
        thread.thread_cpu.add_system(system);
        let group = thread.group;
        let process = &mut self.process_cpu[group];
        process.add_user(user);
        process.add_system(system);
        let due = self.slots[group].cpu_timers.poll(*process);
        for signal in due.into_iter().flatten() {
            let _ = self.send_process_signal(group, signal, SignalInfo::KERNEL);
        }
    }

    fn finish_kernel_slice(&mut self) {
        if let Some((slot, start)) = self.kernel_slice.take() {
            self.charge_cpu(slot, 0, constant_clock::ticks().wrapping_sub(start));
        }
    }

    /// Publish adopted children and zombies while user execution is stopped
    /// so procfs observes a coherent task table.
    fn publish_tasks(&self, files: &mut crate::vfs::FileState, hz: u64) {
        files.proc_priority(None, self.supervisor_nice, 0);
        let accounting = files.cgroup_memory_active();
        let mut threads = [0u16; LIMIT];
        for index in self.used_slots() {
            let task = &self.slots[index];
            if !matches!(
                task.state,
                State::Free | State::Exited(_) | State::Zombie(_)
            ) {
                threads[task.group] += 1;
            }
        }
        for (slot, task) in self.slots[..LIMIT].iter().enumerate() {
            // A borrowed worker slot has no process of its own in this table.
            let state = if task.group == slot {
                task.state
            } else {
                State::Free
            };
            let state = match state {
                State::Free => {
                    files.proc_task(slot, (0, 0), (0, 0), (0, 0), 0, 0);
                    continue;
                }
                _ if task.stopped => b'T',
                State::Ready => b'R',
                State::Waiting
                | State::Sleeping(_)
                | State::ClockSleep { .. }
                | State::PipeWait(_)
                | State::LocalIoWait(_)
                | State::RecordLockWait(_)
                | State::LeaseWait { .. }
                | State::SignalSuspend { .. }
                | State::SignalWait { .. }
                | State::Futex { .. } => b'S',
                State::Exited(_) => b'Z',
                State::Zombie(_) => b'Z',
            };
            if accounting && task.state.is_live() {
                let (mut anon, mut file) = suite_vm::resident_bytes(task.vm);
                let mapping = &task.mapping;
                for segment in mapping.segments() {
                    let end = segment.file_end.clamp(segment.start, segment.end);
                    file += end - segment.start;
                    anon += segment.end - end;
                }
                // SAFETY: PLV3 is stopped and only live groups own these flags.
                let flags = unsafe { &*image_pool::view(task.vm).flags };
                anon += flags[IMAGE_BYTES / PAGE_SIZE..][..mapping.stack_bytes / PAGE_SIZE]
                    .iter()
                    .filter(|v| **v & STACK_RESIDENT != 0)
                    .count()
                    * PAGE_SIZE;
                files.cgroup_set_memory(task.id.pid, anon, file);
            }
            files.proc_credentials(slot, task.credentials, task.dumpable);
            files.proc_priority(
                Some(slot),
                task.scheduling.nice,
                task.scheduling.priority as u8,
            );
            files.proc_task(
                slot,
                (task.id.pid, task.id.parent_pid),
                (task.pgid, task.sid),
                (state, usize::from(threads[slot].max(1))),
                clock_ticks(self.process_cpu[slot].user, hz),
                clock_ticks(task.started_at, hz),
            );
        }
    }

    // 先根据线程组确定目标 vm，再决定能否复用页表。即使 vm 不变，活动任务、
    // 凭据、调度队列和首次运行的 TID 写回仍须随线程切换。
    fn switch(
        &mut self,
        slot: usize,
        queue: DispatchQueue,
        roots: &mut RootBanks<'_>,
        fs: &mut crate::vfs::FileState,
    ) {
        let owner = self.slots[slot].group;
        let vm = self.slots[owner].vm;
        let old = ACTIVE_GROUP.load(Ordering::Relaxed);
        if old != vm {
            // 仍有延迟写保护或已经退出的根不得进入备用表。恢复路径只替换
            // 根索引，原来的 ASID、叶表和变更记录始终跟随物理页表。
            let keep = self.slots[self.active].state.is_live() && suite_vm::can_park(old);
            let restored = if let Some((bank, hit)) = self.parked.exchange(old, vm, keep) {
                // 交换后 bank 持有的是换出的根。只有旧映射仍可恢复时才登记旧 vm，
                // 否则下一次返回必须重建，不能凭槽中还留有页表就判为命中。
                roots.exchange(bank);
                hit
            } else {
                false
            };
            let space = roots.current();
            ACTIVE_GROUP.store(vm, Ordering::Relaxed);
            if restored {
                // SAFETY: switch the software address view with its root
                // on the only hart. needs_flush checks the physical PGD.
                unsafe {
                    (*addr_of_mut!(CURRENT_MAPPING)).restore_from(&self.slots[owner].mapping)
                };
                suite_vm::restore(vm);
            } else {
                activate_image(space, self.slots[owner].mapping, None);
                suite_vm::select(vm, space);
            }
        }
        self.active = slot;
        fs.credentials = self.slots[slot].credentials;
        self.turns.queue = queue;
        let child_tid = core::mem::take(&mut self.slots[slot].child_set_tid);
        if child_tid != 0 {
            // The new task now owns the active user mappings (schedule_tail).
            let tid = self.slots[slot].id.pid as i32;
            let _ = UserMemory::store(child_tid, &tid.to_le_bytes());
        }
        let pid = self.slots[owner].id.pid;
        // Only slots whose descriptor state was created successfully are runnable.
        fs.select_task(pid, self.slots[slot].id.pid)
            .expect("runnable task has descriptors");
        // Large fork bursts should not give one family nearly the entire
        // CPU. Keep the round-robin cursor, but share a quantum between
        // runnable siblings while another ordinary family is runnable.
        self.family_divisor = 1;
        if queue == DispatchQueue::GlobalOrdinary && self.process_end > 8 {
            let parent = self.slots[owner].id.parent_pid;
            let known = self.quiet.known_family(parent);
            let info = |i: usize| {
                let t = &self.slots[i];
                (t.id.parent_pid, t.scheduling.priority != 0, t.group == i)
            };
            self.family_divisor = if let Some(counts) = known {
                turns::family_divisor(
                    parent,
                    counts,
                    self.events().filter(|&i| self.runnable(i)).map(info),
                )
            } else {
                turns::family_divisor(
                    parent,
                    (0, false),
                    self.candidates().filter(|&i| self.runnable(i)).map(info),
                )
            };
        }
        self.scheduled_at = constant_clock::ticks();
        self.reschedule_after_dispatch = false;
    }

    // Reap trailing holes once at the dispatch boundary. A burst of forks
    // must not set the cost of every later timer scan. Keep stopped tasks,
    // zombies and borrowed worker slots until they are actually free.
    fn trim_free_slots(&mut self) {
        while self.process_end > 1
            && !self.slots[self.process_end - 1].is_process(self.process_end - 1)
        {
            self.process_end -= 1;
        }
        while self.thread_start < LIMIT {
            let slot = &self.slots[self.thread_start];
            if slot.state != State::Free && slot.group != self.thread_start {
                break;
            }
            self.thread_start += 1;
        }
        while self.thread_end > LIMIT && self.slots[self.thread_end - 1].state == State::Free {
            self.thread_end -= 1;
        }
    }

    // Leaders grow from zero. Workers fill the dedicated range, then
    // borrow slots just below LIMIT. Preserve ascending order and visit
    // each slot once even after a hole changes hands between the two.
    fn used_slots(&self) -> impl Iterator<Item = usize> + use<> {
        (0..self.process_end).chain(self.thread_start.max(self.process_end)..self.thread_end)
    }

    fn candidates(&self) -> impl Iterator<Item = usize> + use<> {
        self.quiet
            .candidates(self.process_end, self.thread_start..self.thread_end)
    }

    // No task except the active one can enter a new wait. Signals, exit,
    // exec and remote policy changes invalidate the corresponding hints.
    fn rotated(&self, first: usize) -> impl Iterator<Item = usize> + use<> {
        self.quiet
            .rotated(self.process_end, self.thread_start..self.thread_end, first)
    }

    fn events(&self) -> impl Iterator<Item = usize> + use<> {
        self.quiet
            .events(self.process_end, self.thread_start..self.thread_end)
    }

    // Start charging at selection, including address-space installation and
    // the next scheduler pass. A short-period FIFO wake can otherwise spend
    // most of a window switching roots without ever exhausting its budget.
    fn charge_dispatch(&mut self, slot: usize, queue: DispatchQueue, now: u64) {
        let realtime = self.slots[slot].scheduling.priority != 0
            || matches!(queue, DispatchQueue::LocalOrdinary { .. });
        self.rt_window.running(now, realtime);
    }

    // 仅能使用同一轮唤醒得到的快照。没有线程、实时任务或待处理信号时，
    // 队列已经处于全局轮转，候选顺序与完整调度器的最后一步一致。
    fn after_wake(&self, now: u64, ordinary: bool) -> Option<Dispatch> {
        if !ordinary {
            return self.next_ready(now);
        }
        // 本轮没有待处理信号，阻塞或停止的任务不会因信号变为可运行。
        // 与 runnable 共用普通就绪条件，保留组停机和 vfork 的限制。
        let slot = self
            .rotated(self.turns.first(self.active))
            .find(|&i| self.slots[i].scheduling.priority == 0 && self.unblocked(i))?;
        Some(Dispatch {
            slot,
            queue: DispatchQueue::GlobalOrdinary,
            preempt: false,
            deadline: u64::MAX,
        })
    }

    // 先给带致命信号的可运行任务处理退出的机会。返回的队列与截止时间一起
    // 描述这次派发，调用方不能只取槽号再套用上一任务的时间片。
    fn next_ready(&self, now: u64) -> Option<Dispatch> {
        // A higher-priority thread must not prevent its group from being
        // terminated. Fatal signals also bypass the class window.
        if let Some(slot) = self.events().find(|&slot| {
            self.slots[slot]
                .has_fatal_signal(self.slots[self.slots[slot].group].shared_pending.mask)
                && self.runnable(slot)
        }) {
            return Some(Dispatch {
                slot,
                queue: DispatchQueue::Other,
                // A signal to another process must not cost the sender an
                // entire ordinary rotation for each kill(2). Keep the current
                // bounded slice, unless a FIFO task or group exit needs it.
                preempt: self.slots[slot].group == self.slots[self.active].group
                    || self.slots[self.active].scheduling.priority != 0
                    || self.next_fifo_ready().is_some(),
                deadline: u64::MAX,
            });
        }

        let realtime = self.next_fifo_ready();
        let (phase, mut boundary) = self.rt_window.phase(now);
        let ordinary = phase != RtPhase::Realtime;
        // Sleeping FIFO workers still depend on ordinary peers for
        // startup, wakeups and joins. Give those peers a bounded local
        // turn before traversing a long queue of unrelated processes.
        // Charge the turn against the same bandwidth as the FIFO group.
        let companion = || {
            (self.thread_start..self.thread_end).find(|&slot| {
                let t = &self.slots[slot];
                t.group != slot
                    && t.scheduling.priority != 0
                    && matches!(t.state, State::ClockSleep { .. })
                    && !self.slots[t.group].stopped
            })
        };
        if let Some(rt) = realtime.or_else(|| (!ordinary).then(companion).flatten()) {
            let fifo_pid = self.slots[rt].id.pid;
            if !ordinary
                && self
                    .turns
                    .missed_global(fifo_pid, now, self.rt_window.period)
            {
                // One bounded dispatch, using the same 100 us allowance as
                // a late slice below. Fatal signals, new FIFO leaders, sleep
                // deadlines and the case limit still take precedence.
                boundary = boundary.min(now.saturating_add((self.rt_window.period / 200).max(1)));
            } else if !ordinary && realtime.is_some() {
                return Some(Dispatch {
                    slot: rt,
                    queue: DispatchQueue::Other,
                    preempt: true,
                    deadline: boundary,
                });
            }
            if phase == RtPhase::LocalOrdinary || realtime.is_none() {
                let group = self.slots[rt].group;
                let eligible = |slot: usize| {
                    self.slots[slot].group == group
                        && self.slots[slot].scheduling.priority == 0
                        && self.runnable(slot)
                };
                let turn_end = self
                    .scheduled_at
                    .saturating_add((self.rt_window.period / 80).max(1));
                if now < turn_end && eligible(self.active) {
                    return Some(Dispatch {
                        slot: self.active,
                        queue: DispatchQueue::LocalOrdinary { fifo_pid },
                        preempt: false,
                        deadline: boundary.min(turn_end),
                    });
                }
                let first = self.active + 1;
                let slot = self.rotated(first).find(|&slot| eligible(slot));
                if let Some(slot) = slot {
                    return Some(Dispatch {
                        slot,
                        queue: DispatchQueue::LocalOrdinary { fifo_pid },
                        preempt: true,
                        deadline: boundary,
                    });
                }
            }
        }
        // Resume after the last global ordinary turn. Preferred local turns
        // keep their own order and yield at the boundary to the global queue.
        let first = self.turns.first(self.active);
        let entering_global = self.turns.queue != DispatchQueue::GlobalOrdinary
            || self.slots[self.active].scheduling.priority != 0;
        let normal = self.turns.choose_global(
            self.rotated(first)
                .filter(|&slot| self.slots[slot].scheduling.priority == 0 && self.runnable(slot)),
        );
        let slot = normal.or(realtime)?;
        Some(Dispatch {
            slot,
            queue: if normal.is_some() {
                DispatchQueue::GlobalOrdinary
            } else {
                DispatchQueue::Other
            },
            preempt: normal.is_none() || entering_global,
            deadline: if realtime.is_some() {
                boundary
            } else {
                u64::MAX
            },
        })
    }

    fn next_deadline(&self, sleep: Option<u64>) -> Option<u64> {
        sleep.into_iter().chain(self.next_alarm()).min()
    }

    // A wake check already examines every sleeper. Keep the earliest
    // remaining deadline from this pass, after refreshing wall-clock waits.
    // Recompute on every pass; no cached state survives a user dispatch.
    // 一次扫描同时处理已经满足的条件和仍在未来的截止时刻。刚唤醒一个任务
    // 并不意味着可以忽略其他等待者的定时器，后者仍会限制下一轮的运行时间。
    fn wake_waiters(&mut self, now: u64, files: &crate::vfs::FileState) -> WakeState {
        let mut sleep = None;
        let mut woke = self.expire_alarms(now);
        self.quiet
            .observe(files.local_poll_generation(), &self.readers);
        let io_generation = files.pipe_generation();
        self.quiet.forget_ordinary(self.active);
        // 普通就绪任务已经通过优先级与信号检查。被暂存的等待者不可运行，
        // 信号或调度属性变化会作废相应缓存。其余任务与本轮唤醒一起检查。
        let mut ordinary = self.thread_start == LIMIT
            && self.thread_end == LIMIT
            && self.turns.queue == DispatchQueue::GlobalOrdinary
            && self.slots[self.active].scheduling.priority == 0;
        for slot in self.events() {
            let signal_mask = self.slots[self.slots[slot].group].shared_pending.mask;
            let task = &mut self.slots[slot];
            ordinary &=
                task.scheduling.priority == 0 && (task.signals.pending.mask | signal_mask) == 0;
            if let State::ClockSleep { deadline, .. } | State::Futex { deadline, .. } =
                &mut task.state
                && deadline.ticks <= now
            {
                deadline.refresh(now, self.timer_hz);
            }
            let ready = match task.state {
                State::Sleeping(end) => {
                    if end > now && task.socket_changed() {
                        // Queue the TCP peer immediately. A short write need
                        // not preempt a running ordinary task before its
                        // quantum ends. FIFO and signal dispatch still apply.
                        task.make_ready();
                        continue;
                    }
                    if end <= now
                        && signal_mask == 0
                        && task.signals.pending.mask == 0
                        && let Some(wait) = &task.select_wait
                        && let Some(next) = wait.refresh_network(files, task.id.pid, now)
                    {
                        // Keep the refreshed deadline visible to the
                        // scheduler even when every task is asleep.
                        task.state = State::Sleeping(next);
                        false
                    } else {
                        end <= now
                            || task
                                .select_wait
                                .as_mut()
                                .is_some_and(|w| w.local_change(files))
                    }
                }
                State::ClockSleep { deadline, .. } => deadline.ticks <= now,
                State::Futex { deadline, .. } if deadline.ticks <= now => {
                    task.context.regs[4] = -110isize as usize;
                    true
                }
                State::SignalWait { deadline, mask } => {
                    // A pending signal makes the waiter runnable. Keep the
                    // original timeout until this thread actually takes it.
                    if deadline <= now && task.signals.waited(mask, signal_mask).is_none() {
                        task.complete_syscall(-11);
                        true
                    } else {
                        false
                    }
                }
                State::PipeWait(seen) | State::RecordLockWait(seen) => seen != io_generation,
                // 保留原地更新的 fd 代号，仍由实际端点决定是否就绪。
                State::LocalIoWait(ref mut wait) => wait.changed(files),
                State::LeaseWait { seen, deadline } => seen != io_generation || deadline <= now,
                _ => false,
            };
            if !ready && task.signals.pending.mask == 0 && signal_mask == 0 {
                match task.state {
                    State::Ready if task.scheduling.priority == 0 => {
                        if task.group != slot {
                            self.quiet.ordinary(slot);
                        } else if !task.stopped && !task.vfork_wait {
                            self.quiet.leader(slot, task.id.parent_pid);
                        }
                    }
                    // An untimed futex waiter cannot become ready by polling.
                    // wake_futex scans used_slots (including parked tasks).
                    // Wakes, signals and exits invalidate this snapshot.
                    State::Futex { deadline, .. }
                        if deadline == clock::Deadline::counter(u64::MAX) =>
                    {
                        self.readers[slot] = None;
                        self.quiet.sleep(slot, true);
                    }
                    State::LocalIoWait(ref w) if w.independent_poll(files) => {
                        self.readers[slot] = w.reader_queue();
                        self.quiet.local_sleep(slot, self.readers[slot])
                    }
                    State::Sleeping(u64::MAX)
                        if task
                            .select_wait
                            .as_ref()
                            .is_some_and(|w| w.independent_poll(files)) =>
                    {
                        self.readers[slot] = None;
                        self.quiet.sleep(slot, true)
                    }
                    _ => {}
                }
            }
            if ready {
                self.slots[slot].make_ready();
                woke = true;
                continue;
            }
            let tick = match task.state {
                State::Sleeping(end)
                | State::LeaseWait { deadline: end, .. }
                | State::SignalWait { deadline: end, .. } => end,
                State::ClockSleep { deadline, .. } | State::Futex { deadline, .. } => {
                    deadline.ticks
                }
                State::SignalSuspend { .. } => u64::MAX,
                _ => continue,
            };
            sleep = Some(sleep.map_or(tick, |old: u64| old.min(tick)));
        }
        WakeState {
            woke,
            sleep: sleep.or_else(|| self.quiet.indefinite().then_some(u64::MAX)),
            ordinary_only: ordinary,
        }
    }

    // Before switching page tables, check the first timed event once.
    // Keep fatal dispatch, the reserved ordinary turn, and earlier alarms.
    fn near_fifo(&mut self, sleep: Option<u64>, next: &Dispatch, now: u64, limit: u64) -> bool {
        if next.queue == DispatchQueue::Other || self.rt_window.phase(now).0 != RtPhase::Realtime {
            return false;
        }
        let Some(end) = sleep else {
            return false;
        };
        if !self.rt_window.near(now, end, limit.min(next.deadline))
            || !self.events().any(|slot| {
                let t = &self.slots[slot];
                t.scheduling.priority > 0
                    && matches!(t.state, State::ClockSleep {deadline, ..} if deadline.ticks == end)
                    && !self.slots[t.group].stopped
                    && !self
                        .turns
                        .missed_global(t.id.pid, now, self.rt_window.period)
            })
            || self.next_alarm().is_some_and(|alarm| alarm <= end)
            || self.next_fifo_ready().is_some()
        {
            return false;
        }
        self.rt_window.running(now, true);
        while constant_clock::ticks() < end {
            core::hint::spin_loop();
        }
        self.rt_window.running(constant_clock::ticks(), false);
        true
    }

    // 没有就绪项时还要区分可由定时器推进的等待和没有唤醒来源的等待。
    // 无论重试多少次，都沿用同一个用例上限，不能每轮重新获得完整预算。
    fn next_runnable(
        &mut self,
        case_limit: u64,
        files: &crate::vfs::FileState,
    ) -> Option<Dispatch> {
        loop {
            let now = constant_clock::ticks();
            if now >= case_limit {
                return None;
            }
            self.rt_window.running(now, false);
            let WakeState {
                sleep,
                ordinary_only,
                ..
            } = self.wake_waiters(now, files);
            if let Some(next) = self.after_wake(now, ordinary_only) {
                if self.near_fifo(sleep, &next, now, case_limit) {
                    continue;
                }
                self.charge_dispatch(next.slot, next.queue, now);
                return Some(next);
            }
            #[cfg(feature = "ltp-target-timeout")]
            self.target_budget.idle();
            #[cfg(feature = "ltp-target-timeout")]
            if self.real_timers.is_empty()
                && self.posix_deadline().is_none()
                && sleep == Some(u64::MAX)
            {
                let waiting = self.used_slots().find(|&slot| {
                    matches!(
                        self.slots[slot].state,
                        State::SignalSuspend { .. }
                            | State::SignalWait {
                                deadline: u64::MAX,
                                ..
                            }
                    )
                });
                if let Some(slot) = waiting {
                    self.target_budget
                        .unarmed_wait(self.slots[slot].id.pid, now);
                }
            }
            let deadline = self.next_deadline(sleep)?.min(case_limit);
            // IDLE temporarily owns the same hardware timer.
            self.dispatch_timer.cancel();
            // Only compensate the timed sleeper responsible for this idle
            // interval. Job alarms, futex and signal waits retain their timers.
            let sleeper = self.used_slots().find(|&slot| {
                matches!(self.slots[slot].state,
                    State::Sleeping(d) | State::ClockSleep { deadline: clock::Deadline { ticks: d, .. }, .. } if d == deadline)
            });
            let Some(_slot) = sleeper else {
                timer::idle_until(deadline);
                continue;
            };
            let start = constant_clock::ticks();
            // Avoid a hardware idle transition for a short FIFO wait
            // when no other thread is runnable. Never skip a deadline.
            let horizon = start.saturating_add(self.timer_hz / 1000);
            let armed = if deadline <= horizon && self.events().any(|slot| {
                let t = &self.slots[slot];
                t.scheduling.priority > 0 && !self.slots[t.group].stopped
                    && matches!(t.state, State::ClockSleep { deadline, .. } if deadline.ticks <= horizon)
            })
            {
                start
            } else {
                self.idle_latency.arm_at(start, deadline)
            };
            if armed > start {
                timer::idle_until(armed);
            }
            let mut woke = constant_clock::ticks();
            if armed > start {
                self.idle_latency.observe(armed, woke);
            }
            // Spurious wakes re-enter the scheduler. For an on-time timer
            // wake finish only the bounded tail, never returning early.
            if woke >= armed && woke < deadline {
                while woke < deadline {
                    core::hint::spin_loop();
                    woke = constant_clock::ticks();
                }
            }
            #[cfg(feature = "ltp-target-timeout")]
            {
                let group = self.slots[_slot].group;
                if self.real_timers.is_empty() && self.posix.len() == 0 {
                    let handler = [10, 12]
                        .into_iter()
                        .any(|sig: usize| self.actions[group].0[sig - 1].handler > 1);
                    self.target_budget.observe_idle(
                        self.slots[group].id.pid,
                        start,
                        woke.min(deadline),
                        handler,
                    );
                }
                self.target_budget.account_idle(
                    self.slots[group].id.pid,
                    start,
                    woke.min(deadline),
                );
            }
        }
    }

    fn other_vm_user(&self, group: usize) -> bool {
        self.slots[..self.process_end]
            .iter()
            .enumerate()
            .any(|(i, t)| {
                i != group && t.group == i && t.state.is_live() && t.vm == self.slots[group].vm
            })
    }

    fn vacant_vm(&self, preferred: usize) -> Result<usize, isize> {
        let mut used = [false; LIMIT];
        for (i, t) in self.slots[..self.process_end].iter().enumerate() {
            if t.group == i && t.state.is_live() {
                used[t.vm] = true;
            }
        }
        if !used[preferred] {
            return Ok(preferred);
        }
        used[..image_pool::process_limit()]
            .iter()
            .position(|v| !v)
            .ok_or(-11)
    }

    fn fork(
        &mut self,
        id: usize,
        args: [usize; 6],
        next_pid: &mut usize,
        fs: &mut crate::vfs::FileState,
    ) -> Result<usize, isize> {
        let (args, into) = if id == 435 {
            let (mut raw, into) =
                crate::linux_process_abi::decode_clone3(args, UserMemory::load, |addr, len| {
                    UserMemory::check(addr, len, true)
                })?;
            // LoongArch legacy clone puts child_tid before tls.
            raw.swap(3, 4);
            (raw, into)
        } else {
            (args, None)
        };
        const CLONE_PARENT: usize = 0x8000;
        const CLONE_FILES: usize = 0x400;
        const THREAD: usize = 0x100 | 0x800 | 0x10000;
        const SETTLS: usize = 0x80000;
        const PARENT_SETTID: usize = 0x100000;
        let extra =
            CLONE_CHILD_SETTID | CLONE_CHILD_CLEARTID | SETTLS | PARENT_SETTID | CLONE_FILES;
        let thread = args[0] & THREAD == THREAD
            && matches!(args[0] & 0xff, 0 | SIGCHLD)
            && args[0] & !(THREAD | CLONE_FS | extra | 0x40000 | 0x400000 | 0xff) == 0;
        const CLONE_VM: usize = 0x100;
        const CLONE_VFORK: usize = 0x4000;
        let vfork = args[0] == (CLONE_VM | CLONE_VFORK | SIGCHLD);
        // A borrowed slot must stay alive and keep its image until release.
        // Do not permit another owner or a competing sibling exec.
        if self.slots[self.active].vfork_parent.is_some()
            || (vfork
                && (self.slots[self.active].group != self.active
                    || self.slots.iter().enumerate().any(|(i, t)| {
                        i != self.active && t.group == self.active && t.state.is_live()
                    })))
        {
            return Err(-95);
        }
        const CLONE_FS: usize = 0x200;
        const CLONE_SIGHAND: usize = 0x800;
        const CLONE_NEWNS: usize = 0x0002_0000;
        const CLONE_NEWNET: usize = 0x4000_0000;
        const CLONE_NEWCGROUP: usize = 0x0200_0000;
        let new_cgroup = args[0] & CLONE_NEWCGROUP != 0;
        let new_net = args[0] & CLONE_NEWNET != 0;
        let new_mnt = args[0] & CLONE_NEWNS != 0;
        if new_mnt && args[0] & CLONE_FS != 0 {
            return Err(-22);
        }
        if (new_net || new_cgroup || new_mnt)
            && !self.slots[self.active]
                .credentials
                .capable(crate::linux_credentials::CAP_SYS_ADMIN)
        {
            return Err(-1);
        }
        let process_opts = extra | CLONE_PARENT | CLONE_NEWNET | CLONE_NEWCGROUP | CLONE_NEWNS;
        let shared = args[0] & !(process_opts | CLONE_FS | CLONE_SIGHAND) == (CLONE_VM | SIGCHLD);
        let fork_ok =
            args[0] & !process_opts == SIGCHLD || (new_mnt && args[0] & !process_opts == 0);
        if !thread && !vfork && !shared && !fork_ok {
            return Err(-22);
        }
        let sp = args[1];
        if (thread && sp == 0)
            || (sp != 0 && (!sp.is_multiple_of(16) || !UserMemory::check(sp - 1, 1, true)))
        {
            return Err(-14);
        }
        if args[0] & PARENT_SETTID != 0 && !UserMemory::check(args[2], 4, true) {
            return Err(-14);
        }
        // LoongArch raw clone takes child_tid before TLS (a3 then a4).
        let (child_tid, tls) = (args[3], args[4]);
        if args[0] & CLONE_CHILD_SETTID != 0 && !UserMemory::check(child_tid, 4, true) {
            return Err(-14);
        }
        if let Some(uid) = crate::linux_rlimit::counted_uid(&self.slots[self.active].credentials) {
            let limit = self.current_limits().nproc.soft;
            if limit < TASKS
                && self
                    .slots
                    .iter()
                    .filter(|t| t.state != State::Free && t.credentials.uid.real == uid)
                    .count()
                    >= limit
            {
                return Err(-11);
            }
        }
        let free = |&slot: &usize| self.slots[slot].state == State::Free;
        let child = if thread {
            // Prefer worker-only slots, then borrow unused slots from the
            // opposite end of the table to fork. Workers share the leader's image.
            (LIMIT..TASKS).chain((1..LIMIT).rev()).find(free)
        } else {
            (0..image_pool::process_limit()).find(free)
        }
        .ok_or(-11isize)?;
        let pid = *next_pid;
        if pid >= crate::vfs::PROC_PID_MAX {
            return Err(-11);
        }
        // 资源共享按各个 clone 标志分别判断。组首领 PID、发起调用的 TID 和
        // 目标地址空间可能不同，文件表与工作目录也不能仅凭是否同线程组决定。
        let group = self.slots[self.active].group;
        let parent = self.slots[group].id.pid;
        let parent_tid = self.slots[self.active].id.pid;
        let share_files = args[0] & CLONE_FILES != 0;
        let share_fs = args[0] & CLONE_FS != 0;
        // Use the same supervisor boundary as process groups. Nested forks
        // inherit the job's mounts, even after the job leader has exited.
        #[cfg(feature = "ltp-job-groups")]
        let starts_job = !thread && self.target_budget.starts_job(parent);
        #[cfg(feature = "ltp-job-groups")]
        let new_mnt = new_mnt || (starts_job && !share_fs);
        let parent_vm = self.slots[group].vm;
        let vm = if thread || shared || vfork {
            parent_vm
        } else {
            self.vacant_vm(child)?
        };
        if thread {
            fs.clone_files(parent, parent_tid, pid, true, share_files, share_fs)?;
        } else {
            if vfork || shared {
                fs.clone_process_files(
                    parent,
                    parent_tid,
                    pid,
                    share_files,
                    share_fs,
                    new_net,
                    new_mnt,
                )?;
            } else {
                let tids = suite_vm::fork_tid_pages(
                    (args[0] & PARENT_SETTID != 0).then_some(args[2]),
                    (args[0] & CLONE_CHILD_SETTID != 0).then_some(child_tid),
                )?;
                image_pool::fork(parent_vm, vm, &self.slots[group].mapping)?;
                if let Err(error) = fs.clone_process_files(
                    parent,
                    parent_tid,
                    pid,
                    share_files,
                    share_fs,
                    new_net,
                    new_mnt,
                ) {
                    image_pool::release(vm);
                    return Err(error);
                }
                suite_vm::fork(vm, pid, tids);
            }
            self.actions[child] = self.actions[group];
            self.process_cpu[child] = CpuTimes::ZERO;
            fs.proc_fork(group, child);
        }
        let mut prepare = || -> Result<(), isize> {
            if let Some(fd) = into {
                fs.cgroup_move_child(pid, fd, self.slots[self.active].credentials)?;
            }
            if new_cgroup {
                fs.cgroup_new_namespace(pid)?;
            }
            if args[0] & PARENT_SETTID != 0 {
                UserMemory::store(args[2], &(pid as i32).to_le_bytes())?;
            }
            Ok(())
        };
        if let Err(error) = prepare() {
            // 走到这里时子任务登记可能已经建立。按创建时取得的资源回退，
            // 不要释放父子仍在共用的映像，最后恢复父线程对应的文件视图。
            if thread {
                fs.exit_task(pid);
            } else {
                // A VM-only clone can request a parent TID write too. Its
                // address space still belongs to the caller on rollback.
                if !shared {
                    suite_vm::discard_fork(vm, fs);
                    image_pool::release(vm);
                }
                fs.exit_process(pid);
            }
            fs.select_task(parent, parent_tid)?;
            return Err(error);
        }
        *next_pid += 1;
        let mut task = Task {
            futex_vector: None,
            select_wait: None,
            socket_wait: None,
            unix_wait: None,
            receive_batch: None,
            signals: self.slots[self.active].signals.fork(),
            // A new group never inherits itimers. Threads use the leader's pair.
            cpu_timers: CpuTimers::EMPTY,
            handoff_signal: None,
            handoff_frame: None,
            stopped: false,
            job_event: None,
            shared_pending: Pending::EMPTY,
            ..self.slots[self.active]
        };
        task.vm = vm;
        if args[0] & CLONE_SIGHAND == 0 {
            task.sighand = pid;
        }
        if thread || shared {
            // CLONE_VM without CLONE_VFORK clears the inherited alternate stack.
            task.altstack = AltStack::DISABLED;
        }
        task.limits = self.slots[group].limits;
        task.dumpable = self.slots[group].dumpable;
        task.sid = self.slots[group].sid;
        task.pgid = self.slots[group].pgid;
        #[cfg(feature = "ltp-job-groups")]
        if starts_job {
            fs.begin_scratch(pid);
            task.pgid = pid as i32;
        }
        task.execed = false;
        task.robust = 0;
        task.scheduling = task.scheduling.child();
        task.child_set_tid = if args[0] & CLONE_CHILD_SETTID != 0 {
            child_tid
        } else {
            0
        };
        task.group = if thread { group } else { child };
        task.clear_tid = if args[0] & CLONE_CHILD_CLEARTID != 0 {
            child_tid
        } else {
            0
        };
        if args[0] & SETTLS != 0 {
            task.context.regs[2] = tls;
        }
        task.started_at = constant_clock::ticks();
        task.thread_cpu = CpuTimes::ZERO;
        if vfork {
            self.quiet.forget_ordinary(self.active);
            self.slots[self.active].vfork_wait = true;
            task.vfork_parent = Some(self.active);
        }
        task.id = ProcessIdentity {
            pid,
            // Parent identity drives wait and SIGCHLD. Timeout accounting
            // below deliberately follows the creator across reparenting.
            parent_pid: if thread || args[0] & CLONE_PARENT != 0 {
                self.slots[group].id.parent_pid
            } else {
                parent
            },
        };
        task.complete_syscall(0);
        if sp != 0 {
            task.context.regs[3] = sp;
        }
        self.quiet.forget_ordinary(child);
        self.slots[child] = task;
        // 进程和线程使用不同的候选区间。完成子任务初始化后再扩展扫描边界，
        // 让下一轮调度能找到新槽而不必每次遍历整个容量。
        if thread {
            self.thread_start = self.thread_start.min(child);
            self.thread_end = self.thread_end.max(child + 1);
        } else {
            self.process_end = self.process_end.max(child + 1);
        }
        if !thread {
            #[cfg(feature = "ltp-target-timeout")]
            self.target_budget.fork_with_signals(
                parent,
                pid,
                self.slots[child].started_at,
                [10, 12]
                    .into_iter()
                    .any(|sig: usize| self.actions[group].0[sig - 1].handler > 1),
            );
            trace_process(format_args!("fork parent={} child={}", parent, pid));
        }
        self.slots[self.active].complete_syscall(pid as isize);
        Ok(child)
    }

    // LA assigns monotonically increasing PIDs within a suite job. A group
    // survives its original leader as long as another member still exists.
    fn has_group(&self, pgid: i32, sid: i32) -> bool {
        (pgid == 1 && sid == 1) || self.processes().any(|t| t.pgid == pgid && t.sid == sid)
    }

    fn setpgid(&mut self, pid: i32, pgid: i32) -> isize {
        let caller = &self.slots[self.slots[self.active].group];
        let pid = if pid == 0 { caller.id.pid as i32 } else { pid };
        let pgid = if pgid == 0 { pid } else { pgid };
        if pgid < 0 {
            return -22;
        }
        let Some(slot) = self
            .slots
            .iter()
            .position(|t| t.state != State::Free && t.id.pid as i32 == pid)
        else {
            return -3;
        };
        let target = &self.slots[slot];
        if target.group != slot {
            return -22; // setpgid takes a process leader, even when called by a worker.
        }
        if caller.id.pid != target.id.pid {
            if target.id.parent_pid != caller.id.pid {
                return -3;
            }
            if target.sid != caller.sid {
                return -1;
            }
            if target.execed {
                return -13;
            }
        }
        if target.sid == pid || (pgid != pid && !self.has_group(pgid, caller.sid)) {
            return -1;
        }
        self.slots[slot].pgid = pgid;
        0
    }

    fn session(&mut self, id: usize, pid: i32) -> isize {
        let owner = self.slots[self.active].group;
        if id == 157 {
            let leader = &self.slots[owner];
            let pid = leader.id.pid as i32;
            if leader.sid == pid || self.has_group(pid, leader.sid) {
                return -1;
            }
            let leader = &mut self.slots[owner];
            leader.sid = pid;
            leader.pgid = pid;
            return pid as isize;
        }
        if pid == 1 {
            return 1; // the suite supervisor
        }
        let slot = if pid == 0 {
            Some(owner)
        } else {
            self.slots
                .iter()
                .find(|t| t.state != State::Free && t.id.pid as i32 == pid)
                .map(|t| t.group)
        };
        slot.map_or(-3, |s| {
            (if id == 155 {
                self.slots[s].pgid
            } else {
                self.slots[s].sid
            }) as isize
        })
    }

    fn queue_signal(&mut self, [pid, signal, address, ..]: [usize; 6]) -> Result<(), isize> {
        let pid = pid as i32;
        let signal = signal as u32 as usize;
        let info = SignalInfo::from_user(signal, address, UserMemory::load)?;
        let sender = &self.slots[self.active];
        // Only the calling thread can send itself a reserved si_code.
        if (info.code >= 0 || info.code == -6) && pid != sender.id.pid as i32 {
            return Err(-1);
        }
        // Unlike kill, PID 0 and negative PIDs never select a process group.
        if pid <= 0 {
            return Err(-3);
        }
        if pid == 1 {
            return self.kill_with_info(pid, signal, info);
        }
        let target = self
            .slots
            .iter()
            .find(|t| t.state != State::Free && t.id.pid == pid as usize)
            .ok_or(-3isize)?;
        validate_kill(signal)?;
        let group = target.group;
        let uid = sender.credentials.uid;
        let dest = target.credentials.uid;
        // Check the actual credentials, never the caller-controlled si_uid.
        let allowed = group == sender.group
            || [uid.real, uid.effective]
                .iter()
                .any(|id| *id == dest.real || *id == dest.saved)
            || sender
                .credentials
                .capable(crate::linux_credentials::CAP_KILL)
            || (signal == SIGCONT as usize
                && self.slots[sender.group].sid == self.slots[group].sid);
        if !allowed {
            return Err(-1);
        }
        // A worker TID is valid, but the event belongs to its process.
        self.kill_with_info(self.slots[group].id.pid as i32, signal, info)
    }

    fn kill(&mut self, selector: i32, signal: usize) -> Result<(), isize> {
        let sender = self.slots[self.active].group;
        let info = SignalInfo::process(self.slots[sender].id.pid);
        self.kill_with_info(selector, signal, info)
    }

    fn kill_with_info(
        &mut self,
        selector: i32,
        signal: usize,
        info: SignalInfo,
    ) -> Result<(), isize> {
        validate_kill(signal)?;
        if selector == 1 {
            // The suite supervisor exists but has no userspace signal handler.
            return if signal == 0 { Ok(()) } else { Err(-1) };
        }
        let sender = self.slots[self.active].group;
        let mut found = false;
        for group in 0..self.process_end {
            let leader = &self.slots[group];
            if !leader.is_process(group) {
                continue;
            }
            let selected = match selector {
                0 => leader.pgid == self.slots[sender].pgid,
                -1 => group != sender,
                n if n > 0 => leader.id.pid == n as usize,
                n => n.checked_neg() == Some(leader.pgid),
            };
            if !selected {
                continue;
            }
            found = true; // kill(pid, 0) also observes unreaped zombies.
            if signal == 0 || !leader.state.is_live() {
                continue;
            }
            let directed = selector > 0 && group != sender && signal < 32;
            let notify = directed
                && leader.state == State::Ready
                && !leader.stopped
                && leader.scheduling.priority == 0
                && self.slots[self.active].scheduling.priority == 0
                && leader
                    .signals
                    .caught_ready(leader.shared_pending.mask)
                    .is_none();
            self.send_process_signal(group, signal, info)?;
            if selector > 0 {
                // A fresh, deliverable handler may be the only way a peer
                // can make progress. Honour normal queue order and FIFO.
                let receiver = &self.slots[group];
                if notify
                    && receiver.signals.caught_ready(receiver.shared_pending.mask) == Some(signal)
                {
                    self.slots[group].handoff_signal = Some(signal);
                    self.reschedule_after_dispatch = true;
                }
                break;
            }
        }
        if found { Ok(()) } else { Err(-3) } // ESRCH
    }

    fn finish(&mut self, slot: usize, wait_status: i32, fs: &mut crate::vfs::FileState) {
        let stopped_groups = self.stopped_groups_with_parent();
        let id = self.slots[slot].id;
        trace_process(format_args!(
            "exit pid={} status={:#x}",
            id.pid, wait_status
        ));
        #[cfg(feature = "ltp-target-timeout")]
        self.target_budget.exit(id.pid);
        fs.exit_process(id.pid);
        self.posix.remove(slot);
        self.slots[slot].cpu_timers = CpuTimers::EMPTY;
        self.real_timers.retain(|timer| timer.group != slot);

        self.slots[slot].signals.pending = Pending::EMPTY;
        self.slots[slot].shared_pending = Pending::EMPTY;
        self.slots[slot].state = if id.parent_pid == 1 {
            crate::suite::reportln!(
                "[la-process] supervisor reaped={} status={:#x}",
                id.pid,
                wait_status
            );
            State::Free
        } else {
            State::Zombie(wait_status)
        };
        self.quiet.forget_ordinary(slot);
        self.slots[slot].stopped = false;
        self.slots[slot].job_event = None;
        self.notify_parent(slot, wait_status, false);
        for index in self.used_slots() {
            let task = &mut self.slots[index];
            if task.state == State::Free {
                continue;
            }
            if task.id.parent_pid == id.pid {
                self.quiet.forget_ordinary(index);
                task.id.parent_pid = 1; // suite supervisor adopts orphans
                crate::suite::reportln!("[la-process] adopted={} from={}", task.id.pid, id.pid);
                if let State::Zombie(status) = task.state {
                    crate::suite::reportln!(
                        "[la-process] supervisor reaped={} status={:#x}",
                        task.id.pid,
                        status
                    );
                    task.state = State::Free;
                }
            }
        }
        self.resume_new_orphans(stopped_groups);
    }
}

pub(super) fn run(
    space: &mut AddressSpace<'static>,
    context: Context,
    mapping: ImageMapping,
    root: ProcessIdentity,
    next_pid: &mut usize,
    fs: &mut SuiteFiles<'_, '_>,
) -> Stop {
    if fs.descriptors.select_process(root.pid).is_err() {
        return Stop::Fault;
    }
    let Some(hz) = constant_clock::frequency() else {
        fs.descriptors.exit_process(root.pid);
        return Stop::Fault;
    };
    let budget = (u128::from(hz) * fs.user_timeout_ms as u128).div_ceil(1000);
    // 整组预算以本次运行的起点计算。后续创建子任务、唤醒或重新派发时
    // 只缩短下一次进入用户态的期限，不能重置用例的绝对截止时间。
    let case_limit = constant_clock::ticks().saturating_add(budget.min(u64::MAX.into()) as u64);
    // SAFETY: only one case can own the boot hart and run PLV3 at a time.
    let (actions, process_cpu) = unsafe {
        (
            &mut *addr_of_mut!(SIGNAL_ACTIONS),
            &mut *addr_of_mut!(PROCESS_CPU),
        )
    };
    trace_process(format_args!("begin root={}", root.pid));
    let mut roots = RootBanks::new(space);
    let mut tasks = Tasks::new(root, context, mapping, hz, actions, process_cpu);
    #[cfg(feature = "ltp-target-timeout")]
    tasks.target_budget.start(root.pid, hz, fs.target_seconds);
    let mut root_stop = None;
    let mut root_session = tasks.slots[0].sid;
    let mut release_detached = false;
    let mut missing = crate::suite::MissingSyscalls::default();
    let mut after_return = None;
    let mut forked = 0;
    let mut reaped = 0;
    loop {
        let space = roots.current();
        let resumed = after_return.take() == Some(tasks.active);
        let dispatched = matches!(tasks.kernel_slice, Some((slot, _)) if slot == tasks.active);
        tasks.finish_kernel_slice();
        tasks.trim_free_slots();
        // A busy peer can run until a sleeper is due, but no user process
        // or idle wait is allowed to outlive this case's hardware deadline.
        let now = constant_clock::ticks();
        if now >= case_limit {
            break;
        }
        tasks.charge_dispatch(tasks.active, tasks.turns.queue, now);
        // Pipe endpoints can also close during exec, dup replacement or exit.
        // Observe all such transitions before running another user instruction.
        let WakeState {
            woke,
            sleep,
            ordinary_only,
        } = tasks.wake_waiters(now, fs.descriptors);
        // A default stop may target a thread blocked in a syscall. Retain its
        // original wait until another process continues the entire thread group.
        let current = &tasks.slots[tasks.active];
        // 定时器已经结算。在单核下一次切换、陷入或显式发信以前，没有新信号来源。
        let pending = current.signals.pending.mask | tasks.slots[current.group].shared_pending.mask;
        if pending != 0 {
            tasks.take_job_stop();
        }
        if !tasks.runnable(tasks.active) {
            if let Some(next) = tasks.next_runnable(case_limit, fs.descriptors) {
                tasks.switch(next.slot, next.queue, &mut roots, fs.descriptors);
                continue;
            }
            break;
        }
        let selection = tasks.after_wake(now, ordinary_only && pending == 0);
        let peer = selection.filter(|next| next.slot != tasks.active);
        // Short CPU bursts in one process can finish before a sibling in
        // another address space runs at all. Bound contested ordinary
        // turns from the original dispatch, including inline syscalls.
        // 保留原有小进程组的调度阈值。可用页表容量只影响映射复用，
        // 不应改变同一工作负载在不同物理内存大小下的时间片。
        let mut slice = hz / 100 / tasks.family_divisor;
        if tasks.process_end <= LOW_STANDBY + 1
            && tasks.turns.queue == DispatchQueue::GlobalOrdinary
            && let Some(next) = peer
            && next.queue == DispatchQueue::GlobalOrdinary
            && tasks.slots[next.slot].vm != tasks.slots[tasks.active].vm
            && tasks.slots[next.slot].id.parent_pid == tasks.slots[tasks.active].id.parent_pid
        {
            // Leave room for the cost of switching parked roots (1.6 ms).
            slice = slice.min(hz / 625);
        }
        let slice_end = tasks.scheduled_at.saturating_add(slice.max(4));
        let preempt = woke || now >= slice_end || tasks.reschedule_after_dispatch;
        if let Some(next) = peer
            && (next.preempt || (dispatched && preempt))
        {
            if tasks.near_fifo(sleep, &next, now, case_limit) {
                continue;
            }
            tasks.charge_dispatch(next.slot, next.queue, now);
            tasks.switch(next.slot, next.queue, &mut roots, fs.descriptors);
            continue;
        }
        // 一次用户态运行可能先被睡眠到期、调度轮转或整组限时打断。
        // 逐项收紧上界，避免较晚算出的时间片掩盖已登记的更早唤醒。
        let mut deadline = tasks
            .next_deadline(sleep)
            .unwrap_or(case_limit)
            .min(case_limit);
        if let Some(next) = selection {
            if next.slot == tasks.active && next.queue != tasks.turns.queue {
                // The same task can continue under a different queue when a
                // window ends. Change class without restarting the slice.
                tasks.turns.queue = next.queue;
            }
            deadline = deadline.min(next.deadline);
        }
        if peer.is_some() {
            // Frequent syscalls do not grant a fresh quantum. A runnable peer
            // must receive CPU even if user code repeatedly leaves PLV3.
            // Switching address spaces can itself consume the poll refresh
            // interval. Allow one bounded dispatch attempt before rotating so
            // the task that can make the polled fd ready gets CPU time.
            let end = if !dispatched && preempt {
                tasks.reschedule_after_dispatch = true;
                now.saturating_add((hz / 10_000).max(4))
            } else {
                slice_end
            };
            deadline = deadline.min(end);
        }
        let active = tasks.active;
        // Return to the interrupted code before offering the next turn.
        // Rotating inside sigreturn would let a sender keep the receiver in
        // its handler forever. A blocked receiver uses the usual wait path.
        if resumed && peer.is_some() && tasks.slots[active].scheduling.priority == 0 {
            tasks.reschedule_after_dispatch = true;
        }
        let limits = tasks.current_limits();
        UserMemory::set_file_limits(limits.nofile.soft, limits.fsize.soft);
        let stack_limit = limits.stack.soft;
        // 读者被唤醒后可能同时收到信号。先消费上次留下的重试提示，只有就绪且
        // 线程和进程组均无待处理信号时，才考虑继续原来的驻留读。
        let retry_read = core::mem::take(&mut tasks.slots[active].retry_pipe_read)
            && matches!(tasks.slots[active].state, State::Ready)
            && tasks.slots[active].signals.pending.mask == 0
            && tasks.slots[tasks.slots[active].group].shared_pending.mask == 0;
        if pending != 0
            && let Err(sig) = tasks.deliver_active(hz, fs.descriptors)
        {
            if tasks.slots[tasks.slots[active].group].id.pid == root.pid {
                root_stop = Some(Stop::Fault);
            }
            tasks.exit_task(active, sig, true, space, fs);
            if let Some(next) = tasks.next_runnable(case_limit, fs.descriptors) {
                tasks.switch(next.slot, next.queue, &mut roots, fs.descriptors);
                continue;
            }
            break;
        }
        let leader = &tasks.slots[tasks.slots[active].group];
        let tgid = leader.id.pid;
        // Keep every dispatch boundary when CPU timers or pending signals
        // can require delivery, or a wait must clear its saved selector.
        let cpu_delay = leader.cpu_timers.delay(tasks.process_cpu[leader.group], hz);
        let can_inline = tasks.posix.len() == 0
            && cpu_delay.is_none()
            && leader.shared_pending.mask == 0
            && tasks.slots[active].signals.pending.mask == 0
            && tasks.slots[active].wait_pgid.is_none()
            && tasks.slots[active].select_wait.is_none()
            && tasks.slots[active].unix_wait.is_none();
        // 已就绪进程仍受原有时间片约束。只有私有匿名读端可以省去
        // 逐个复查。动态等待者最多一个，每次传输都核对真实队列，
        // 不根据 fd 号猜测 dup 或 fork 后的归属。保留所有重调度点。
        let mut observer = None;
        let inline_pipes = can_inline
            && matches!(tasks.slots[active].context.regs[11], 63 | 64)
            && !tasks.reschedule_after_dispatch
            && tasks.quiet.only_readers()
            && tasks.thread_start == LIMIT
            && tasks.thread_end == LIMIT
            && tasks.events().all(|i| {
                if i == active {
                    return true;
                }
                match tasks.slots[i].state {
                    State::Free | State::Waiting | State::Zombie(_) | State::Exited(_) => true,
                    State::Ready => !tasks.slots[i].stopped,
                    State::LocalIoWait(w) if observer.is_none() => {
                        observer = Some(w);
                        true
                    }
                    State::Sleeping(_) if observer.is_none() => {
                        observer = tasks.slots[i]
                            .select_wait
                            .as_ref()
                            .and_then(|w| w.local_poll());
                        observer.is_some()
                    }
                    _ => false,
                }
            });
        // A change to a shared disposition must reach all live peers.
        // Check only after an rt_sigaction, once per batch. No task can
        // fork, exit or change its VM during this single-hart window.
        let private_actions = can_inline
            && matches!(tasks.slots[active].context.regs[11], 129 | 134 | 139)
            && leader.group == active
            && !tasks.used_slots().any(|i| {
                let other = &tasks.slots[i];
                i != active
                    && other.state.is_live()
                    && (other.group == active
                        || (other.vm == leader.vm && other.sighand == leader.sighand))
            });
        let local_signals = private_actions
            && leader.state == State::Ready
            && !tasks.reschedule_after_dispatch
            && leader.socket_wait.is_none()
            && leader.receive_batch.is_none()
            && leader.handoff_frame.is_none()
            && leader.handoff_signal.is_none();
        let task = &mut tasks.slots[active];
        suite_vm::refresh(space);
        // The waiter is scheduled again in its own address space. Retry
        // the interrupted read before executing a redundant syscall trap.
        // Recheck the actual fd, queue and page just as on first entry.
        let entered_at = constant_clock::ticks();
        if retry_read && can_inline && task.context.regs[11] == 63 {
            let [fd, ptr, len] = [
                task.context.regs[4],
                task.context.regs[5],
                task.context.regs[6],
            ];
            if let Some(n) = short_io(fs.descriptors, fd, ptr, len, false) {
                task.complete_syscall(n as isize);
                if !inline_pipes || observer.is_some_and(|w| !w.unrelated_pipe(fs.descriptors, fd))
                {
                    tasks.charge_cpu(active, 0, constant_clock::ticks().wrapping_sub(entered_at));
                    continue;
                }
                if n != 0 {
                    tasks
                        .quiet
                        .transferred(fs.descriptors.local_poll_generation(), false);
                }
            }
        }
        tasks.rt_window.running(
            entered_at,
            task.scheduling.priority != 0
                || matches!(tasks.turns.queue, DispatchQueue::LocalOrdinary { .. }),
        );
        // A lone busy group can run without a scheduling quantum. Never
        // include CPU timers in next_deadline(), which also drives IDLE.
        if let Some(delay) = cpu_delay {
            deadline = deadline.min(entered_at.saturating_add(delay));
        }
        // 每批最多缓存八项软件翻译和一个普通 RAM 文件。驻留 open/close 也可能
        // 复用描述符槽，因此下方会在修改表项之前同时撤销文件提示与偏移指针。
        // 首次写入还可能把只读零页替换为私有页。即使虚拟地址未变，也要同时
        // 丢弃旧的读写翻译，不能只给原指针追加写权限。
        const NO_TRANSLATIONS: InlineTlb = [(usize::MAX, core::ptr::null_mut::<u8>(), 0); 8];
        let mut inline_tlb = NO_TRANSLATIONS;
        let mut fast_fd = crate::vfs::FastRamFd::EMPTY;
        // 只在本次陷阱直接返回外层时复用空管道快照。没有移动数据，
        // 不修改 PC 和参数。恢复运行时仍须重新检查描述符和用户映射。
        let mut empty_reader = None;
        let task_id = task.id;
        let mut paths = crate::vfs::PathWindow::new();
        // SAFETY: the sole hart owns the active slot, its pages and the timer.
        let event =
            unsafe {
                trap::resume_until(
                    space,
                    &mut task.context,
                    &mut tasks.dispatch_timer,
                    deadline,
                    |root, va, write| can_inline && suite_vm::first_access(root, va, write),
                    |space, ctx, changed| {
                        if !can_inline {
                            return None;
                        }
                        if changed {
                            inline_tlb = NO_TRANSLATIONS;
                        }
                        // A close or reopen can recycle a file table entry in this batch.
                        // Never carry an offset pointer across table changes or sigreturn.
                        if matches!(ctx.regs[11], 35 | 56 | 57 | 129 | 139) {
                            fast_fd = crate::vfs::FastRamFd::EMPTY;
                            ctx.seek_fd = usize::MAX;
                            ctx.seek_off_ptr = 0;
                            if matches!(ctx.regs[11], 129 | 139) {
                                inline_tlb = NO_TRANSLATIONS;
                            }
                        }
                        match ctx.regs[11] {
                            99 if ctx.regs[5] == 24 => {
                                task.robust = ctx.regs[4];
                                Some(0)
                            }
                            129 | 139 if local_signals => sigframe::FrameState {
                                context: ctx,
                                signals: &mut task.signals,
                                altstack: &mut task.altstack,
                            }
                            .resident_call(space, tgid, &tasks.actions[task.group]),
                            op @ (35 | 56) => {
                                let args = ctx.regs[4..10].try_into().ok()?;
                                let mut bytes = [0; 128];
                                let path = resident_name(ctx.regs[5], &mut inline_tlb, &mut bytes)?;
                                fs.descriptors.resident_path::<UserMemory>(
                                    &mut paths,
                                    op,
                                    args,
                                    path,
                                    UserMemory::realtime()?,
                                )
                            }
                            57 => fs.descriptors.resident_close(ctx.regs[4]),
                            135 => {
                                let args: [usize; 6] = ctx.regs[4..10].try_into().ok()?;
                                let [_, set, old, ..] = args;
                                if set != 0 {
                                    resident(set, 8, false)?;
                                }
                                if old != 0 {
                                    resident(old, 8, true)?;
                                }
                                Some(task.signals.sigprocmask(
                                    args,
                                    UserMemory::load,
                                    UserMemory::store,
                                ) as usize)
                            }
                            op @ (206 | 207)
                                if task.socket_wait.is_none() && task.receive_batch.is_none() =>
                            {
                                fs.descriptors.resident_socket_io(
                                    op,
                                    ctx.regs[4..10].try_into().ok()?,
                                    socket_buffer,
                                )
                            }
                            call @ (63 | 64 | 67 | 68) => {
                                let [fd, ptr, len] = [ctx.regs[4], ctx.regs[5], ctx.regs[6]];
                                let write = matches!(call, 64 | 68);
                                // Only classify transfers that fit the short buffer.
                                // Skip RAM probing for a pipe. Wakeups, blocking and
                                // buffers we cannot borrow stay with the dispatcher.
                                if matches!(call, 63 | 64)
                                    && (1..=SHORT_IO_BYTES).contains(&len)
                                    && let Some(queue) = fs.descriptors.anonymous_pipe_queue(fd)
                                {
                                    if inline_pipes
                                        && (!write || !tasks.quiet.watches(queue))
                                        && observer
                                            .is_none_or(|w| w.unrelated_pipe(fs.descriptors, fd))
                                    {
                                        // 空管道仅记等待快照。非阻塞、EOF、权限和通知等例外仍由 VFS 处理。
                                        if !write
                                            && let Some(wait) = fs.descriptors.empty_pipe_wait(fd)
                                        {
                                            resident(ptr, len, true)?;
                                            empty_reader = Some(wait);
                                            return None;
                                        }
                                        let n = short_io(fs.descriptors, fd, ptr, len, write)?;
                                        if n != 0 {
                                            tasks.quiet.transferred(
                                                fs.descriptors.local_poll_generation(),
                                                write,
                                            );
                                        }
                                        return Some(n);
                                    }
                                    return None;
                                }
                                let off = (call >= 67).then_some(ctx.regs[7] as i64);
                                let ticks = ctx.trap_ticks();
                                if len != 0
                                    && let Some(raw_ptr) =
                                        resident_cached(ptr, len, !write, &mut inline_tlb)
                                {
                                    // This entire user range already passed the read/write
                                    // check in resident_cached. Avoid walking the same page
                                    // again for plain memory-device I/O. Keep a cached RAM
                                    // file hot, and leave positional and split requests alone.
                                    if off.is_none()
                                        && !fast_fd.matches(fd)
                                        && fs.descriptors.resident_device_fd(fd, len, write)
                                    {
                                        if !write {
                                            // SAFETY: one writable, resident page, with guest stopped.
                                            crate::vfs::fast_zero_bytes(raw_ptr, len);
                                        }
                                        return Some(len);
                                    }
                                    let res = if write {
                                        fs.descriptors.fast_ram_write_raw(
                                            &mut fast_fd,
                                            fd,
                                            raw_ptr.cast_const(),
                                            len,
                                            off,
                                            limits.fsize.soft,
                                            || super::vfs_realtime_at(ticks),
                                        )
                                    } else {
                                        fs.descriptors.fast_ram_read_raw(
                                            &mut fast_fd,
                                            fd,
                                            raw_ptr,
                                            len,
                                            off,
                                            || super::vfs_realtime_at(ticks),
                                        )
                                    };
                                    sync_la_seek_hint(fs.descriptors, &fast_fd, ctx);
                                    match res {
                                        Ok(Some(n)) => return Some(n),
                                        Err(e) => return Some(e as usize),
                                        Ok(None) => {}
                                    }
                                }
                                inline_rw_slow(
                                    fs.descriptors,
                                    &mut fast_fd,
                                    &mut inline_tlb,
                                    ctx,
                                    call,
                                    fd,
                                    ptr,
                                    len,
                                    write,
                                    off,
                                    limits.fsize.soft,
                                    ticks,
                                )
                            }
                            62 => {
                                let res = fs.descriptors.fast_ram_lseek(
                                    &mut fast_fd,
                                    ctx.regs[4],
                                    ctx.regs[5] as i64,
                                    ctx.regs[6],
                                );
                                sync_la_seek_hint(fs.descriptors, &fast_fd, ctx);
                                match res {
                                    Ok(Some(pos)) => Some(pos),
                                    Err(e) => Some(e as usize),
                                    Ok(None) => None,
                                }
                            }
                            call @ (65 | 66 | 69 | 70) => inline_iov(
                                fs.descriptors,
                                &mut fast_fd,
                                &mut inline_tlb,
                                ctx,
                                call,
                                limits.fsize.soft,
                            ),
                            79 | 80 | 291 => {
                                inline_stat(fs.descriptors, &mut paths, &mut inline_tlb, ctx)
                            }
                            _ => inline_other(
                                fs.descriptors,
                                &mut fast_fd,
                                &mut inline_tlb,
                                ctx,
                                task_id,
                                tgid,
                                hz,
                                private_actions,
                                &mut task.signals,
                                tasks.actions,
                                task.group,
                            ),
                        }
                    },
                )
            };
        let trapped_at = constant_clock::ticks();
        tasks.turns.entered(active, tasks.rt_window.end);
        // 一次 resume 可能在内层处理多次短请求。用记录的用户态计数拆出系统时间，
        // 否则内层处理文件与信号的时间也会全部记到用户程序名下。
        let user = task.context.last_user_ticks();
        // Setting up and restoring the trap context used the same hart in PLV0.
        let system = trapped_at.wrapping_sub(entered_at).saturating_sub(user);
        tasks.charge_cpu(active, user, system);
        tasks.kernel_slice = Some((active, trapped_at));
        assert_eq!(event.plv, 3);
        let shared = tasks.slots[tasks.slots[active].group].shared_pending.mask;
        let task = &mut tasks.slots[active];
        let id = task.context.regs[11];
        let args: [usize; 6] = task.context.regs[4..10].try_into().unwrap();
        // 事件类型决定如何使用这份寄存器现场。定时器与可恢复的缺页都可能在
        // 普通指令处发生，不能仅凭寄存器里的调用号把它当成一次新系统调用。
        if event.is_timer() {
            // A previous task may have left an earlier one-shot running.
            // CPU time is already charged. Recheck sleepers, signals and
            // the current slice before deciding whether to rotate.
            if trapped_at < deadline {
                continue;
            }
            // PC already identifies the interrupted instruction. The common
            // dispatch path wakes due sleepers without advancing that PC.
        } else if resolve_stack_fault(event.badv, event.code, space)
            || suite_vm::resolve_fault(event.badv, event.code, space)
        {
            continue; // Retry the instruction using the newly installed leaf.
        } else if event.code != 11 || matches!(id, 93 | 94) {
            let (stop, status) = if event.code == 11 {
                let code = (args[0] & 0xff) as i32;
                (Stop::Exit(code), code << 8)
            } else {
                let mut signal = match event.code {
                    ecode if suite_vm::past_eof_fault(event.badv, ecode) => 7,
                    8 | 9 => 7,   // address/alignment error: SIGBUS
                    12 => 5,      // breakpoint: SIGTRAP
                    13 | 14 => 4, // illegal or privileged instruction: SIGILL
                    18 => 8,      // floating-point exception: SIGFPE
                    _ => 11,      // page or permission fault: SIGSEGV
                };
                if matches!(event.code, 1..=7) {
                    let code = if signal == 7
                        || space.contains_user_page(event.badv & !(PAGE_SIZE - 1))
                        || suite_vm::contains_mapping(event.badv)
                    {
                        2 // BUS_ADRERR for past EOF, SEGV_ACCERR for an existing mapping.
                    } else {
                        1 // SEGV_MAPERR
                    };
                    match tasks.deliver_memory_fault(signal, code, event.badv) {
                        Ok(()) => continue,
                        Err(fatal) => signal = fatal,
                    }
                }
                crate::println!(
                    "\n[la-firstcase] user fault ecode={} pc={:#x} badv={:#x}",
                    event.code,
                    tasks.slots[active].context.pc,
                    event.badv
                );
                (Stop::Fault, signal)
            };
            let task = &tasks.slots[active];
            if task.id.pid == root.pid {
                root_session = task.sid;
                root_stop = Some(stop);
            }
            tasks.exit_task(active, status, event.code != 11 || id == 94, space, fs);
        } else if can_inline
            && let Some(io) = empty_reader
                .map(Err)
                .or_else(|| dispatch_pipe(fs.descriptors, id, args))
        {
            match io {
                Ok(n) => {
                    task.complete_syscall(n as isize);
                    if n >= PAGE_SIZE
                        && task.scheduling.priority == 0
                        && fs.descriptors.pipe_at_boundary(args[0], id == 64)
                    {
                        tasks.reschedule_after_dispatch = true;
                    }
                    continue;
                }
                // Keep the PC and registers on the blocked read. A retry
                // must check the current fd, data and permissions again.
                Err(wait) => {
                    task.retry_pipe_read = true;
                    task.state = State::LocalIoWait(wait);
                }
            }
        } else if task.retrying_unix()
            && let Some((_, _, wait)) = task.unix_wait.take()
            && let Err(error) = fs.descriptors.check_unix_wait(wait, id, &args)
        {
            // Validate before either the network or ordinary file path can
            // interpret the old syscall arguments using a replacement fd.
            let rc = task.receive_result(error);
            task.complete_syscall(rc);
            continue;
        } else if let Some(step) = task.try_socket(fs.descriptors, id, args, hz, tgid) {
            match step {
                socket::Step::Complete => continue,
                socket::Step::Yield => tasks.slots[active].scheduling.at_tail(),
                socket::Step::Blocked => {}
                socket::Step::Batch(datagrams) => {
                    let mut pressure = false;
                    for sent in datagrams {
                        if let Some(receiver) = sent.readable {
                            tasks.wake_socket_readers(receiver);
                        }
                        pressure |= sent.pressure;
                    }
                    if !pressure {
                        continue;
                    }
                    tasks.slots[active].scheduling.at_tail();
                }
                socket::Step::Reply(receiver) => {
                    if !tasks.wake_socket_readers(receiver)
                        || tasks.slots[active].scheduling.priority != 0
                    {
                        continue;
                    }
                }
                socket::Step::Datagram(sent) => {
                    // Always wake actual readers. A reply that woke a blocked
                    // reader may reschedule before the sender blocks on the
                    // next request. One-way traffic can keep filling the FIFO.
                    let woke = sent
                        .readable
                        .is_some_and(|id| tasks.wake_socket_readers(id));
                    if sent.pressure {
                        tasks.slots[active].scheduling.at_tail();
                    } else if !sent.reply || !woke || tasks.slots[active].scheduling.priority != 0 {
                        continue;
                    }
                }
            }
        } else {
            match id {
                22 | 72 | 73 | 441 => {
                    if task.wait_fds(fs.descriptors, id, args, limits.nofile.soft, hz, shared) {
                        continue;
                    }
                }
                96 | 178 => {
                    if id == 96 {
                        task.clear_tid = args[0];
                    }
                    task.complete_syscall(task.id.pid as isize);
                    continue;
                }
                98..=100 | 113 | 137 | 449 => {
                    if let Some(value) = tasks.thread_syscall(id, args, hz) {
                        tasks.slots[active].complete_syscall(value);
                        continue;
                    }
                }
                101 => {
                    // nanosleep is a relative monotonic wait. Save rem until
                    // the task's mappings are active for signal delivery.
                    if !task.clock_nanosleep([1, 0, args[0], args[1], 0, 0], hz) {
                        continue;
                    }
                }
                102 | 103 => {
                    let result = tasks.itimer(id, args, hz);
                    tasks.slots[active].complete_syscall(result.map_or_else(|error| error, |()| 0));
                    continue;
                }
                107..=111 => {
                    let result = tasks.posix_syscall(id, args);
                    tasks.slots[active].complete_syscall(result);
                    continue;
                }
                171 | 266 => {
                    // adjtimex and clock_adjtime(CLOCK_REALTIME) use the
                    // same LP64 record. Do not discipline monotonic clocks.
                    let value = if id == 266 && args[0] as i32 != 0 {
                        if matches!(args[0] as i32, 1..=9 | 11) {
                            -95
                        } else {
                            -22
                        }
                    } else {
                        crate::la_timex::adjust(
                            args[usize::from(id == 266)],
                            task.credentials
                                .capable(crate::linux_credentials::CAP_SYS_TIME),
                            UserMemory::load,
                            UserMemory::store,
                        )
                        .unwrap_or_else(|err| err)
                    };
                    task.complete_syscall(value);
                    if value >= 0 {
                        tasks.rearm_realtime();
                    }
                    continue;
                }
                112 => {
                    let value = crate::linux_realtime::set(
                        args[0] as i32,
                        args[1],
                        task.credentials
                            .capable(crate::linux_credentials::CAP_SYS_TIME),
                        constant_clock::ticks(),
                        hz,
                        crate::la::rtc::disciplined_nanoseconds,
                        UserMemory::load,
                    );
                    task.complete_syscall(value);
                    if value >= 0 {
                        tasks.rearm_realtime();
                    }
                    continue;
                }
                115 => {
                    if !task.clock_nanosleep(args, hz) {
                        continue;
                    }
                    // With a sole ready FIFO task, keep its active mappings
                    // and avoid two rotations through the idle queue. The
                    // pre-dispatch deadline covers all other waits, alarms
                    // and the case limit. Only use absolute counter time.
                    if can_inline
                        && task.scheduling.priority > 0
                        && matches!(args[0] as i32, 1 | 7)
                        && args[1] & 1 != 0
                        && let State::ClockSleep { deadline: wake, .. } = task.state
                        && wake.ticks < deadline
                        && wake.ticks.saturating_sub(trapped_at) <= hz / 1000
                        && !tasks.used_slots().any(|i| i != active && tasks.runnable(i))
                    {
                        tasks.finish_kernel_slice();
                        tasks.rt_window.running(constant_clock::ticks(), false);
                        while constant_clock::ticks() < wake.ticks {
                            core::hint::spin_loop();
                        }
                        tasks.slots[active].make_ready();
                        continue;
                    }
                }
                132 => {
                    let value = task.altstack.syscall(
                        args[0],
                        args[1],
                        task.context.regs[3],
                        UserMemory::load,
                        UserMemory::store,
                    );
                    task.complete_syscall(value.map_or_else(|error| error, |()| 0));
                    continue;
                }
                133 => {
                    if let Err(errno) = task.sigsuspend(args[0], args[1]) {
                        task.complete_syscall(errno);
                        continue;
                    }
                }
                129..=131 | 134 | 135 | 138 => {
                    let result = match id {
                        138 => tasks.queue_signal(args).map_or_else(|errno| errno, |()| 0),
                        129 => tasks
                            .kill(args[0] as i32, args[1] as u32 as usize)
                            .map_or_else(|errno| errno, |()| 0),
                        130 | 131 => {
                            let (tid, sig) = if id == 130 {
                                (args[0], args[1])
                            } else {
                                (args[1], args[2])
                            };
                            let found = tasks
                                .slots
                                .iter()
                                .position(|t| t.state.is_live() && t.id.pid == tid);
                            match found {
                                Some(i)
                                    if id == 130
                                        || tasks.slots[tasks.slots[i].group].id.pid == args[0] =>
                                {
                                    tasks
                                        .send_signal(i, sig, SignalInfo::thread(tgid))
                                        .map_or_else(|e| e, |()| 0)
                                }
                                _ => -3,
                            }
                        }
                        134 => task.signals.sigaction(
                            &mut tasks.actions[task.group],
                            args,
                            UserMemory::load,
                            UserMemory::store,
                        ),
                        _ => task
                            .signals
                            .sigprocmask(args, UserMemory::load, UserMemory::store),
                    };
                    tasks.slots[active].complete_syscall(result);
                    if result != 0 {
                        continue;
                    }
                    if id == 134 && args[1] != 0 {
                        let group = tasks.slots[active].group;
                        tasks.publish_handler(group, args[0] as u32 as usize);
                    }
                    continue;
                }
                136 => {
                    let [address, size, ..] = args;
                    let value = if size > size_of::<u64>() {
                        -22
                    } else if size == 0 {
                        0
                    } else {
                        let pending = (task.signals.pending.mask | shared) & task.signals.blocked;
                        UserMemory::store(address, &pending.to_le_bytes()[..size])
                            .map_or_else(|error| error, |()| 0)
                    };
                    task.complete_syscall(value);
                    continue;
                }
                139 => {
                    let frame = task.context.regs[3];
                    if task.restore_frame().is_err() {
                        let signal = 11;
                        if tasks.slots[tasks.slots[active].group].id.pid == root.pid {
                            root_stop = Some(Stop::Fault);
                        }
                        tasks.exit_task(active, signal, true, space, fs);
                    } else {
                        if task.handoff_frame == Some(frame) {
                            task.handoff_frame = None;
                            after_return = Some(active);
                        }
                        continue;
                    }
                }
                114 => {
                    let result = platform::clock_resolution(args[0] as i32, args[1], hz);
                    task.complete_syscall(result.unwrap_or_else(|error| error));
                    continue;
                }
                122 | 123 => {
                    let result = tasks.affinity(id, args);
                    tasks.slots[active].complete_syscall(result.unwrap_or_else(|error| error));
                    continue;
                }
                153 => {
                    let now = constant_clock::ticks();
                    let mut usage = tasks.process_cpu[task.group];
                    usage.add_system(now.wrapping_sub(trapped_at));
                    let value =
                        crate::linux_times::times(args[0], usage, now, hz, UserMemory::store);
                    task.complete_syscall(value);
                    continue;
                }
                154 => {
                    let value = tasks.setpgid(args[0] as i32, args[1] as i32);
                    tasks.slots[active].complete_syscall(value);
                    continue;
                }
                155..=157 => {
                    let value = tasks.session(id, args[0] as i32);
                    tasks.slots[active].complete_syscall(value);
                    continue;
                }
                165 => {
                    let process = tasks.process_cpu[task.group];
                    let who = args[0] as i32;
                    let mut usage = match who {
                        0 => process,
                        1 => task.thread_cpu,
                        -1 => CpuTimes {
                            user: process.children_user,
                            system: process.children_system,
                            ..CpuTimes::ZERO
                        },
                        _ => {
                            task.complete_syscall(-22);
                            continue;
                        }
                    };
                    // Include this live syscall slice only in the snapshot.
                    if who != -1 {
                        usage.add_system(constant_clock::ticks().wrapping_sub(trapped_at));
                    }
                    let bytes = crate::linux_times::rusage(usage.user, usage.system, hz);
                    let value = UserMemory::store(args[1], &bytes).map_or_else(|e| e, |()| 0);
                    task.complete_syscall(value);
                    continue;
                }
                167 if matches!(args[0] as i32, 3 | 4) => {
                    let owner = task.group;
                    let value = crate::linux_credentials::dumpability(
                        &mut tasks.slots[owner].dumpable,
                        args,
                    );
                    tasks.slots[active].complete_syscall(value);
                    continue;
                }
                90 | 91 | 143..=152 | 158 | 159 | 167 | 174..=177
                    if id != 167 || matches!(args[0] as u32, 23 | 24) =>
                {
                    let mut cred = task.credentials;
                    let tid = task.id.pid;
                    let result = cred.syscall(
                        id,
                        args,
                        tid,
                        UserMemory::load,
                        UserMemory::store,
                        |other| {
                            if other == 1 {
                                return Some(crate::linux_credentials::Credentials::ROOT);
                            }
                            tasks
                                .slots
                                .iter()
                                .find(|t| t.state != State::Free && t.id.pid == other)
                                .map(|t| t.credentials)
                        },
                    );
                    if result.is_ok() {
                        if cred.invalidates_dumpability(&tasks.slots[active].credentials) {
                            let owner = tasks.slots[active].group;
                            tasks.slots[owner].dumpable = false;
                        }
                        tasks.slots[active].credentials = cred;
                        fs.descriptors.credentials = cred;
                    }
                    tasks.slots[active].complete_syscall(result.unwrap_or_else(|e| e));
                    continue;
                }
                163 | 164 | 261 => {
                    let result = crate::linux_rlimit::syscall(
                        id,
                        args,
                        UserMemory::load,
                        UserMemory::store,
                        |pid, resource, change| {
                            let slot = if pid == 0 {
                                active
                            } else {
                                tasks
                                    .slots
                                    .iter()
                                    .position(|t| {
                                        t.state != State::Free && t.id.pid == pid as usize
                                    })
                                    .ok_or(-3isize)?
                            };
                            let group = tasks.slots[slot].group;
                            let privileged = crate::linux_rlimit::authorize(
                                &tasks.slots[active].credentials,
                                &tasks.slots[slot].credentials,
                                tasks.slots[active].group == group,
                            )?;
                            tasks.slots[group]
                                .limits
                                .apply(resource, change, privileged)
                        },
                    );
                    if result == Err(-38) {
                        missing.record(id);
                    }
                    tasks.slots[active].complete_syscall(result.map_or_else(|e| e, |()| 0));
                    continue;
                }
                179 => {
                    // QEMU virt's constant clock advances from machine startup.
                    // Linux sysinfo counts the supervisor and unreaped tasks.
                    let uptime = constant_clock::ticks().div_ceil(hz);
                    let procs = 1 + tasks
                        .slots
                        .iter()
                        .filter(|t| t.state != State::Free)
                        .count();
                    let info = fs.descriptors.memory().sysinfo(uptime, procs as u16);
                    let result = UserMemory::store(args[0], &info).map_or_else(|e| e, |()| 0);
                    tasks.slots[active].complete_syscall(result);
                    continue;
                }
                194..=197 => {
                    task.complete_syscall(suite_vm::shm::syscall(id, args, tgid, space, fs));
                    continue;
                }
                214 | 215 | 222 | 226..=229 | 233 => {
                    let result = suite_vm::syscall(id, args, space, fs);
                    // 共享文件的打洞会改变其他地址空间下一次应读到的内容。即使当前任务
                    // 没有命中那些映射，恢复休眠任务时也不能直接沿用之前保存的页表。
                    if id == 233 && args[2] as i32 == 9 {
                        // MADV_REMOVE can affect aliases in parked address spaces.
                        tasks.parked.clear();
                        suite_vm::invalidate_file(crate::vfs::FileInvalidation::Removed, space);
                    }
                    task.complete_syscall(result);
                    continue;
                }
                220 | 435 => match tasks.fork(id, args, next_pid, fs.descriptors) {
                    Ok(child) => {
                        // Only the new VM can reuse a parked slot. The active
                        // parent has no parked copy. Publish its COW write
                        // protections before parking it during child-first
                        // handoff, so a later wake can restore it safely.
                        let vm = tasks.slots[child].vm;
                        tasks.parked.invalidate(vm);
                        suite_vm::refresh(space);
                        forked += 1;
                        if tasks.slots[active].scheduling.priority == 0
                            && tasks.turns.queue == DispatchQueue::GlobalOrdinary
                        {
                            // Keep the child-first handoff when it is the only
                            // peer. Otherwise a stream of reused child slots
                            // could jump past an already woken sleeper forever.
                            if let Some(next) = tasks.next_ready(constant_clock::ticks())
                                && next.slot != active
                            {
                                tasks.switch(next.slot, next.queue, &mut roots, fs.descriptors);
                            }
                        }
                        continue;
                    }
                    Err(error) => {
                        tasks.slots[tasks.active].complete_syscall(error);
                        continue;
                    }
                },
                221 | 281 => {
                    if task.group != active {
                        task.complete_syscall(-95); // de-threading a nonleader is not yet supported
                        continue;
                    }
                    // exec 只给调用者安装新映像。还有任务共用原地址空间时必须先找空槽，
                    // 否则装载新程序会覆盖其他任务仍在运行的代码和栈。
                    let vm = if tasks.other_vm_user(active) {
                        match tasks.vacant_vm(active) {
                            Ok(slot) => slot,
                            Err(error) => {
                                tasks.slots[active].complete_syscall(error);
                                continue;
                            }
                        }
                    } else {
                        tasks.slots[active].vm
                    };
                    let task = &mut tasks.slots[active];
                    let stack_limit = (stack_limit, task.credentials.auxv());
                    // Loading the first image after fork can consume the entire
                    // ordinary slice before the child runs a user instruction.
                    // Preserve only its remaining turn. Re-exec cannot renew it.
                    let first_load = (!task.execed
                        && task.scheduling.priority == 0
                        && tasks.turns.queue == DispatchQueue::GlobalOrdinary)
                        .then(constant_clock::ticks);
                    tasks.quiet.clear();
                    match task.exec((active, vm), stack_limit, (id, args), space, fs) {
                        Ok((_image, _script)) => {
                            #[cfg(feature = "ltp-target-timeout")]
                            tasks.target_budget.exec(task.id.pid, _image, _script);
                            if let Some(start) = first_load {
                                let elapsed = constant_clock::ticks().saturating_sub(start);
                                tasks.scheduled_at = tasks.scheduled_at.saturating_add(elapsed);
                            }
                            tasks.parked.clear();
                            tasks.actions[task.group].reset_caught();
                            tasks.posix.remove(task.group);
                            task.signals.after_exec();
                            task.altstack = AltStack::DISABLED;
                            task.robust = 0;
                            task.clear_tid = 0;
                            if let Some(parent) = task.vfork_parent.take() {
                                tasks.slots[parent].vfork_wait = false;
                            }
                            for slot in tasks.used_slots() {
                                let worker = &mut tasks.slots[slot];
                                if slot != active
                                    && worker.group == active
                                    && worker.state.is_live()
                                {
                                    fs.descriptors.cancel_record_lock_wait(worker.id.pid);
                                    fs.descriptors.cancel_fifo_open(worker.id.pid);
                                    fs.descriptors.exit_task(worker.id.pid);
                                    worker.signals.pending = Pending::EMPTY;
                                    worker.state = State::Free;
                                }
                            }
                            fs.descriptors
                                .select_task(tgid, tgid)
                                .expect("exec kept the leader's table");
                        }
                        Err(error) => task.complete_syscall(error),
                    }
                    // Success resumes at the new ELF entry, never at syscall+4.
                    continue;
                }
                95 | 260 => match tasks.wait_syscall(id, args, &mut reaped, hz) {
                    Ok(None) => tasks.slots[active].state = State::Waiting,
                    Ok(Some(result)) | Err(result) => {
                        tasks.slots[active].complete_syscall(result);
                        continue;
                    }
                },
                172 => {
                    let owner = task.group;
                    let pid = tasks.slots[owner].id.pid;
                    tasks.slots[active].complete_syscall(pid as isize);
                    continue;
                }
                118..=121 | 125 | 126 | 140 | 141 | 274 | 275 => {
                    let result = tasks.scheduler_call(id, args);
                    tasks.slots[active].complete_syscall(result.unwrap_or_else(|error| error));
                    continue;
                }
                124 => {
                    task.scheduling.at_tail();
                    task.complete_syscall(0);
                }
                _ => {
                    let task_tid = task.id.pid;
                    if matches!(id, 62 | 63 | 64 | 67 | 68 | 82 | 83) {
                        let fast = match id {
                            62 => fs
                                .descriptors
                                .try_ram_lseek(args[0], args[1] as i64, args[2]),
                            63 => fs.descriptors.try_ram_read_at::<UserMemory>(
                                args[0],
                                args[1],
                                args[2],
                                None,
                                super::vfs_realtime,
                            ),
                            64 => fs.descriptors.try_ram_write_at::<UserMemory>(
                                args[0],
                                args[1],
                                args[2],
                                None,
                                super::vfs_realtime,
                            ),
                            67 => fs.descriptors.try_ram_read_at::<UserMemory>(
                                args[0],
                                args[1],
                                args[2],
                                Some(args[3] as i64),
                                super::vfs_realtime,
                            ),
                            68 => fs.descriptors.try_ram_write_at::<UserMemory>(
                                args[0],
                                args[1],
                                args[2],
                                Some(args[3] as i64),
                                super::vfs_realtime,
                            ),
                            82 | 83 => fs.descriptors.try_ram_sync(args[0]),
                            _ => Ok(None),
                        };
                        match fast {
                            Ok(Some(n)) => {
                                task.complete_syscall(n as isize);
                                continue;
                            }
                            Err(error) => {
                                task.complete_syscall(error);
                                continue;
                            }
                            Ok(None) => {}
                        }
                    }
                    let value = if crate::vfs::FileState::handles(id) {
                        if let Some(pid) = fs.descriptors.proc_maps_request(id, args) {
                            tasks.publish_tasks(fs.descriptors, hz);
                            fs.descriptors.set_proc_maps(pid, tasks.proc_maps(pid));
                            fs.descriptors.mark_proc_fresh();
                        } else {
                            fs.descriptors.begin_lazy_proc();
                        }
                        let mut result = fs
                            .descriptors
                            .syscall_may_block::<UserMemory, _>(fs.disk, id, args, task_tid);
                        // procfs 首次查询发现快照过期时，先发布任务再用原参数重试。
                        // 只有更新后的结果才能用于判定本次请求是否真的需要阻塞。
                        if fs.descriptors.take_needs_proc_retry() {
                            tasks.publish_tasks(fs.descriptors, hz);
                            fs.descriptors.mark_proc_fresh();
                            result = fs
                                .descriptors
                                .syscall_may_block::<UserMemory, _>(fs.disk, id, args, task_tid);
                        }
                        if let Some((file, first)) = fs.descriptors.take_file_truncation() {
                            // Truncation may revoke an inactive file leaf.
                            tasks.parked.clear();
                            suite_vm::invalidate_file(
                                crate::vfs::FileInvalidation::Truncate(file, first),
                                space,
                            );
                        }
                        while let Some(sig) = fs.descriptors.take_pending_signal() {
                            match (sig.target, sig.si_fd) {
                                (crate::vfs::SignalTarget::Pid(pid), Some(fd)) => {
                                    let _ = tasks.kill_with_info(
                                        pid as i32,
                                        sig.signo,
                                        SignalInfo::sigpoll(5, 0x441, fd),
                                    );
                                }
                                (crate::vfs::SignalTarget::Pgrp(pgid), Some(fd)) => {
                                    let _ = tasks.kill_with_info(
                                        -(pgid as i32),
                                        sig.signo,
                                        SignalInfo::sigpoll(5, 0x441, fd),
                                    );
                                }
                                (crate::vfs::SignalTarget::Tid(tid), Some(fd)) => {
                                    if let Some(target_slot) = tasks.used_slots().find(|&s| {
                                        tasks.slots[s].state.is_live()
                                            && tasks.slots[s].id.pid == tid
                                    }) {
                                        let _ = tasks.send_signal(
                                            target_slot,
                                            sig.signo,
                                            SignalInfo::sigpoll(5, 0x441, fd),
                                        );
                                    }
                                }
                                (crate::vfs::SignalTarget::Pid(pid), None) => {
                                    let _ = tasks.kill(pid as i32, sig.signo);
                                }
                                (crate::vfs::SignalTarget::Pgrp(pgid), None) => {
                                    let _ = tasks.kill(-(pgid as i32), sig.signo);
                                }
                                (crate::vfs::SignalTarget::Tid(tid), None) => {
                                    let sender_pid = tasks.slots[tasks.slots[active].group].id.pid;
                                    if let Some(target_slot) = tasks.used_slots().find(|&s| {
                                        tasks.slots[s].state.is_live()
                                            && tasks.slots[s].id.pid == tid
                                    }) {
                                        let _ = tasks.send_signal(
                                            target_slot,
                                            sig.signo,
                                            SignalInfo::thread(sender_pid),
                                        );
                                    }
                                }
                            }
                        }
                        result
                    } else {
                        let outcome = la_user_dispatch(&task.context, &event, task.id, &mut None);
                        debug_assert!(!outcome.exited);
                        Some(outcome.value)
                    };
                    if let Some(value) = value {
                        if value == -32
                            && (matches!(id, 64 | 66 | 71 | 75 | 76 | 77)
                                || (matches!(id, 206 | 269) && args[3] & 0x4000 == 0)
                                || (id == 211 && args[2] & 0x4000 == 0))
                        {
                            let tgid = tasks.slots[tasks.slots[active].group].id.pid;
                            let _ = tasks.send_signal(active, 13, SignalInfo::process(tgid));
                        }
                        if value == -38 {
                            missing.record(id);
                        }
                        tasks.slots[active].complete_syscall(value);
                        continue;
                    }
                    // No bytes transferred. Preserve both the syscall PC and
                    // arguments so PLV3 retries after the pipe state changes.
                    tasks.slots[active].save_unix_wait(fs.descriptors, id, &args);
                    let generation = fs.descriptors.pipe_generation();
                    tasks.slots[active].state = if id == 25
                        && crate::vfs::is_blocking_record_lock(args[1] as u32)
                    {
                        State::RecordLockWait(generation)
                    } else if matches!(id, 45 | 56 | 265 | 437)
                        && let Some(deadline_ns) = fs.descriptors.next_lease_deadline_ns()
                    {
                        let now_ns = crate::la::rtc::unix_nanoseconds().unwrap_or(0);
                        let rem_ns = deadline_ns.saturating_sub(now_ns);
                        let ticks = (u128::from(rem_ns) * u128::from(hz))
                            .div_ceil(1_000_000_000)
                            .min(u128::from(u64::MAX)) as u64;
                        State::LeaseWait {
                            seen: generation,
                            deadline: constant_clock::ticks().saturating_add(ticks),
                        }
                    } else if matches!(id, 63 | 65)
                        && let Some(rem_ns) = fs.descriptors.timerfd_wait_ns(args[0])
                    {
                        let ticks = (u128::from(rem_ns) * u128::from(hz))
                            .div_ceil(1_000_000_000)
                            .min(u128::from(u64::MAX)) as u64;
                        State::LeaseWait {
                            seen: generation,
                            deadline: constant_clock::ticks().saturating_add(ticks),
                        }
                    } else if let Some(wait) = fs.descriptors.local_io_wait(id, args[0]) {
                        State::LocalIoWait(wait)
                    } else {
                        State::PipeWait(generation)
                    };
                }
            }
        }
        // The suite owns the lifetime of all tasks in this case. Finish
        // foreground and same-session background children normally. When the
        // root job has exited and only detached services remain, reclaim
        // those services before launching the next case.
        if matches!(root_stop, Some(Stop::Exit(_)))
            && !tasks
                .slots
                .iter()
                .any(|t| t.state.is_live() && tasks.slots[t.group].sid == root_session)
        {
            release_detached = true;
            break;
        }
        // next_runnable may idle to a sleeping task's deadline.
        tasks.finish_kernel_slice();
        match tasks.next_runnable(case_limit, fs.descriptors) {
            Some(next) => tasks.switch(next.slot, next.queue, &mut roots, fs.descriptors),
            None => break,
        }
    }
    // Includes sleeping orphans and live siblings of a timed-out process.
    // Release every remaining descriptor and mapping before the next case
    // can reuse this batch's shared RAM workspace.
    tasks.dispatch_timer.cancel();
    // 根进程先退出时仍可能有子任务存活。这里再检查整组期限，区分到达上限
    // 和任务间已无法推进的等待，避免只凭根进程退出码判定整组成功。
    let reached_limit = constant_clock::ticks() >= case_limit;
    for task in tasks.slots.iter() {
        if task.state.is_live() {
            if task.id.pid == tasks.slots[task.group].id.pid {
                fs.descriptors.exit_process(task.id.pid);
            }
            // With no runnable task and no timed wake, the remaining pipe/wait
            // dependencies cannot progress. An earlier root exit is insufficient.
            if !release_detached {
                root_stop = Some(if reached_limit {
                    Stop::Timeout
                } else {
                    Stop::Fault
                });
            }
        }
    }
    suite_vm::finish(roots.current(), fs.descriptors);
    missing.report();
    if forked > 0 {
        crate::suite::reportln!("[c-suite] forks={} waits_reaped={}", forked, reaped);
    }
    trace_process(format_args!("end root={}", root.pid));
    root_stop.unwrap_or(Stop::Fault) // no runnable task before root exit
}
