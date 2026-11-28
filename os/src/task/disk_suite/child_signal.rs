// SPDX-License-Identifier: GPL-3.0-only
//! Synchronous SIGCHLD notification for the single-hart Linux disk profile.
use crate::disk::load_user_bytes;
use crate::linux_times::{CpuTimes, clock_ticks};
use crate::mm::copy_to_user;
use crate::task::task::TaskControlBlockInner;
use crate::task::{TaskContext, TaskStatus, current_task, manager, schedule, take_current_task};
use crate::timer;

pub(super) const SIGCHLD: usize = 17;
const CHILD_BIT: u64 = 1 << (SIGCHLD - 1);
const UNMASKABLE: u64 = (1 << (9 - 1)) | (1 << (19 - 1)); // SIGKILL and SIGSTOP
const SIGSET_SIZE: usize = size_of::<u64>();

#[derive(Default)]
pub(crate) struct ChildSignals {
    blocked: u64,
    pending: Option<ChildExit>,
}

impl ChildSignals {
    /// A fork inherits the blocked mask, but starts with no pending signals.
    pub(crate) fn fork(&self) -> Self {
        Self {
            blocked: self.blocked,
            pending: None,
        }
    }
}

struct ChildExit {
    pid: i32,
    status: i32,
    user: u64,
    system: u64,
}

impl ChildExit {
    fn siginfo(&self) -> [u8; 128] {
        // RV64 Linux siginfo_t: three ints, alignment padding, then the union.
        // si_uid is zero for the suite's root user. si_status is unencoded.
        let mut bytes = [0; 128];
        bytes[0..4].copy_from_slice(&(SIGCHLD as i32).to_le_bytes());
        bytes[8..12].copy_from_slice(&1i32.to_le_bytes()); // CLD_EXITED
        bytes[16..20].copy_from_slice(&self.pid.to_le_bytes());
        bytes[24..28].copy_from_slice(&self.status.to_le_bytes());
        bytes[32..40].copy_from_slice(&self.user.to_le_bytes());
        bytes[40..48].copy_from_slice(&self.system.to_le_bytes());
        bytes
    }
}

/// Called after the child's zombie status is visible. Standard signals coalesce,
/// independently of wait4, which can still reap every child.
pub(super) fn notify_exit(
    parent: &mut TaskControlBlockInner,
    pid: usize,
    code: i32,
    times: CpuTimes,
) -> bool {
    let waiting =
        matches!(parent.task_status, TaskStatus::WaitingForSignal(set) if set & CHILD_BIT != 0);
    if waiting || parent.child_signals.blocked & CHILD_BIT != 0 {
        parent.child_signals.pending.get_or_insert_with(|| {
            let hz = timer::frequency() as u64;
            ChildExit {
                pid: pid as i32,
                status: code,
                user: clock_ticks(times.user, hz),
                system: clock_ticks(times.system, hz),
            }
        });
    }
    waiting
}

fn read_set(address: usize) -> Result<u64, isize> {
    let mut bytes = [0; SIGSET_SIZE];
    load_user_bytes(address, &mut bytes)?;
    Ok(u64::from_le_bytes(bytes) & !UNMASKABLE)
}

pub(crate) fn sigprocmask([how, set, old, size, ..]: [usize; 6]) -> isize {
    if size != SIGSET_SIZE {
        return -22;
    }
    // Load user input first: musl may use the same buffer for set and old.
    let change = if set == 0 {
        None
    } else {
        match read_set(set) {
            Ok(mask) => Some(mask),
            Err(error) => return error,
        }
    };
    let task = current_task().expect("sigprocmask from a running task");
    let mut task = task.inner_exclusive_access();
    let prev = task.child_signals.blocked;
    let next = match (change, how as u32) {
        (None, _) => prev,
        (Some(mask), 0) => prev | mask,
        (Some(mask), 1) => prev & !mask,
        (Some(mask), 2) => mask,
        _ => return -22,
    };
    if old != 0
        && copy_to_user(task.get_user_token(), old as *mut u8, &prev.to_le_bytes()).is_none()
    {
        return -14;
    }
    task.child_signals.blocked = next;
    // The default disposition ignores an unblocked, unwaited-for SIGCHLD.
    if next & CHILD_BIT == 0 {
        task.child_signals.pending = None;
    }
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
            if set & CHILD_BIT != 0
                && let Some(child) = inner.child_signals.pending.take()
            {
                if info != 0
                    && copy_to_user(inner.get_user_token(), info as *mut u8, &child.siginfo())
                        .is_none()
                {
                    return -14;
                }
                return SIGCHLD as isize;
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
