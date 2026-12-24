//! Boot-hart scheduler wait queue for kernel subsystems.
use super::{TaskControlBlock, TaskStatus, add_task, manager, schedule, take_current_task};
use crate::sync::UPSafeCell;
use alloc::collections::VecDeque;
use alloc::sync::Arc;

/// FIFO queue of task contexts awaiting a kernel event on one hart.
pub struct WaitQueue<W = ()> {
    blocked: UPSafeCell<VecDeque<(Arc<TaskControlBlock>, W)>>,
}

impl<W> WaitQueue<W> {
    /// Create an empty wait queue after the kernel allocator is available.
    pub fn new() -> Self {
        // SAFETY: the ch5 scheduler and its task state are single-hart.
        Self {
            blocked: unsafe { UPSafeCell::new(VecDeque::new()) },
        }
    }
}

impl WaitQueue {
    /// Check the event and block the current task if it still needs to wait.
    /// Call in task context with kernel interrupts masked and no borrowed
    /// state across the context switch. Recheck the condition after waking.
    /// Keep the queue live until its waiters have completed.
    pub fn park_if(&self, should_wait: impl FnOnce() -> bool) {
        self.park_with_interest((), None, should_wait);
    }

    /// Like park_if, with an optional absolute hardware-clock deadline.
    #[cfg(feature = "disk-suite")]
    pub(crate) fn park_if_until(
        &self,
        deadline: Option<usize>,
        should_wait: impl FnOnce() -> bool,
    ) {
        self.park_with_interest((), deadline, should_wait);
    }
}

impl<W> WaitQueue<W> {
    /// 在准备休眠时再次检查截止时间和等待条件。唤醒仅表示状态可能变化，
    /// 调用方恢复执行后仍需核对目标对象和就绪条件，不能直接视为操作成功。
    pub(crate) fn park_with_interest(
        &self,
        interest: W,
        deadline: Option<usize>,
        should_wait: impl FnOnce() -> bool,
    ) {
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
        self.blocked.exclusive_access().push_back((task, interest));
        // SAFETY: the event queue or scheduler retains the task across the switch.
        unsafe { schedule(context) };
        // A signal or timeout can wake us without consuming the event.
        self.blocked
            .exclusive_access()
            .retain(|(task, _)| Arc::as_ptr(task) != identity);
    }

    /// Move the oldest waiter to the ready queue. Return whether one existed.
    /// Call on the same hart after publishing the event's state.
    pub fn wake_one(&self) -> bool {
        loop {
            let Some((task, _)) = self.blocked.exclusive_access().pop_front() else {
                return false;
            };
            if Self::resume(task) {
                return true;
            }
        }
    }

    #[cfg(feature = "disk-suite")]
    pub(crate) fn is_empty(&self) -> bool {
        self.blocked.exclusive_access().is_empty()
    }

    /// Removed siblings cannot resume to take themselves off the queue.
    #[cfg(feature = "disk-suite")]
    pub(crate) fn discard_group(&self, tgid: usize) {
        self.blocked
            .exclusive_access()
            .retain(|(task, _)| task.tgid() != tgid);
    }

    fn resume(task: Arc<TaskControlBlock>) -> bool {
        let mut inner = task.inner_exclusive_access();
        match inner.task_status {
            TaskStatus::Sleeping => manager::cancel_sleep(&task),
            TaskStatus::Blocked => {}
            // A timeout or a signal has already made this task runnable.
            _ => return false,
        }
        inner.task_status = TaskStatus::Ready;
        drop(inner);
        add_task(task);
        true
    }

    #[cfg(feature = "disk-suite")]
    pub(crate) fn len(&self) -> usize {
        self.blocked.exclusive_access().len()
    }

    /// 仅当调用者已证明至多一个匹配时使用。删除时保持其余等待者顺序。
    #[cfg(feature = "disk-suite")]
    pub(crate) fn wake_unique(&self, mut ready: impl FnMut(&mut W) -> bool) -> bool {
        let mut blocked = self.blocked.exclusive_access();
        if let Some(index) = blocked.iter_mut().position(|(_, w)| ready(w)) {
            let (task, _) = blocked.remove(index).expect("matched waiter");
            Self::resume(task);
            true
        } else {
            false
        }
    }

    /// Keep the FIFO order and deadlines of waiters whose event has not occurred.
    #[cfg(feature = "disk-suite")]
    pub(crate) fn wake_matching(&self, mut ready: impl FnMut(&mut W) -> bool) {
        self.blocked
            .exclusive_access()
            .retain_mut(|(task, interest)| {
                if !ready(interest) {
                    return true;
                }
                Self::resume(Arc::clone(task));
                false
            });
    }

    /// Release event references before the suite discards a process family.
    #[cfg(feature = "disk-suite")]
    pub(crate) fn clear(&self) {
        self.blocked.exclusive_access().clear();
    }
}
