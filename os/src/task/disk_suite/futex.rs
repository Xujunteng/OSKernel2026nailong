// SPDX-License-Identifier: GPL-3.0-only
//! Linux futex waits, selective wakeups and requeues on the RV disk suite.
use super::super::{TaskContext, TaskStatus, current_task, manager, schedule, take_current_task};
use super::{clock::Timeout, signals};
use crate::mm::{FutexKey, UserAccess, translated_byte_buffer};

fn word(address: usize, private: bool) -> Result<(FutexKey, *const u32), isize> {
    if !address.is_multiple_of(4) {
        return Err(-22);
    }
    let task = current_task().expect("futex from a running task");
    let inner = task.inner_exclusive_access();
    let token = inner.get_user_token();
    let mut chunks =
        translated_byte_buffer(token, address as *const u8, 4, UserAccess::Read).ok_or(-14isize)?;
    let key = inner.memory_set.futex_key(address, private)?;
    // Four-byte alignment keeps the checked word on one page.
    Ok((key, chunks.next().ok_or(-14isize)?.0.cast::<u32>()))
}

pub(crate) fn syscall([addr, op, val, arg4, addr2, val3]: [usize; 6]) -> isize {
    const WAIT: usize = 0;
    const WAKE: usize = 1;
    const REQUEUE: usize = 3;
    const WAIT_BITSET: usize = 9;
    const WAKE_BITSET: usize = 10;
    const PRIVATE: usize = 128;
    const CLOCK_REALTIME: usize = 256;
    let command = op as u32 as usize & !(PRIVATE | CLOCK_REALTIME);
    let realtime = op & CLOCK_REALTIME != 0;
    if !matches!(command, WAIT | WAKE | REQUEUE | WAIT_BITSET | WAKE_BITSET)
        || (realtime && command != WAIT_BITSET)
    {
        super::missing_syscall(98);
        return -38;
    }
    let mask = if matches!(command, WAIT_BITSET | WAKE_BITSET) {
        val3 as u32
    } else {
        u32::MAX
    };
    let private = op & PRIVATE != 0;
    let nr_wake = val as i32;
    let nr_requeue = arg4 as i32;
    if command == REQUEUE && (nr_wake < 0 || nr_requeue < 0) {
        return -22;
    }
    let deadline = if matches!(command, WAIT | WAIT_BITSET) && arg4 != 0 {
        let timeout = match (command, realtime) {
            (WAIT, _) => Timeout::Relative,
            (_, true) => Timeout::AbsoluteRealtime,
            _ => Timeout::AbsoluteMonotonic,
        };
        match timeout.deadline(arg4) {
            Ok(end) => end,
            Err(errno) => return errno,
        }
    } else {
        manager::SleepDeadline::counter(usize::MAX)
    };
    if mask == 0 {
        return -22;
    }
    let (key, value_ptr) = match word(addr, private) {
        Ok(pair) => pair,
        Err(e) => return e,
    };
    if matches!(command, WAKE | WAKE_BITSET) {
        let (woken, local) = manager::user_wake_futex(&key, val as u32 as usize, mask);
        drop(key);
        // 释放锁后，给同组等待者一次按原队列顺序运行的机会，避免释放者连续
        // 抢回互斥量。切换前释放映射引用和管理器借用，保留本次实际唤醒数。
        if local {
            crate::task::suspend_current_and_run_next();
        }
        return woken as isize;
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
    park(
        TaskStatus::WaitingForFutex { key, mask },
        deadline,
        arg4 == 0,
    )
}

pub(crate) fn waitv(args: [usize; 6]) -> isize {
    let count = match crate::linux_waitv::validate(args) {
        Ok(count) => count,
        Err(e) => return e,
    };
    let deadline = if args[3] == 0 {
        manager::SleepDeadline::counter(usize::MAX)
    } else {
        let timeout = if args[4] as u32 == 0 {
            Timeout::AbsoluteRealtime
        } else {
            Timeout::AbsoluteMonotonic
        };
        match timeout.deadline(args[3]) {
            Ok(end) => end,
            Err(e) => return e,
        }
    };
    let token = crate::task::current_user_token();
    let keys = crate::linux_waitv::collect(
        args[0],
        count,
        |addr, buf| crate::mm::copy_from_user(token, addr as *const u8, buf).ok_or(-14isize),
        |addr, private| {
            let (key, ptr) = word(addr, private)?;
            // SAFETY: word validated alignment and read access. This hart cannot
            // switch into userspace while installing the vector.
            Ok((key, unsafe { ptr.read_volatile() }))
        },
    );
    match keys {
        Ok(keys) => park(TaskStatus::WaitingForVector(keys), deadline, false),
        Err(e) => e,
    }
}

fn park(wait: TaskStatus, deadline: manager::SleepDeadline, restart: bool) -> isize {
    if deadline.expired() {
        return -110;
    }
    let interrupted = if restart { signals::ERESTARTSYS } else { -4 }; // EINTR
    if signals::current_has_deliverable() {
        return interrupted;
    }
    let task = take_current_task().expect("park futex waiter");
    let mut inner = task.inner_exclusive_access();
    inner.futex_woken = None;
    inner.task_status = wait;
    let context: *mut TaskContext = &mut inner.task_cx;
    drop(inner);
    manager::park_until(deadline, task);
    // SAFETY: the scheduler owns the saved stack until resumption or group exit.
    unsafe { schedule(context) };
    let task = current_task().expect("resumed futex waiter");
    let inner = task.inner_exclusive_access();
    if let Some(index) = inner.futex_woken {
        isize::from(index)
    } else if signals::has_deliverable(&inner) {
        interrupted
    } else if deadline.expired() {
        -110 // ETIMEDOUT
    } else {
        // A signal can become ignored between wakeup and dispatch. Userspace
        // rechecks its futex word after a spurious wake, as on Linux.
        0
    }
}
