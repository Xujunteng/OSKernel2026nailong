//! Boot-hart scheduler wait queue for kernel subsystems.
use super::{TaskControlBlock, TaskStatus, add_task, schedule, take_current_task};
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
        if !should_wait() {
            return;
        }
        let task = take_current_task().expect("parking requires a running task");
        let mut inner = task.inner_exclusive_access();
        inner.task_status = TaskStatus::Blocked;
        let context = &mut inner.task_cx as *mut _;
        drop(inner);
        self.blocked.exclusive_access().push_back(task);
        // SAFETY: the queue retains the task, and no queue borrow is held.
        unsafe { schedule(context) };
    }

    /// Move the oldest waiter to the ready queue. Return whether one existed.
    /// Call on the same hart after publishing the event's state.
    pub fn wake_one(&self) -> bool {
        let task = self.blocked.exclusive_access().pop_front();
        let Some(task) = task else {
            return false;
        };
        task.inner_exclusive_access().task_status = TaskStatus::Ready;
        add_task(task);
        true
    }
}
