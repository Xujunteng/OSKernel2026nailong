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
pub(crate) mod futex;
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
pub(crate) use process::{clone_process, wait4};

static mut ELF: [u8; suite::MAX_ELF_BYTES] = [0; suite::MAX_ELF_BYTES];
// SAFETY: only the boot supervisor and synchronous exec touch the staging
// buffer. This key describes its main-image prefix, not interpreter scratch.
static CACHED_ELF: UPSafeCell<Option<(u32, usize)>> = unsafe { UPSafeCell::new(None) };
// SAFETY: exec does not schedule, and the suite activates a single guest hart.
static EXEC_INPUT: UPSafeCell<crate::linux_exec::ExecInput> =
    unsafe { UPSafeCell::new(crate::linux_exec::ExecInput::EMPTY) };

fn read_interpreter<'a>(name: &str, scratch: &'a mut [u8]) -> Result<&'a [u8], isize> {
    let size = disk::read_exec(name, scratch)?;
    Ok(&scratch[..size])
}

pub(crate) fn execve(args: [usize; 3]) -> Result<(), isize> {
    let task = current_task().expect("exec from a suite task");
    // Changing a non-leader TID into the former leader PID requires de-threading.
    if task.getpid() != task.tgid() {
        return Err(-95);
    }
    let mut input = EXEC_INPUT.exclusive_access();
    input.capture(args, disk::load_user_bytes)?;
    input.with_vectors(|path, argv, envp| {
        // SAFETY: run_case finished copying the caller's ELF into user pages
        // before scheduling it. Only one synchronous exec can now use ELF.
        let buffer = unsafe { &mut *addr_of_mut!(ELF) };
        let mut headers = crate::linux_exec::shebang::ScriptHeaders::EMPTY;
        let mut cached = CACHED_ELF.exclusive_access();
        let exe = headers.resolve(path, buffer, |name, output| {
            disk::read_exec_cached(name, output, &mut cached)
        })?;
        drop(cached);
        // For a shebang this is the script interpreter; for a dynamic ELF
        // it is the main program, independently of its requested PT_INTERP.
        let identity = disk::exec_identity(exe.path)?;
        let (program, scratch) = buffer.split_at_mut(exe.size);
        let (image, sp, entry) = exe.with_argv(argv, |args| {
            // AT_EXECFN names the original executable, also for scripts.
            crate::mm::MemorySet::from_linux_exec(
                program,
                path,
                args,
                envp,
                rlimit::stack_soft_limit(),
                |name| read_interpreter(name, scratch),
            )
        })?;
        threads::stop_siblings(&RUN.exclusive_access(), &task);
        robust::cleanup(&task);
        task.replace_image(image, sp, entry);
        task.set_proc_comm(path);
        task.membership.did_exec();
        disk::commit_exec(identity);
        Ok(())
    })
}

struct Run {
    // This boot-stack supervisor creates each disk process and owns it until reap.
    pid: Arc<PidHandle>,
    started_at: u64,
    child: Option<Arc<TaskControlBlock>>,
    descendants: Vec<Arc<TaskControlBlock>>,
    outcome: Option<Outcome>,
    deadline_ms: usize,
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
        started_at: timer::get_time() as u64,
        child: None,
        descendants: Vec::new(),
        outcome: None,
        deadline_ms: 0,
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
    *CACHED_ELF.exclusive_access() = None;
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
    let task = match TaskControlBlock::new_linux_elf(elf, case.path, case.args, |name| {
        read_interpreter(name, scratch)
    }) {
        Ok(task) => task,
        Err(error) => return Outcome::Load(error),
    };
    disk::commit_exec(identity);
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
        state.deadline_ms = timer::get_time_ms().saturating_add(case.user_timeout_ms);
        state.missing = MissingSyscalls::default();
    }
    add_task(task);
    loop {
        let ran = processor::run_next();
        let mut state = RUN.exclusive_access();
        if !ran && state.outcome.is_none() {
            if let Some(sleep_end) = super::manager::next_deadline() {
                let case_end = ((state.deadline_ms as u128 * timer::frequency() as u128)
                    .div_ceil(1000))
                .min(usize::MAX as u128) as usize;
                if timer::get_time() < case_end {
                    drop(state);
                    processor::idle_until(sleep_end.min(case_end));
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
            disk::discard_file_waiters();
            super::manager::discard_case_tasks();
            for process in &remaining {
                if process.getpid() == process.tgid()
                    && !process.inner_exclusive_access().is_zombie()
                {
                    disk::exit_files(process.getpid());
                }
            }
            disk::exit_files(task.getpid());
            drop(remaining);
            suite::reportln!("[rv-suite] reap pid={} {}", task.getpid(), outcome);
            drop(task);
            return outcome;
        }
        // Reap finished orphans on the idle stack; nobody can wait for them.
        state.descendants.retain(|p| {
            let inner = p.inner_exclusive_access();
            !(inner.is_zombie() && inner.parent.is_none())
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
pub(crate) fn invalidate_file(file: u64, first: usize) {
    let run = RUN.exclusive_access();
    for task in run.tasks() {
        task.inner_exclusive_access()
            .memory_set
            .invalidate_file(file, first);
    }
    // User SATP is inactive here. __restore flushes translations when it is
    // installed, including for address spaces that are currently sleeping.
}

/// Publish the same process identities used by getppid, getpgid and getsid.
pub(crate) fn publish_proc_tasks(files: &mut disk::FileState) {
    use crate::linux_times::clock_ticks;
    use crate::task::TaskStatus;

    let run = RUN.exclusive_access();
    let hz = timer::frequency() as u64;
    files.proc_supervisor(run.pid.0, clock_ticks(run.started_at, hz));
    let mut count = 0;
    for task in run
        .visible_tasks()
        .filter(|task| task.getpid() == task.tgid())
    {
        let inner = task.inner_exclusive_access();
        let parent = inner.parent.as_ref().and_then(|p| p.upgrade());
        let ppid = parent.map_or(run.pid.0, |parent| parent.getpid());
        let state = match inner.task_status {
            TaskStatus::Running | TaskStatus::Ready => b'R',
            TaskStatus::Zombie => b'Z',
            _ => b'S',
        };
        files.proc_rv_names(count, &inner.proc_comm);
        files.proc_task(
            count,
            (task.getpid(), ppid),
            (task.membership.pgid() as i32, task.membership.sid() as i32),
            state,
            clock_ticks(inner.cpu_times_with_retired_workers().user, hz),
            clock_ticks(inner.proc_started_at, hz),
        );
        count += 1;
    }
    files.proc_finish_snapshot(count);
}

/// The supervisor, the root user task and its live or unreaped descendants.
pub(crate) fn process_count() -> u16 {
    let run = RUN.exclusive_access();
    (1 + usize::from(run.child.is_some()) + run.descendants.len()) as u16
}

pub(crate) fn expired() -> bool {
    timer::get_time_ms() >= RUN.exclusive_access().deadline_ms
}

pub(crate) fn missing_syscall(id: usize) {
    RUN.exclusive_access().missing.record(id);
}

/// Keep the supervisor's fault classification for the submitted root process.
pub(crate) fn fatal_page_fault(signo: usize) -> ! {
    let tgid = current_task().unwrap().tgid();
    if RUN
        .exclusive_access()
        .child
        .as_ref()
        .is_some_and(|root| root.tgid() == tgid)
    {
        exit(Outcome::Fault);
    }
    exit_group(-(signo as i32))
}

pub(crate) fn exit_group(code: i32) -> ! {
    exit_task(Outcome::Exit(code), true)
}

pub(crate) fn exit(outcome: Outcome) -> ! {
    exit_task(outcome, false)
}

fn exit_task(outcome: Outcome, group: bool) -> ! {
    let task = take_current_task().expect("active suite task");
    {
        let mut state = RUN.exclusive_access();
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
