// SPDX-License-Identifier: GPL-3.0-only
//! Run one isolated process family at a time and reap it on the idle stack.
use super::{
    PidHandle, TaskContext, TaskControlBlock, add_task, current_task, pid_alloc, processor,
    schedule, take_current_task,
};
use crate::suite::{self, Case, MissingSyscalls, Outcome};
use crate::sync::UPSafeCell;
use crate::{disk, sbi, timer, trap};
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::ptr::addr_of_mut;
use lazy_static::lazy_static;

pub(crate) mod child_signal;
pub(crate) mod clock;
mod core_dump;
pub(crate) mod futex;
// Both suite schedulers use the same bounded idle wake-up estimator.
#[path = "../../../kernel/src/la_suite_idle.rs"]
mod idle;
pub(crate) mod itimer;
mod process;
pub(crate) mod rlimit;
pub(crate) mod robust;
pub(crate) mod sched;
pub(crate) mod session;
mod signal_frame;
pub(crate) mod signals;
mod threads;
pub(crate) mod usage;
mod wait;
pub(crate) use process::clone_process;
pub(crate) use wait::{wait4, waitid};

static mut ELF: [u8; suite::MAX_ELF_BYTES] = [0; suite::MAX_ELF_BYTES];
// SAFETY: only the boot supervisor and synchronous exec touch the staging
// buffer. Slots keep alternating read-only EXT4 binaries hot in ELF[0..used].
static EXEC_CACHE: UPSafeCell<crate::linux_exec::ExecBufferCache> =
    unsafe { UPSafeCell::new(crate::linux_exec::ExecBufferCache::EMPTY) };

pub(crate) fn clear_exec_cache() {
    EXEC_CACHE.exclusive_access().clear();
}
// SAFETY: exec does not schedule, and the suite activates a single guest hart.
static EXEC_INPUT: UPSafeCell<crate::linux_exec::ExecInput> =
    unsafe { UPSafeCell::new(crate::linux_exec::ExecInput::EMPTY) };

fn read_interpreter<'a>(
    name: &str,
    scratch: &'a mut [u8],
    identity: &mut Option<disk::ExecIdentity>,
    key: &mut Option<(u32, usize)>,
) -> Result<&'a [u8], isize> {
    let (size, id) = disk::load_exec_at(crate::linux_exec::CWD, name, scratch, key)?;
    *identity = Some(id);
    Ok(&scratch[..size])
}

pub(crate) fn proc_maps(pid: u32) -> Result<disk::ProcMaps, isize> {
    let run = RUN.exclusive_access();
    let Some(task) = run
        .tasks()
        .find(|task| task.tgid() == pid as usize && task.getpid() == task.tgid())
    else {
        return Ok(disk::ProcMaps::default());
    };
    let inner = task.inner_exclusive_access();
    inner.memory_set.proc_maps()
}

/// 参数指针属于替换前的地址空间。先从当前用户页取出路径和参数，
/// 再为新映像构造初始栈。非首领线程还需要处理线程组身份迁移，入口单独拒绝。
pub(crate) fn execve(id: usize, args: [usize; 6]) -> Result<(), isize> {
    let task = current_task().expect("exec from a suite task");
    // Changing a non-leader TID into the former leader PID requires de-threading.
    if task.getpid() != task.tgid() {
        return Err(-95);
    }
    let mut input = EXEC_INPUT.exclusive_access();
    let token = super::current_user_token();
    let at = input.capture_call(id, args, disk::load_user_bytes, |addr, out| {
        crate::mm::read_user_c_string(token, addr as *const u8, out)
            .map(|bytes| bytes.len())
            .map_err(|err| match err {
                crate::mm::UserStringError::Fault => -14,
                crate::mm::UserStringError::TooLong => -36,
            })
    })?;
    #[cfg(feature = "ltp-job-groups")]
    input.default_tmpdir(disk::take_scratch);
    input.with_vectors(|path, argv, envp| {
        let filename = crate::linux_exec::exec_name(at.0, path);
        // SAFETY: run_case finished copying the caller's ELF into user pages
        // before scheduling it. Only one synchronous exec can now use ELF.
        let buffer = unsafe { &mut *addr_of_mut!(ELF) };
        let mut headers = crate::linux_exec::shebang::ScriptHeaders::EMPTY;
        let mut cache = EXEC_CACHE.exclusive_access();
        let (prog_off, exe, identity, key) =
            headers.resolve_at_cached(at, path, &filename, buffer, |dir, name, buf| {
                disk::load_exec_cached(dir, name, buf, &mut cache)
            })?;
        crate::mm::select_exec_text(key);
        let scratch_off = (cache.used().max(prog_off + exe.size) + 15) & !15;
        drop(cache);
        let mut interpreter = None;
        let (prefix, scratch) = buffer.split_at_mut(scratch_off);
        let program = &prefix[prog_off..prog_off + exe.size];
        let ids = task.credentials.exclusive_access().auxv();
        let (image, sp, entry) = exe.with_argv(argv, |args| {
            // AT_EXECFN names the original executable, also for scripts.
            crate::mm::MemorySet::from_linux_exec(
                program,
                &filename,
                args,
                envp,
                ids,
                rlimit::stack_soft_limit(),
                |name, key| read_interpreter(name, scratch, &mut interpreter, key),
            )
        })?;
        // 到这里新映像与栈已就绪。先完成可能失败的文件表准备，再停止同组线程并替换旧映像。
        let files = disk::prepare_exec_files()?;
        {
            let mut run = RUN.exclusive_access();
            threads::stop_siblings(&run, &task);
            // Only the leader may exec. All other members have left
            // the queues and cannot be executing on this hart. Retire
            // their old trap pages and stacks before the new image can
            // allocate again, without touching unrelated children.
            run.descendants
                .retain(|t| t.tgid() != task.tgid() || t.getpid() == task.getpid());
        }
        robust::cleanup(&task);
        task.replace_image(image, sp, entry);
        task.inner_exclusive_access().comm = disk::ProcStat::command(&filename);
        let mut credentials = task.credentials.exclusive_access();
        credentials.after_exec();
        task.inner_exclusive_access().dumpable = credentials.normal_dumpability();
        drop(credentials);
        itimer::discard_posix(task.tgid());
        task.membership.did_exec();
        #[cfg(feature = "ltp-target-timeout")]
        itimer::target_exec(task.tgid(), identity.image_key(), exe.path != filename);
        disk::commit_exec(identity, interpreter, files);
        process::release_vfork(&task);
        Ok(())
    })
}

struct Run {
    // This boot-stack supervisor creates each disk process and owns it until reap.
    pid: Arc<PidHandle>,
    supervisor_nice: i8,
    started_at: u64,
    child: Option<Arc<TaskControlBlock>>,
    descendants: Vec<Arc<TaskControlBlock>>,
    drain_until: Option<usize>,
    reap_pending: bool,
    outcome: Option<Outcome>,
    deadline: usize,
    missing: MissingSyscalls,
    // Last completed sleep is reported after the guest's own output frame.
    last_sleep: Option<(usize, usize, usize, usize)>,
}

impl Run {
    fn tasks(&self) -> impl Iterator<Item = &Arc<TaskControlBlock>> {
        self.child.iter().chain(&self.descendants)
    }

    fn leader(&self, tgid: usize) -> Arc<TaskControlBlock> {
        self.tasks()
            .find(|t| t.getpid() == tgid)
            .cloned()
            .expect("live thread group leader")
    }
}

pub(crate) fn credentials(id: usize, args: [usize; 6]) -> isize {
    let task = current_task().expect("credential syscall from a suite task");
    // Never hold a task borrow while copying through a user mapping.
    let mut cred = *task.credentials.exclusive_access();
    let result = cred.syscall(
        id,
        args,
        task.getpid(),
        disk::load_user_bytes,
        |ptr, bytes| {
            crate::mm::copy_to_user(super::current_user_token(), ptr as *mut u8, bytes).ok_or(-14)
        },
        |tid| {
            let run = RUN.exclusive_access();
            if tid == run.pid.0 {
                return Some(crate::linux_credentials::Credentials::ROOT);
            }
            run.visible_tasks()
                .find(|t| t.getpid() == tid)
                .map(|t| *t.credentials.exclusive_access())
        },
    );
    if result.is_ok() {
        let mut current = task.credentials.exclusive_access();
        if cred.invalidates_dumpability(&current) {
            current_leader().inner_exclusive_access().dumpable = false;
        }
        *current = cred;
    }
    result.unwrap_or_else(|e| e)
}

pub(crate) fn current_leader() -> Arc<TaskControlBlock> {
    let task = current_task().expect("running process");
    if task.tgid() == task.getpid() {
        task
    } else {
        RUN.exclusive_access().leader(task.tgid())
    }
}

lazy_static! {
    // SAFETY: the boot stack and this hart's trap handler take short, disjoint borrows.
    static ref RUN: UPSafeCell<Run> = unsafe { UPSafeCell::new(Run {
        pid: Arc::new(pid_alloc()),
        supervisor_nice: 0,
        started_at: timer::get_time() as u64,
        child: None,
        descendants: Vec::new(),
        drain_until: None,
        reap_pending: false,
        outcome: None,
        deadline: 0,
        missing: MissingSyscalls::default(),
        last_sleep: None,
    }) };
}

pub(crate) fn run() -> ! {
    suite::reportln!("[rv-suite] supervisor pid={}", RUN.exclusive_access().pid.0);
    trap::init();
    trap::enable_timer_interrupt();
    crate::loader::list_apps();
    #[cfg(feature = "official")]
    let failed = match disk::official_scripts() {
        Ok(scripts) => suite::official::run(&scripts, run_case),
        Err(error) => {
            suite::reportln!("[rv-suite] cannot scan test disk: {}", error);
            true
        }
    };
    #[cfg(not(feature = "official"))]
    let failed = suite::run(run_case);
    sbi::shutdown(failed)
}

fn run_case(case: &Case) -> Outcome {
    EXEC_CACHE.exclusive_access().clear();
    crate::mm::select_exec_text(None);
    // SAFETY: only called on the boot stack. The task receives copied user pages.
    let buffer = unsafe { &mut *addr_of_mut!(ELF) };
    let length = match disk::read_file(case.path, buffer) {
        Ok(length) => length,
        Err(error) => {
            suite::reportln!("[c-suite] disk error {}", error);
            return Outcome::Load("disk read");
        }
    };
    let (elf, scratch) = buffer.split_at_mut(length);
    #[cfg(not(feature = "official"))]
    let elf = match suite::verify(case, elf) {
        Ok(elf) => elf,
        Err(error) => return error,
    };
    if disk::start_case(case.cwd, case.workspace).is_err() {
        return Outcome::Load("cannot open case cwd");
    }
    let identity = match disk::exec_identity(case.path) {
        Ok(identity) => identity,
        Err(_) => return Outcome::Load("cannot resolve executable inode"),
    };
    let mut interpreter = None;
    let task = match TaskControlBlock::new_linux_elf(elf, case.path, case.args, |name| {
        read_interpreter(name, scratch, &mut interpreter, &mut None)
    }) {
        Ok(task) => task,
        Err(error) => return Outcome::Load(error),
    };
    task.inner_exclusive_access().comm = disk::ProcStat::command(case.path);
    let files = disk::prepare_exec_files().expect("initial table is private");
    disk::commit_exec(identity, interpreter, files);
    process::release_vfork(&task);
    let task = Arc::new(task);
    {
        let mut state = RUN.exclusive_access();
        assert!(state.child.replace(Arc::clone(&task)).is_none());
        suite::reportln!(
            "[rv-suite] spawn pid={} ppid={} path={}",
            task.getpid(),
            state.pid.0,
            case.path
        );
        let deadline_ms = timer::get_time_ms().saturating_add(case.user_timeout_ms);
        state.deadline = (deadline_ms as u128 * timer::frequency() as u128)
            .div_ceil(1000)
            .min(usize::MAX as u128) as usize;
        state.supervisor_nice = 0;
        state.missing = MissingSyscalls::default();
    }
    #[cfg(feature = "ltp-target-timeout")]
    itimer::start_targets(task.tgid(), case.target_seconds);
    add_task(task);
    let mut latency = idle::IdleLatency::new(timer::frequency() as u64);
    let mut prepared = None;
    loop {
        let ran = prepared
            .take()
            .map_or_else(processor::run_next, processor::run_prepared);
        let mut state = RUN.exclusive_access();
        // Also reap while a background process is draining. No kernel
        // stack in this set is running on the idle stack.
        state.reap_detached();
        if let Some(until) = state.drain_until {
            // Never idle waiting for a daemon. A fault or the original case
            // deadline still takes precedence over the root's exit status.
            let now = timer::get_time();
            if now >= state.deadline && state.outcome.is_none() {
                state.outcome = Some(Outcome::Timeout);
            }
            if ran && state.outcome.is_none() && now < until {
                continue;
            }
            state.drain_until = None;
            state.outcome.get_or_insert(Outcome::Exit(0));
        } else if matches!(state.outcome, Some(Outcome::Exit(0)))
            && state.descendants.iter().any(|task| {
                let inner = task.inner_exclusive_access();
                !inner.is_zombie() && !inner.children.is_empty()
            })
        {
            // A successful shell may exit before a background parent has
            // finished waiting for its own children. Detach its direct children
            // and let the runnable subtree finish on the normal scheduler.
            let root = state.child.as_ref().unwrap();
            let pid = root.getpid();
            let mut inner = root.inner_exclusive_access();
            inner.task_status = super::TaskStatus::Zombie;
            inner.memory_set.recycle_data_pages();
            for child in inner.children.drain(..) {
                child.inner_exclusive_access().parent = None;
            }
            drop(inner);
            state.outcome = None;
            state.drain_until = Some(timer::get_time().saturating_add(3 * timer::frequency()));
            drop(state);
            itimer::cancel(pid);
            disk::exit_files(pid);
            continue;
        }
        if !ran && state.outcome.is_none() {
            #[cfg(feature = "ltp-target-timeout")]
            itimer::check_unarmed_wait();
            if let Some(sleep_end) = super::manager::next_deadline() {
                let case_end = state.deadline;
                let start = timer::get_time();
                if start < case_end {
                    drop(state);
                    let deadline = sleep_end.min(case_end);
                    // No task is runnable. Use measured SBI/WFI latency to
                    // bring the hart up before the next deadline. A spurious
                    // wake must re-enter the scheduler immediately.
                    if deadline.saturating_sub(start) <= timer::frequency() / 1000
                        && super::manager::idle_fifo(
                            deadline,
                            start.saturating_add(timer::frequency() / 1000),
                        )
                    {
                        while timer::get_time() < deadline {
                            core::hint::spin_loop();
                        }
                        #[cfg(feature = "ltp-target-timeout")]
                        itimer::account_idle(start, deadline);
                        continue;
                    }
                    let armed = latency.arm_at(start as u64, deadline as u64) as usize;
                    if armed > start {
                        processor::idle_until(armed);
                        let woke = timer::get_time();
                        latency.observe(armed as u64, woke as u64);
                        #[cfg(feature = "ltp-target-timeout")]
                        itimer::account_idle(start, deadline);
                        if woke >= armed && woke < deadline {
                            prepared = super::manager::idle_sleeper(deadline, case_end);
                            if prepared.is_some() {
                                continue;
                            }
                            // Finish at most half of the idle interval (750 us
                            // absolute cap). Never expire a user's timer early.
                            while timer::get_time() < deadline {
                                core::hint::spin_loop();
                            }
                        }
                    }
                    continue;
                }
                state.outcome = Some(Outcome::Timeout);
            } else {
                // Only blocked processes remain, and no child can wake its parent.
                state.outcome = Some(Outcome::Fault);
            }
        }
        if let Some(outcome) = state.outcome.take() {
            if let Some((pid, start, deadline, woke)) = state.last_sleep.take() {
                suite::reportln!(
                    "[rv-suite] nanosleep pid={} start={} deadline={} woke={} frequency={}",
                    pid,
                    start,
                    deadline,
                    woke,
                    timer::frequency()
                );
            }
            let task = state.child.take().expect("supervised child");
            let remaining = core::mem::take(&mut state.descendants);
            state.missing.report();
            drop(state);
            // This profile owns the queue. Abandon any remaining children from
            // this case here, where none of their kernel stacks are executing.
            itimer::clear();
            crate::mm::select_exec_text(None);
            disk::discard_file_waiters();
            super::manager::discard_case_tasks();
            for process in &remaining {
                if process.getpid() == process.tgid()
                    && !process.inner_exclusive_access().is_zombie()
                {
                    disk::exit_files(process.getpid());
                }
            }
            if !task.inner_exclusive_access().is_zombie() {
                disk::exit_files(task.getpid());
            }
            drop(remaining);
            suite::reportln!("[rv-suite] reap pid={} {}", task.getpid(), outcome);
            drop(task);
            return outcome;
        }
    }
}

impl Run {
    // 延迟回收标记表示需要重新检查子任务状态。先取走本轮标记，
    // 避免把本轮检查期间新产生的回收请求也清掉。
    fn reap_detached(&mut self) {
        // Reap finished orphans on the idle stack; nobody can wait for them.
        // Only exit and successful exec can detach dead tasks. Avoid walking
        // the entire process tree on every yield, time slice or blocking I/O.
        if !core::mem::take(&mut self.reap_pending) {
            return;
        }
        // The leader may call SYS_exit while its workers continue.
        // It still owns process metadata and a VM, but never resumes.
        if let Some(root) = &self.child {
            let mut inner = root.inner_exclusive_access();
            if inner.task_status == super::TaskStatus::ExitedThread {
                drop(inner.kernel_stack.take());
            }
        }
        self.descendants.retain(|p| {
            let mut inner = p.inner_exclusive_access();
            if inner.task_status == super::TaskStatus::ExitedThread {
                drop(inner.kernel_stack.take());
                return true;
            }
            if !inner.is_zombie() {
                return true;
            }
            // __switch has returned on the idle stack. No zombie can run
            // again, even if waitid(WNOWAIT) keeps its exit record alive.
            drop(inner.kernel_stack.take());
            inner.parent.is_some()
        });
    }
}

pub(crate) fn parent_pid() -> isize {
    let task = current_leader();
    if let Some(parent) = &task.inner_exclusive_access().parent {
        return parent.upgrade().map_or(0, |p| p.getpid() as isize);
    }
    let supervisor = RUN.exclusive_access();
    if supervisor
        .child
        .as_ref()
        .is_some_and(|p| Arc::ptr_eq(p, &task))
        || supervisor.descendants.iter().any(|p| Arc::ptr_eq(p, &task))
    {
        supervisor.pid.0 as isize
    } else {
        0
    }
}

/// Shared thread address spaces may appear more than once in RUN. Revocation
/// is idempotent, and this includes a live worker whose leader already exited.
pub(crate) fn invalidate_file(change: crate::disk::FileInvalidation) {
    let run = RUN.exclusive_access();
    for task in run.tasks() {
        task.inner_exclusive_access()
            .memory_set
            .invalidate_file(change);
    }
    // User SATP is inactive here. __restore flushes translations when it is
    // installed, including for address spaces that are currently sleeping.
}

/// The supervisor, the root user task and its live or unreaped descendants.
pub(crate) fn process_count() -> u16 {
    let run = RUN.exclusive_access();
    (1 + usize::from(run.child.is_some()) + run.descendants.len()) as u16
}

pub(crate) fn expired() -> bool {
    timer::get_time() >= RUN.exclusive_access().deadline
}

pub(super) fn case_deadline() -> usize {
    let run = RUN.exclusive_access();
    run.drain_until
        .map_or(run.deadline, |until| until.min(run.deadline))
}

pub(crate) fn missing_syscall(id: usize) {
    RUN.exclusive_access().missing.record(id);
}

/// Preserve the runner's fault outcome for a faulting root process. A child
/// still reports its signal and completed core dump through wait4/waitid.
pub(crate) fn fatal_page_fault(signo: usize) -> ! {
    let tgid = current_task().unwrap().tgid();
    if RUN
        .exclusive_access()
        .child
        .as_ref()
        .is_some_and(|root| root.tgid() == tgid)
    {
        core_dump::write_current(signo);
        exit(Outcome::Fault);
    }
    fatal_signal(signo)
}

/// A negative exit code carries the Linux signal status to wait4. The high
/// bit records a completed core file. Snapshot the current thread before
/// exit_group removes it from the processor or tears down its address space.
pub(crate) fn fatal_signal(signo: usize) -> ! {
    let mut status = signo as i32;
    if core_dump::write_current(signo) {
        status |= 0x80;
    }
    exit_group(-status)
}

pub(crate) fn exit_group(code: i32) -> ! {
    exit_task(Outcome::Exit(code), true)
}

pub(crate) fn exit(outcome: Outcome) -> ! {
    exit_task(outcome, false)
}

fn exit_task(outcome: Outcome, group: bool) -> ! {
    crate::trap::leave_resident();
    let task = take_current_task().expect("active suite task");
    {
        let mut state = RUN.exclusive_access();
        state.reap_pending = true;
        match outcome {
            Outcome::Exit(code) => threads::exit(&mut state, &task, code, group),
            failure => state.outcome = Some(failure),
        }
    }
    drop(task);
    let mut unused = TaskContext::zero_init();
    // SAFETY: RUN retains the outgoing stack until __switch returns to the idle stack.
    unsafe { schedule(&mut unused) };
    unreachable!("exited suite task resumed")
}
