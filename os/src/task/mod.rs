//! Source: rCore-Tutorial-v3/ch5@a55bd5598a19cd5878af9bd8211540cff48dd4d1, GPL-3.0.
//! Imported/adapted 2026-11-17; modification details in THIRD_PARTY.md.
//! Task management implementation
//!
//! Everything about task management, like starting and switching tasks is
//! implemented here.
//!
//! A single global instance of [`TaskManager`] called `TASK_MANAGER` controls
//! all the tasks in the whole operating system.
//!
//! A single global instance of [`Processor`] called `PROCESSOR` monitors running
//! task(s) for each core.
//!
//! A single global instance of [`PidAllocator`] called `PID_ALLOCATOR` allocates
//! pid for user apps.
//!
//! Be careful when you see `__switch` ASM function in `switch.S`. Control flow around this function
//! might not be what you expect.
mod context;
#[cfg(feature = "disk-two-cases")]
pub(crate) mod disk_batch;
#[cfg(feature = "disk-suite")]
pub(crate) mod disk_suite;
mod manager;
mod pid;
mod processor;
mod switch;
#[allow(clippy::module_inception)]
mod task;
mod wait;

use crate::loader::get_app_data_by_name;
#[cfg(not(any(feature = "disk-two-cases", feature = "disk-suite")))]
use crate::sbi::shutdown;
use alloc::sync::Arc;
use lazy_static::*;
pub use manager::{TaskManager, fetch_task};
use switch::__switch;
pub(crate) use task::TaskControlBlock;
use task::TaskStatus;

pub use context::TaskContext;
pub use manager::add_task;
pub(crate) use manager::wake_sleepers;
pub use pid::{KernelStack, PidAllocator, PidHandle, pid_alloc};
pub(crate) use processor::set_current_user_token;

#[cfg(feature = "disk-suite")]
pub(crate) fn on_tick() {
    if !processor::keep_fifo_turn() {
        preempt_current();
    }
}

pub use processor::{
    Processor, current_task, current_trap_cx, current_user_token, run_tasks, schedule,
    take_current_task,
};
#[cfg(feature = "disk-suite")]
pub(crate) use processor::{cached_fsize_limit, set_current_fsize_limit, with_current_task_ref};
pub use wait::WaitQueue;
/// Suspend the current 'Running' task and run the next task in task list.
pub fn suspend_current_and_run_next() {
    // A voluntarily yielding FIFO task goes behind already due peers.
    #[cfg(feature = "disk-suite")]
    manager::TASK_MANAGER
        .exclusive_access()
        .wake_due(crate::timer::get_time());
    requeue_current_and_run_next(add_task);
}

#[cfg(feature = "disk-suite")]
pub(crate) fn preempt_current() {
    requeue_current_and_run_next(manager::enqueue_preempted);
}

/// Offer an ordinary turn after bulk I/O fills or drains a pipe. The
/// byte count is already committed. Never voluntarily rotate a FIFO task.
#[cfg(feature = "disk-suite")]
pub(crate) fn yield_at_pipe_boundary() {
    if manager::has_ready_normal_task()
        && current_task().is_some_and(|task| task.inner_exclusive_access().scheduling.priority == 0)
    {
        suspend_current_and_run_next();
    }
}

/// Apply scheduling decisions for tasks woken during a kernel operation.
#[cfg(feature = "disk-suite")]
pub(crate) fn schedule_on_user_return() {
    let (priority, signal_yield) = {
        let task = current_task().unwrap();
        let mut inner = task.inner_exclusive_access();
        (inner.scheduling.priority, inner.signals.take_yield())
    };
    let now = crate::timer::get_time();
    // A syscall may have finished across a timer deadline. Avoid an
    // otherwise immediate trap just to preempt for a newly ready FIFO.
    manager::TASK_MANAGER.exclusive_access().wake_due(now);
    let (phase, until) = manager::rt_phase(now, priority != 0);
    if priority != 0 {
        // A running ordinary task may have just promoted itself.
        crate::sbi::set_timer_earlier(until);
    }
    let ordinary = phase != manager::RtPhase::Realtime;
    if (ordinary && priority != 0 && manager::has_ready_normal_task())
        || ((!ordinary || priority != 0) && manager::has_higher_priority_ready(priority))
    {
        preempt_current();
    } else if priority == 0 {
        // Keep FIFO windows and ordinary queue ordering intact. No task or
        // run-queue reference from the signal path survives this switch.
        if signal_yield
            && !manager::has_higher_priority_ready(0)
            && manager::has_ready_normal_task()
        {
            preempt_current();
        } else {
            processor::arm_slice_for_ready_peer();
        }
    }
}

fn requeue_current_and_run_next(enqueue: fn(Arc<TaskControlBlock>)) {
    // There must be an application running.
    let task = take_current_task().unwrap();

    // ---- access current TCB exclusively
    let mut task_inner = task.inner_exclusive_access();
    let task_cx_ptr = &mut task_inner.task_cx as *mut TaskContext;
    // Change status to Ready
    task_inner.task_status = TaskStatus::Ready;
    drop(task_inner);
    // ---- release current PCB

    enqueue(task);
    // jump to scheduling cycle
    // SAFETY: the saved context belongs to the queued, live task.
    unsafe { schedule(task_cx_ptr) };
}

/// Block the running task until an absolute RISC-V time-counter deadline.
///
/// Call from task context with the kernel's normal interrupt state. An already
/// expired deadline returns immediately. The scheduler wakes expired sleepers
/// before picking the next ready task.
pub fn sleep_until(deadline: usize) {
    sleep_until_deadline(manager::SleepDeadline::counter(deadline));
}

fn sleep_until_deadline(deadline: manager::SleepDeadline) {
    if crate::timer::get_time() >= deadline.ticks {
        return;
    }
    let task = take_current_task().expect("sleep requires a running task");
    let mut inner = task.inner_exclusive_access();
    inner.task_status = TaskStatus::Sleeping;
    let context = &mut inner.task_cx as *mut TaskContext;
    drop(inner);
    manager::park_until(deadline, task);
    // SAFETY: the sleep queue keeps the task and its saved context alive.
    unsafe { schedule(context) };
}

/// pid of usertests app in make run TEST=1
pub const IDLE_PID: usize = 1;

/// Exit the current 'Running' task and run the next task in task list.
#[cfg(not(any(feature = "disk-two-cases", feature = "disk-suite")))]
pub fn exit_current_and_run_next(exit_code: i32) {
    // take from Processor
    let task = take_current_task().unwrap();

    let pid = task.getpid();
    if pid == IDLE_PID {
        #[cfg(feature = "disk-firstcase")]
        {
            println!("[firstcase] user exited code={}", exit_code);
            if exit_code == 0 {
                println!("#### OS COMP TEST GROUP END basic-musl ####");
            }
        }
        println!("[ch5] init exited code={}", exit_code);
        println!(
            "[kernel] Idle process exit with exit_code {} ...",
            exit_code
        );
        if exit_code != 0 {
            //crate::sbi::shutdown(255); //255 == -1 for err hint
            shutdown(true)
        } else {
            //crate::sbi::shutdown(0); //0 for success hint
            shutdown(false)
        }
    }

    // **** access current TCB exclusively
    let mut inner = task.inner_exclusive_access();
    // Change status to Zombie
    inner.task_status = TaskStatus::Zombie;
    // Record exit code
    inner.exit_code = exit_code;
    // do not move to its parent but under initproc

    // ++++++ access initproc TCB exclusively
    {
        let mut initproc_inner = INITPROC.inner_exclusive_access();
        for child in inner.children.iter() {
            child.inner_exclusive_access().parent = Some(Arc::downgrade(&INITPROC));
            initproc_inner.children.push(child.clone());
        }
    }
    // ++++++ release parent PCB

    inner.children.clear();
    // deallocate user space
    inner.memory_set.recycle_data_pages();
    drop(inner);
    // **** release current PCB
    // drop task manually to maintain rc correctly
    drop(task);
    // we do not have to save task context
    let mut _unused = TaskContext::zero_init();
    // SAFETY: this exiting task never resumes; the local context lives through switch.
    unsafe { schedule(&mut _unused as *mut _) };
}

/// End the active suite process and return to its boot-stack runner.
#[cfg(feature = "disk-suite")]
pub fn exit_current_and_run_next(exit_code: i32) {
    disk_suite::exit(crate::suite::Outcome::Exit(exit_code));
}

/// Exit the current disk test and dispatch the next audited fixture.
#[cfg(feature = "disk-two-cases")]
pub fn exit_current_and_run_next(exit_code: i32) {
    disk_batch::exit(take_current_task().unwrap(), exit_code);
}

lazy_static! {
    ///Globle process that init user shell
    pub static ref INITPROC: Arc<TaskControlBlock> = Arc::new(TaskControlBlock::new(
        get_app_data_by_name("initproc").unwrap()
    ));
}
///Add init process to the manager
pub fn add_initproc() {
    add_task(INITPROC.clone());
}

/// Queue the static disk ELF as PID 1 without instantiating the teaching init.
#[cfg(all(
    feature = "disk-firstcase",
    not(any(feature = "disk-two-cases", feature = "disk-suite"))
))]
pub(crate) fn add_firstcase(data: &[u8], argv0: &str) -> Result<(), &'static str> {
    let task = TaskControlBlock::new_linux_elf(data, argv0, &[])?;
    if task.getpid() != IDLE_PID {
        return Err("disk first case must be PID 1");
    }
    add_task(Arc::new(task));
    Ok(())
}
