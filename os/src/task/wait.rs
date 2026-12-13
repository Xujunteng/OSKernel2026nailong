//! Boot-hart scheduler wait queue for kernel subsystems.
use super::{TaskControlBlock, TaskStatus, add_task, manager, schedule, take_current_task};
use crate::sync::UPSafeCell;
use alloc::collections::VecDeque;
use alloc::sync::Arc;

/// FIFO queue of task contexts awaiting a kernel event on one hart.
pub struct WaitQueue {
    blocked: UPSafeCell<VecDeque<Arc<TaskControlBlock>>>,
}

impl WaitQueue {
    /// Create an empty wait queue after the kernel allocator is available.
    pub fn new() -> Self {
        // SAFETY: the ch5 scheduler and its task state are single-hart.
        Self {
            blocked: unsafe { UPSafeCell::new(VecDeque::new()) },
        }
    }

    /// Check the event and block the current task if it still needs to wait.
    /// Call in task context with kernel interrupts masked and no borrowed
    /// state across the context switch. Recheck the condition after waking.
    /// Keep the queue live until its waiters have completed.
    pub fn park_if(&self, should_wait: impl FnOnce() -> bool) {
        self.park_inner(None, should_wait);
    }

    /// Like park_if, with an optional absolute hardware-clock deadline.
    #[cfg(feature = "disk-suite")]
    pub(crate) fn park_if_until(
        &self,
        deadline: Option<usize>,
        should_wait: impl FnOnce() -> bool,
    ) {
        self.park_inner(deadline, should_wait);
    }

    fn park_inner(&self, deadline: Option<usize>, should_wait: impl FnOnce() -> bool) {
        if deadline.is_some_and(|end| crate::timer::get_time() >= end) || !should_wait() {
            return;
        }
        let task = take_current_task().expect("parking requires a running task");
        let identity = Arc::as_ptr(&task);
        let mut inner = task.inner_exclusive_access();
        inner.task_status = if deadline.is_some() {
            TaskStatus::Sleeping
        } else {
            TaskStatus::Blocked
        };
        let context = &mut inner.task_cx as *mut _;
        drop(inner);
        if let Some(end) = deadline {
            manager::sleep_task(end, Arc::clone(&task));
        }
        self.blocked.exclusive_access().push_back(task);
        // SAFETY: the event queue or scheduler retains the task across the switch.
        unsafe { schedule(context) };
        // A signal or timeout can wake us without consuming the event.
        self.blocked
            .exclusive_access()
            .retain(|task| Arc::as_ptr(task) != identity);
    }

    /// Move the oldest waiter to the ready queue. Return whether one existed.
    /// Call on the same hart after publishing the event's state.
    pub fn wake_one(&self) -> bool {
        loop {
            let Some(task) = self.blocked.exclusive_access().pop_front() else {
                return false;
            };
            let mut inner = task.inner_exclusive_access();
            match inner.task_status {
                TaskStatus::Sleeping => manager::cancel_sleep(&task),
                TaskStatus::Blocked => {}
                // The timer already added this waiter to the ready queue.
                _ => continue,
            }
            inner.task_status = TaskStatus::Ready;
            drop(inner);
            add_task(task);
            return true;
        }
    }

    /// Removed siblings cannot resume to take themselves off the queue.
    #[cfg(feature = "disk-suite")]
    pub(crate) fn discard_group(&self, tgid: usize) {
        self.blocked
            .exclusive_access()
            .retain(|task| task.tgid() != tgid);
    }

    /// Release event references before the suite discards a process family.
    #[cfg(feature = "disk-suite")]
    pub(crate) fn clear(&self) {
        self.blocked.exclusive_access().clear();
    }
}
