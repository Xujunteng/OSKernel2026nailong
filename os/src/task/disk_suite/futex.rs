// SPDX-License-Identifier: GPL-3.0-only
//! Wait, wake and requeue for musl synchronization and clear_child_tid.
use super::super::{TaskContext, TaskStatus, current_task, manager, schedule, take_current_task};
use super::signals;
use crate::mm::{FutexKey, UserAccess, translated_byte_buffer};
use crate::timer;

fn word(address: usize, private: bool) -> Result<(FutexKey, *const u32), isize> {
    if !address.is_multiple_of(4) {
        return Err(-22);
    }
    let task = current_task().expect("futex from a running task");
    let inner = task.inner_exclusive_access();
    let token = inner.get_user_token();
    let chunks =
        translated_byte_buffer(token, address as *const u8, 4, UserAccess::Read).ok_or(-14isize)?;
    let key = inner.memory_set.futex_key(address, private)?;
    // Four-byte alignment keeps the checked word on one page.
    Ok((key, chunks[0].0.cast::<u32>()))
}

pub(crate) fn syscall([addr, op, val, arg4, addr2, _]: [usize; 6]) -> isize {
    const WAIT: usize = 0;
    const WAKE: usize = 1;
    const REQUEUE: usize = 3;
    const PRIVATE: usize = 128;
    let command = op & !PRIVATE;
    if !matches!(command, WAIT | WAKE | REQUEUE) {
        super::missing_syscall(98);
        return -38;
    }
    let private = op & PRIVATE != 0;
    let nr_wake = val as i32;
    let nr_requeue = arg4 as i32;
    if command == REQUEUE && (nr_wake < 0 || nr_requeue < 0) {
        return -22;
    }
    let (key, value_ptr) = match word(addr, private) {
        Ok(pair) => pair,
        Err(e) => return e,
    };
    if command == WAKE {
        return manager::wake_futex(&key, val as u32 as usize) as isize;
    }
    if command == REQUEUE {
        let (destination, _) = match word(addr2, private) {
            Ok(pair) => pair,
            Err(e) => return e,
        };
        return manager::requeue_futex(&key, &destination, nr_wake as usize, nr_requeue as usize)
            as isize;
    }
    // The single hart cannot run another user task between the checked word
    // load and registration of this waiter.
    if unsafe { value_ptr.read_volatile() } != val as u32 {
        return -11; // EAGAIN
    }
    let timeout = arg4;
    let deadline = if timeout == 0 {
        usize::MAX
    } else {
        match crate::linux_sleep::deadline(
            timeout,
            timer::get_time() as u64,
            timer::frequency() as u64,
            crate::disk::load_user_bytes,
        ) {
            Ok(end) if end > timer::get_time() as u64 => end as usize,
            Ok(_) => return -110,
            Err(e) => return e,
        }
    };
    let interrupted = if timeout == 0 {
        signals::ERESTARTSYS
    } else {
        -4
    }; // EINTR
    if signals::current_has_deliverable() {
        return interrupted;
    }
    let task = take_current_task().expect("park futex waiter");
    let mut inner = task.inner_exclusive_access();
    inner.futex_woken = false;
    inner.task_status = TaskStatus::WaitingForFutex(key);
    let context: *mut TaskContext = &mut inner.task_cx;
    drop(inner);
    manager::sleep_task(deadline, task);
    // SAFETY: the scheduler owns the saved stack until resumption or group exit.
    unsafe { schedule(context) };
    let task = current_task().expect("resumed futex waiter");
    let inner = task.inner_exclusive_access();
    if inner.futex_woken {
        0
    } else if signals::has_deliverable(&inner) {
        interrupted
    } else if timer::get_time() >= deadline {
        -110 // ETIMEDOUT
    } else {
        // A signal can become ignored between wakeup and dispatch. Userspace
        // rechecks its futex word after a spurious wake, as on Linux.
        0
    }
}
