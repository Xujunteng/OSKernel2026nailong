// SPDX-License-Identifier: GPL-3.0-only
//! Synchronous SIGCHLD notification for the single-hart Linux disk profile.
use super::signals;
use crate::disk::load_user_bytes;
use crate::mm::copy_to_user;
use crate::task::{TaskContext, TaskStatus, current_task, manager, schedule, take_current_task};
use crate::timer;

pub(super) const SIGCHLD: usize = 17;
const SIGSET_SIZE: usize = size_of::<u64>();

fn read_set(address: usize) -> Result<u64, isize> {
    read_mask(address, load_user_bytes)
}

fn read_mask(
    address: usize,
    load: impl FnOnce(usize, &mut [u8]) -> Result<(), isize>,
) -> Result<u64, isize> {
    let mut bytes = [0; SIGSET_SIZE];
    load(address, &mut bytes)?;
    Ok(u64::from_le_bytes(bytes) & !signals::UNMASKABLE)
}

pub(crate) fn sigprocmask(args: [usize; 6]) -> isize {
    sigprocmask_with(args, load_user_bytes, |token, addr, bytes| {
        copy_to_user(token, addr as *mut u8, bytes).ok_or(-14)
    })
}

pub(crate) fn sigprocmask_with(
    [how, set, old, size, ..]: [usize; 6],
    load: impl FnOnce(usize, &mut [u8]) -> Result<(), isize>,
    store: impl FnOnce(usize, usize, &[u8]) -> Result<(), isize>,
) -> isize {
    if size != SIGSET_SIZE {
        return -22;
    }
    // Load user input first: musl may use the same buffer for set and old.
    // 新旧掩码可能共用缓冲区。先保存输入，若随后写回旧值失败，任务仍沿用原掩码。
    let change = if set == 0 {
        None
    } else {
        match read_mask(set, load) {
            Ok(mask) => Some(mask),
            Err(error) => return error,
        }
    };
    let task = current_task().expect("sigprocmask from a running task");
    let mut task = task.inner_exclusive_access();
    let prev = task.signals.blocked;
    let next = match (change, how as u32) {
        (None, _) => prev,
        (Some(mask), 0) => prev | mask,
        (Some(mask), 1) => prev & !mask,
        (Some(mask), 2) => mask,
        _ => return -22,
    };
    if old != 0 && store(task.get_user_token(), old, &prev.to_le_bytes()).is_err() {
        return -14;
    }
    task.signals.blocked = next;
    0
}

pub(crate) fn sigtimedwait([set, info, timeout, size, ..]: [usize; 6]) -> isize {
    if size != SIGSET_SIZE {
        return -22;
    }
    let set = match read_set(set) {
        Ok(mask) => mask,
        Err(error) => return error,
    };
    let deadline = if timeout == 0 {
        usize::MAX // the suite watchdog still bounds a deadlocked case
    } else {
        match crate::linux_sleep::deadline(
            timeout,
            timer::get_time() as u64,
            timer::frequency() as u64,
            load_user_bytes,
        ) {
            Ok(end) => end as usize,
            Err(error) => return error,
        }
    };
    loop {
        {
            let task = current_task().expect("sigtimedwait from a running task");
            let mut inner = task.inner_exclusive_access();
            match signals::dequeue_waited(&mut inner, set, info) {
                Ok(Some(signal)) => return signal as isize,
                Err(errno) => return errno,
                Ok(None) => {}
            }
            if signals::has_deliverable(&inner) {
                return -4; // EINTR for a caught signal outside the requested set
            }
        }
        if timer::get_time() >= deadline {
            return -11; // EAGAIN includes a zero-timeout poll with no pending signal.
        }
        // The single hart cannot run a child between checking pending and
        // parking. The timer queue owns this reference while the stack sleeps.
        let task = take_current_task().expect("park signal waiter");
        let mut inner = task.inner_exclusive_access();
        inner.task_status = TaskStatus::WaitingForSignal(set);
        let context: *mut TaskContext = &mut inner.task_cx;
        drop(inner);
        manager::sleep_task(deadline, task);
        // SAFETY: the suite owns parked stacks until they resume or the case ends.
        unsafe { schedule(context) };
    }
}
