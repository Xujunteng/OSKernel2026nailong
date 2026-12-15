//! Source: rCore-Tutorial-v3/ch5@a55bd5598a19cd5878af9bd8211540cff48dd4d1, GPL-3.0.
//! Imported/adapted 2026-11-17; modification details in THIRD_PARTY.md.
//!Implementation of [`Processor`] and Intersection of control flow
use super::__switch;
use super::{TaskContext, TaskControlBlock};
use super::{TaskStatus, fetch_task};
use crate::sync::UPSafeCell;
use crate::trap::TrapContext;
use alloc::sync::Arc;
use lazy_static::*;
///Processor management structure
pub struct Processor {
    ///The task currently executing on the current processor
    current: Option<Arc<TaskControlBlock>>,
    #[cfg(feature = "disk-suite")]
    slice_armed: bool,
    #[cfg(feature = "disk-suite")]
    idle_timer: super::idle::IdleTimer,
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
            #[cfg(feature = "disk-suite")]
            idle_timer: Default::default(),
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

/// On this single hart, a lone ordinary task can idle on its own stack.
/// No task or scheduler borrow spans WFI. A competing event, a spurious
/// wake or a missed outer deadline returns control to the normal park path.
#[cfg(feature = "disk-suite")]
pub(super) fn idle_current_until(deadline: usize) -> bool {
    use crate::timer;
    if !super::manager::queues_empty() || PROCESSOR.exclusive_access().slice_armed {
        return false;
    }
    let Some(limit) = super::disk_suite::idle_limit() else {
        return false;
    };
    let next = super::disk_suite::itimer::next().map_or(limit, |at| limit.min(at));
    let task = current_task().expect("idle wait requires a running task");
    if task.inner_exclusive_access().scheduling.priority != 0 {
        return false;
    }
    let start = timer::get_time();
    let Some(armed) = PROCESSOR
        .exclusive_access()
        .idle_timer
        .arm(start, deadline, next)
    else {
        return false;
    };
    task.inner_exclusive_access()
        .charge_kernel_until(start as u64);
    idle_until(armed);
    let woke = timer::get_time();
    // Restore the next event during the bounded tail, never return early.
    crate::sbi::set_timer(next);
    if woke >= armed {
        PROCESSOR.exclusive_access().idle_timer.observe(
            armed,
            timer::get_time(),
            timer::frequency(),
        );
        while timer::get_time() < deadline {
            core::hint::spin_loop();
        }
    }
    let finish = timer::get_time();
    task.inner_exclusive_access().cpu_interval_start = finish as u64;
    #[cfg(feature = "ltp-target-timeout")]
    super::disk_suite::itimer::account_current_idle(task.tgid(), start, finish.min(deadline));
    finish >= deadline && finish < next
}

/// Switch once, returning on the idle stack when the task suspends or exits.
pub(super) fn run_next() -> bool {
    #[cfg(feature = "disk-suite")]
    super::disk_suite::itimer::expire();
    let mut processor = PROCESSOR.exclusive_access();
    let Some(task) = fetch_task() else {
        return false;
    };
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
    drop(task_inner);
    processor.current = Some(task);
    #[cfg(feature = "disk-suite")]
    let slice_armed = processor.slice_armed;
    drop(processor);
    #[cfg(feature = "disk-suite")]
    arm_dispatch_timer(slice_armed, priority);
    #[cfg(not(feature = "disk-suite"))]
    {
        let slice_end = crate::timer::slice_deadline();
        let interrupt_at =
            super::manager::next_deadline().map_or(slice_end, |sleep_end| sleep_end.min(slice_end));
        crate::sbi::set_timer(interrupt_at);
    }
    // The processor keeps the next task alive until control reaches its stack.
    unsafe { __switch(idle_task_cx_ptr, next_task_cx_ptr) };
    true
}

#[cfg(feature = "disk-suite")]
fn arm_dispatch_timer(slice_armed: bool, priority: i32) {
    let mut deadline = super::disk_suite::case_deadline();
    if let Some(wake) = super::manager::next_deadline() {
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
        deadline = deadline.min(super::manager::rt_phase(crate::timer::get_time()).1);
    }
    crate::sbi::set_timer(deadline);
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
    arm_dispatch_timer(true, 0);
}
///Take the current task,leaving a None in its place
pub fn take_current_task() -> Option<Arc<TaskControlBlock>> {
    let task = PROCESSOR.exclusive_access().take_current();
    #[cfg(feature = "disk-suite")]
    if let Some(task) = &task {
        task.inner_exclusive_access()
            .charge_kernel_until(crate::timer::get_time() as u64);
    }
    task
}
///Get running task
pub fn current_task() -> Option<Arc<TaskControlBlock>> {
    PROCESSOR.exclusive_access().current()
}
///Get token of the address space of current task
pub fn current_user_token() -> usize {
    let task = current_task().unwrap();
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
