// SPDX-License-Identifier: GPL-3.0-only
//! The wait/wake pair used for musl thread synchronization and clear_child_tid.
use super::super::{TaskContext, TaskStatus, current_task, manager, schedule, take_current_task};
use super::signals;
use crate::mm::{UserAccess, translated_byte_buffer};
use crate::timer;

// Non-private operations on shared mappings need an inode/offset or shared
// anonymous backing key. Only address-space-local words are supported here.
fn word(address: usize, private: bool) -> Result<((usize, usize), u32), isize> {
    if !address.is_multiple_of(4) {
        return Err(-22);
    }
    let task = current_task().expect("futex from a running task");
    let inner = task.inner_exclusive_access();
    let token = inner.get_user_token();
    let chunks =
        translated_byte_buffer(token, address as *const u8, 4, UserAccess::Read).ok_or(-14isize)?;
    if !private && inner.memory_set.page_is_shared(address) {
        return Err(-38);
    }
    // Aligned 32-bit words fit in one validated page. The single hart cannot
    // run another user task between this load and registration of the waiter.
    let value = unsafe { chunks[0].0.cast::<u32>().read_volatile() };
    Ok(((token, address), value))
}

pub(crate) fn syscall([addr, op, val, timeout, ..]: [usize; 6]) -> isize {
    const PRIVATE: usize = 128;
    let command = op & !PRIVATE;
    if !matches!(command, 0 | 1) {
        super::missing_syscall(98);
        return -38;
    }
    let (key, actual) = match word(addr, op & PRIVATE != 0) {
        Ok(pair) => pair,
        Err(e) => {
            if e == -38 {
                super::missing_syscall(98);
            }
            return e;
        }
    };
    if command == 1 {
        return manager::wake_futex(key, val as u32 as usize) as isize;
    }
    if actual != val as u32 {
        return -11; // EAGAIN
    }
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
