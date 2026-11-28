//! Source: rCore-Tutorial-v3/ch5@a55bd5598a19cd5878af9bd8211540cff48dd4d1, GPL-3.0.
//! Imported/adapted 2026-11-17; modification details in THIRD_PARTY.md.
//!Implementation of [`TaskManager`]
use super::{TaskControlBlock, TaskStatus};
use crate::sync::UPSafeCell;
use crate::timer;
use alloc::collections::VecDeque;
use alloc::sync::Arc;
use lazy_static::*;
///A array of `TaskControlBlock` that is thread-safe
pub struct TaskManager {
    ready_queue: VecDeque<Arc<TaskControlBlock>>,
    sleeping: VecDeque<(usize, Arc<TaskControlBlock>)>,
}

/// A simple FIFO scheduler.
impl TaskManager {
    ///Creat an empty TaskManager
    pub fn new() -> Self {
        Self {
            ready_queue: VecDeque::new(),
            sleeping: VecDeque::new(),
        }
    }
    ///Add a task to `TaskManager`
    pub fn add(&mut self, task: Arc<TaskControlBlock>) {
        self.ready_queue.push_back(task);
    }
    fn wake_due(&mut self, now: usize) {
        while self
            .sleeping
            .front()
            .is_some_and(|(deadline, _)| *deadline <= now)
        {
            let (_, task) = self.sleeping.pop_front().unwrap();
            task.inner_exclusive_access().task_status = TaskStatus::Ready;
            self.add(task);
        }
    }

    ///Remove the first task and return it,or `None` if `TaskManager` is empty
    pub fn fetch(&mut self) -> Option<Arc<TaskControlBlock>> {
        self.wake_due(timer::get_time());
        self.ready_queue.pop_front()
    }
}

lazy_static! {
    pub static ref TASK_MANAGER: UPSafeCell<TaskManager> =
        unsafe { UPSafeCell::new(TaskManager::new()) };
}
///Interface offered to add task
pub fn add_task(task: Arc<TaskControlBlock>) {
    TASK_MANAGER.exclusive_access().add(task);
}

pub(super) fn sleep_task(deadline: usize, task: Arc<TaskControlBlock>) {
    let mut manager = TASK_MANAGER.exclusive_access();
    let index = manager
        .sleeping
        .partition_point(|(other, _)| *other <= deadline);
    manager.sleeping.insert(index, (deadline, task));
}
/// Cancel the timer when an event wakes a timed waiter first.
pub(super) fn cancel_sleep(task: &Arc<TaskControlBlock>) {
    let mut manager = TASK_MANAGER.exclusive_access();
    manager
        .sleeping
        .retain(|(_, sleeper)| !Arc::ptr_eq(task, sleeper));
}

/// Wake exactly once. A resumed file waiter removes its old event-queue entry.
#[cfg(feature = "disk-suite")]
pub(super) fn interrupt_for_signal(task: Arc<TaskControlBlock>) {
    let mut inner = task.inner_exclusive_access();
    match inner.task_status {
        TaskStatus::Sleeping | TaskStatus::WaitingForSignal(_) => cancel_sleep(&task),
        TaskStatus::Blocked | TaskStatus::WaitingForChild => {}
        _ => return,
    }
    inner.task_status = TaskStatus::Ready;
    drop(inner);
    add_task(task);
}

///Interface offered to pop the first task
pub fn fetch_task() -> Option<Arc<TaskControlBlock>> {
    TASK_MANAGER.exclusive_access().fetch()
}

pub(crate) fn wake_sleepers() {
    TASK_MANAGER.exclusive_access().wake_due(timer::get_time());
}

pub(super) fn next_deadline() -> Option<usize> {
    TASK_MANAGER
        .exclusive_access()
        .sleeping
        .front()
        .map(|(deadline, _)| *deadline)
}

/// Discard the previous process family before the suite reuses its PIDs.
#[cfg(feature = "disk-suite")]
pub(super) fn discard_case_tasks() {
    let mut manager = TASK_MANAGER.exclusive_access();
    manager.ready_queue.clear();
    manager.sleeping.clear();
}
