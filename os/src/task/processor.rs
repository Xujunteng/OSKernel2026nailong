//! Source: rCore-Tutorial-v3/ch5@a55bd5598a19cd5878af9bd8211540cff48dd4d1, GPL-3.0.
//! Imported/adapted 2026-11-17; modification details in THIRD_PARTY.md.
//!Implementation of [`Processor`] and Intersection of control flow
use super::__switch;
use super::{TaskContext, TaskControlBlock};
use super::{TaskStatus, fetch_task};
use crate::sync::UPSafeCell;
use crate::trap::TrapContext;
use alloc::sync::Arc;
use core::sync::atomic::{AtomicUsize, Ordering};
use lazy_static::*;

static ACTIVE_USER_TOKEN: AtomicUsize = AtomicUsize::new(0);
#[cfg(feature = "disk-suite")]
static ACTIVE_FSIZE_LIMIT: AtomicUsize = AtomicUsize::new(0);
///Processor management structure
pub struct Processor {
    ///The task currently executing on the current processor
    current: Option<Arc<TaskControlBlock>>,
    #[cfg(feature = "disk-suite")]
    slice_armed: bool,
    ///The basic control flow of each core, helping to select and switch process
    idle_task_cx: TaskContext,
}

impl Processor {
    ///Create an empty Processor
    pub fn new() -> Self {
        Self {
            current: None,
            #[cfg(feature = "disk-suite")]
            slice_armed: false,
            idle_task_cx: TaskContext::zero_init(),
        }
    }
    ///Get mutable reference to `idle_task_cx`
    fn get_idle_task_cx_ptr(&mut self) -> *mut TaskContext {
        &mut self.idle_task_cx as *mut _
    }
    ///Get current task in moving semanteme
    pub fn take_current(&mut self) -> Option<Arc<TaskControlBlock>> {
        self.current.take()
    }
    ///Get current task in cloning semanteme
    pub fn current(&self) -> Option<Arc<TaskControlBlock>> {
        self.current.as_ref().map(Arc::clone)
    }
}

lazy_static! {
    pub static ref PROCESSOR: UPSafeCell<Processor> = unsafe { UPSafeCell::new(Processor::new()) };
}
///The main part of process execution and scheduling
///Loop `fetch_task` to get the process that needs to run, and switch the process through `__switch`
pub fn run_tasks() -> ! {
    loop {
        if !run_next()
            && let Some(deadline) = super::manager::next_deadline()
        {
            idle_until(deadline);
        }
    }
}

/// The idle stack holds no task or scheduler borrows while waiting.
pub(super) fn idle_until(deadline: usize) {
    crate::sbi::set_timer(deadline);
    // SAFETY: STIE is enabled. A pending local timer wakes WFI even with SIE masked.
    unsafe { core::arch::asm!("wfi", options(nomem, nostack)) };
}

/// Switch once, returning on the idle stack when the task suspends or exits.
pub(super) fn run_next() -> bool {
    #[cfg(feature = "disk-suite")]
    super::disk_suite::itimer::expire();
    let Some(task) = fetch_task() else {
        return false;
    };
    dispatch(task, false);
    true
}

/// As for run_next, but the sole ordinary sleeper already owns the
/// next alarm. Keep the same post-dispatch outcome and reaping path.
#[cfg(feature = "disk-suite")]
pub(super) fn run_prepared(task: Arc<TaskControlBlock>) -> bool {
    dispatch(task, true);
    true
}

// 调度器在切换前将任务交给 PROCESSOR 持有。保存上下文的指针必须跨越切换，
// 但任务与处理器的排他借用都必须在跳转前释放，供新任务陷入时重新获取。
fn dispatch(task: Arc<TaskControlBlock>, _alarm_prepared: bool) {
    let mut processor = PROCESSOR.exclusive_access();
    let idle_task_cx_ptr = processor.get_idle_task_cx_ptr();
    let mut task_inner = task.inner_exclusive_access();
    let next_task_cx_ptr = &task_inner.task_cx as *const TaskContext;
    task_inner.task_status = TaskStatus::Running;
    #[cfg(feature = "disk-suite")]
    {
        // Exclude idle time and time spent running other processes.
        task_inner.cpu_interval_start = crate::timer::get_time() as u64;
        processor.slice_armed =
            task_inner.scheduling.priority != 0 || super::manager::has_ready_normal_task();
    }
    #[cfg(feature = "disk-suite")]
    let priority = task_inner.scheduling.priority;
    let user_token = task_inner.get_user_token();
    // 保留切换例程需要的上下文地址，先归还任务内部借用。任务运行后
    // 可能立即陷入并再次访问同一任务或处理器，切换不能跨越这两处借用。
    drop(task_inner);
    #[cfg(feature = "disk-suite")]
    {
        let fsize = task.resource_limits.fsize_soft();
        ACTIVE_FSIZE_LIMIT.store(fsize, Ordering::Relaxed);
    }
    ACTIVE_USER_TOKEN.store(user_token, Ordering::Relaxed);
    processor.current = Some(task);
    #[cfg(feature = "disk-suite")]
    let slice_armed = processor.slice_armed;
    drop(processor);
    #[cfg(feature = "disk-suite")]
    if !_alarm_prepared {
        arm_dispatch_timer(slice_armed, priority);
    }
    #[cfg(not(feature = "disk-suite"))]
    {
        let slice_end = crate::timer::slice_deadline();
        let interrupt_at =
            super::manager::next_deadline().map_or(slice_end, |sleep_end| sleep_end.min(slice_end));
        crate::sbi::set_timer(interrupt_at);
    }
    // The processor keeps the next task alive until control reaches its stack.
    unsafe { __switch(idle_task_cx_ptr, next_task_cx_ptr) };
    #[cfg(feature = "disk-suite")]
    super::manager::rt_phase(crate::timer::get_time(), false);
}

#[cfg(feature = "disk-suite")]
fn dispatch_deadline(slice_armed: bool, priority: i32) -> usize {
    // 即使普通任务仍有时间片，较早的唤醒也需要中断。把适用的截止时间取最小值，
    // 避免把短睡眠推迟到下一次轮转，同时不越过用例限时。
    let mut deadline = super::disk_suite::case_deadline();
    if let Some(wake) = super::manager::dispatch_wake(priority) {
        deadline = deadline.min(wake);
    }
    if slice_armed {
        deadline = deadline.min(if priority == 0 {
            super::manager::ordinary_slice_end()
        } else {
            crate::timer::slice_deadline()
        });
    }
    if priority != 0 || super::manager::has_higher_priority_ready(0) {
        deadline =
            deadline.min(super::manager::rt_phase(crate::timer::get_time(), priority != 0).1);
    }
    deadline
}

#[cfg(feature = "disk-suite")]
fn arm_dispatch_timer(slice_armed: bool, priority: i32) {
    crate::sbi::dispatch_timer(dispatch_deadline(slice_armed, priority), priority == 0);
}

/// Wakeups of lower/equal priorities do not rotate SCHED_FIFO. Keep
/// the current stack and rearm the next event. The ordinary scheduler,
/// case reaper and signal path still run at their normal boundaries.
#[cfg(feature = "disk-suite")]
pub(super) fn keep_fifo_turn() -> bool {
    let priority = {
        let task = current_task().unwrap();
        let inner = task.inner_exclusive_access();
        if inner.scheduling.priority == 0 || !inner.signals.can_dispatch() {
            return false;
        }
        inner.scheduling.priority
    };
    if crate::timer::get_time() >= super::disk_suite::case_deadline() {
        return false;
    }
    // schedule_on_user_return tests the class budget and higher priorities
    // after all timer delivery, before another user instruction can run.
    arm_dispatch_timer(true, priority);
    true
}

/// Time spent running alone does not use up the slice shared with newly
/// runnable peers. Start it once on return to userspace when a peer appears.
#[cfg(feature = "disk-suite")]
pub(super) fn arm_slice_for_ready_peer() {
    let mut processor = PROCESSOR.exclusive_access();
    if processor.slice_armed || !super::manager::has_ready_normal_task() {
        return;
    }
    processor.slice_armed = true;
    drop(processor);
    // This is still the same dispatch. wake_due may already have moved
    // the earliest sleeper to Ready while interrupts were masked. Its
    // pending IRQ must survive even though it is no longer in next_deadline.
    crate::sbi::set_timer_earlier(dispatch_deadline(true, 0));
}
///Take the current task,leaving a None in its place
pub fn take_current_task() -> Option<Arc<TaskControlBlock>> {
    ACTIVE_USER_TOKEN.store(0, Ordering::Relaxed);
    #[cfg(feature = "disk-suite")]
    ACTIVE_FSIZE_LIMIT.store(0, Ordering::Relaxed);
    let task = PROCESSOR.exclusive_access().take_current();
    #[cfg(feature = "disk-suite")]
    if let Some(task) = &task {
        task.inner_exclusive_access()
            .charge_kernel_until(crate::timer::get_time() as u64);
    }
    task
}
/// Update cached active user token after in-place exec image replacement.
pub(crate) fn set_current_user_token(token: usize) {
    ACTIVE_USER_TOKEN.store(token, Ordering::Relaxed);
}
/// Update cached active RLIMIT_FSIZE soft limit after prlimit/setrlimit.
#[cfg(feature = "disk-suite")]
pub(crate) fn set_current_fsize_limit(limit: usize) {
    ACTIVE_FSIZE_LIMIT.store(limit, Ordering::Relaxed);
}
#[cfg(feature = "disk-suite")]
#[inline]
pub(crate) fn cached_fsize_limit() -> Option<usize> {
    let value = ACTIVE_FSIZE_LIMIT.load(Ordering::Relaxed);
    (value != 0).then_some(value)
}
/// Borrow the currently running task without cloning/dropping its Arc.
#[cfg(feature = "disk-suite")]
#[inline]
pub(crate) fn with_current_task_ref<R>(f: impl FnOnce(&TaskControlBlock) -> R) -> Option<R> {
    let processor = PROCESSOR.exclusive_access();
    processor.current.as_deref().map(f)
}
///Get running task
pub fn current_task() -> Option<Arc<TaskControlBlock>> {
    PROCESSOR.exclusive_access().current()
}
///Get token of the address space of current task
#[inline]
pub fn current_user_token() -> usize {
    let cached = ACTIVE_USER_TOKEN.load(Ordering::Relaxed);
    if cached != 0 {
        return cached;
    }
    // This query neither schedules nor retains the task. The token must
    // be sampled again after a switch, including a blocking file operation.
    let processor = PROCESSOR.exclusive_access();
    let task = processor.current.as_ref().unwrap();
    task.inner_exclusive_access().get_user_token()
}
///Get the mutable reference to trap context of current task
pub fn current_trap_cx() -> &'static mut TrapContext {
    current_task()
        .unwrap()
        .inner_exclusive_access()
        .get_trap_cx()
}
///Return to idle control flow for new scheduling
///
/// # Safety
/// The pointer must address a live kernel-stack TaskContext that remains
/// valid until this task is resumed; no borrow may span the context switch.
pub unsafe fn schedule(switched_task_cx_ptr: *mut TaskContext) {
    let mut processor = PROCESSOR.exclusive_access();
    let idle_task_cx_ptr = processor.get_idle_task_cx_ptr();
    drop(processor);
    unsafe {
        __switch(switched_task_cx_ptr, idle_task_cx_ptr);
    }
}
