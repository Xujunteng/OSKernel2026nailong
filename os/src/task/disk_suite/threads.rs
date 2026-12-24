// SPDX-License-Identifier: GPL-3.0-only
//! Thread exits clear a userspace word; only a completed process is waitable.
use super::{Outcome, Run, TaskControlBlock, disk, process, robust};
use crate::mm::copy_to_user;
use crate::task::{TaskStatus, manager};
use alloc::sync::Arc;

fn has_exited(task: &TaskControlBlock) -> bool {
    matches!(
        task.inner_exclusive_access().task_status,
        TaskStatus::ExitedThread | TaskStatus::Zombie
    )
}

fn clear_tid(task: &TaskControlBlock) {
    let mut inner = task.inner_exclusive_access();
    let address = core::mem::take(&mut inner.clear_child_tid);
    if address != 0 {
        let token = inner.get_user_token();
        // 先清零再唤醒，等待方醒来后会重读线程编号。清零失败时不能向等待方报告退出。
        if copy_to_user(token, address as *mut u8, &[0; 4]).is_some() {
            let key = inner.memory_set.futex_key(address, false);
            drop(inner);
            if let Ok(key) = key {
                manager::wake_futex(&key, 1, u32::MAX);
            }
        }
    }
}

fn finish_worker(worker: &TaskControlBlock, leader: &TaskControlBlock) {
    robust::cleanup(worker);
    clear_tid(worker);
    disk::exit_thread_files(worker.getpid());
    let mut inner = worker.inner_exclusive_access();
    inner.task_status = TaskStatus::Zombie;
    let mut group = leader.inner_exclusive_access();
    let (user, system) = &mut group.retired_worker_ticks;
    *user = user.saturating_add(inner.cpu_times.user);
    *system = system.saturating_add(inner.cpu_times.system);
}

/// Called by the current group on successful leader exec or a group exit.
pub(super) fn stop_siblings(run: &Run, leader: &TaskControlBlock) {
    // Remove timer and futex waiters before clearing TIDs can wake them.
    // Releasing a detached fd table can wake pipe waiters. Remove the whole
    // group first so teardown cannot enqueue a sibling that will never resume.
    disk::discard_group_file_waiters(leader.tgid());
    manager::remove_group(leader.tgid());
    for worker in run
        .tasks()
        .filter(|t| t.tgid() == leader.tgid() && t.getpid() != leader.tgid())
    {
        if !has_exited(worker) {
            finish_worker(worker, leader);
        }
    }
}

pub(super) fn exit(run: &mut Run, task: &Arc<TaskControlBlock>, code: i32, whole_group: bool) {
    super::itimer::exit_thread(task.tgid(), task.getpid());
    let leader = run.leader(task.tgid());
    if whole_group {
        stop_siblings(run, &leader);
    } else {
        if task.getpid() == task.tgid() {
            let mut inner = task.inner_exclusive_access();
            inner.exit_code = code;
            inner.task_status = TaskStatus::ExitedThread;
        } else {
            finish_worker(task, &leader);
        }
        if run
            .tasks()
            .any(|t| t.tgid() == task.tgid() && !has_exited(t))
        {
            if task.getpid() == task.tgid() {
                robust::cleanup(task);
                clear_tid(task);
                // The dead leader remains waitable while other threads run.
                disk::exit_thread_files(task.getpid());
            }
            return;
        }
    }
    robust::cleanup(&leader);
    clear_tid(&leader);
    let status = if whole_group {
        code
    } else {
        leader.inner_exclusive_access().exit_code
    };
    if run
        .child
        .as_ref()
        .is_some_and(|root| Arc::ptr_eq(root, &leader))
    {
        run.outcome = Some(if status < 0 {
            Outcome::Fault
        } else {
            Outcome::Exit(status)
        });
    } else {
        disk::exit_files(leader.tgid());
        process::finish_child(run, &leader, status);
    }
}
