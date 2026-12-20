// SPDX-License-Identifier: GPL-3.0-only
//! Resource limits for RISC-V disk processes. Threads share all process limits;
//! fork copies them and exec retains them while applying the stack soft limit.
use super::RUN;
use crate::mm::{RV_DISK_STACK_SIZE, copy_to_user};
use crate::sync::UPSafeCell;
use crate::task::{current_task, current_user_token};
use alloc::sync::Arc;

use crate::linux_rlimit::Limits;

pub(crate) struct ProcessLimits(Arc<UPSafeCell<Limits>>);

impl Default for ProcessLimits {
    fn default() -> Self {
        // Preserve the existing RV queue capacity as the initial allowance.
        Self::new(Limits::new(
            RV_DISK_STACK_SIZE,
            crate::disk::MAX_FDS,
            256,
            super::process::MAX_CASE_TASKS,
        ))
    }
}

impl ProcessLimits {
    fn new(value: Limits) -> Self {
        // SAFETY: one hart, no scheduling or user-memory copies during a borrow.
        Self(Arc::new(unsafe { UPSafeCell::new(value) }))
    }

    pub(crate) fn fsize_soft(&self) -> usize {
        self.0.exclusive_access().fsize.soft
    }

    pub(super) fn nproc_soft(&self) -> usize {
        self.0.exclusive_access().nproc.soft
    }

    pub(super) fn nice_soft(&self) -> usize {
        self.0.exclusive_access().nice.soft
    }

    pub(super) fn core_soft(&self) -> usize {
        self.0.exclusive_access().core.soft
    }

    pub(super) fn sigpending_soft(&self) -> usize {
        self.0.exclusive_access().sigpending.soft
    }

    pub(crate) fn child(&self, thread: bool) -> Self {
        if thread {
            Self(self.0.clone())
        } else {
            Self::new(*self.0.exclusive_access())
        }
    }
}

#[inline]
pub(crate) fn fsize_soft_limit() -> usize {
    if let Some(cached) = crate::task::cached_fsize_limit() {
        return cached;
    }
    current_task()
        .expect("file size limit of a running process")
        .resource_limits
        .0
        .exclusive_access()
        .fsize
        .soft
}

pub(crate) fn stack_soft_limit() -> usize {
    current_task()
        .expect("stack limit of a running process")
        .resource_limits
        .0
        .exclusive_access()
        .stack
        .soft
        // Clamp before page rounding. RLIM_INFINITY must not overflow or
        // expand a stack through the next fixed mapping at exec.
        .min(RV_DISK_STACK_SIZE)
}

/// Exclusive upper bound on newly allocated fd numbers for the calling process.
/// C's allocation paths should snapshot this before allocating; lowering it
/// does not invalidate descriptors that are already open. A value of zero is
/// valid. Thread callers read the same process-owned state as their leader.
#[allow(dead_code)] // Interface for C's follow-up descriptor allocation checks.
pub(crate) fn nofile_soft_limit() -> usize {
    current_task()
        .expect("file descriptor limit of a running process")
        .resource_limits
        .0
        .exclusive_access()
        .nofile
        .soft
}

pub(crate) fn syscall(id: usize, args: [usize; 6]) -> isize {
    let outcome = crate::linux_rlimit::syscall(
        id,
        args,
        crate::disk::load_user_bytes,
        |addr, bytes| copy_to_user(current_user_token(), addr as *mut u8, bytes).ok_or(-14),
        |pid, resource, change| {
            let task = if pid == 0 {
                current_task().expect("resource limit from a running process")
            } else {
                RUN.exclusive_access()
                    .tasks()
                    .find(|task| task.getpid() == pid as usize)
                    .cloned()
                    .ok_or(-3isize)?
            };
            let caller = current_task().unwrap();
            let cred = *caller.credentials.exclusive_access();
            let privileged = crate::linux_rlimit::authorize(
                &cred,
                &task.credentials.exclusive_access(),
                caller.tgid() == task.tgid(),
            )?;
            let res = task
                .resource_limits
                .0
                .exclusive_access()
                .apply(resource, change, privileged);
            if res.is_ok() && task.tgid() == caller.tgid() {
                crate::task::set_current_fsize_limit(task.resource_limits.fsize_soft());
            }
            res
        },
    );
    if outcome == Err(-38) {
        super::missing_syscall(id);
    }
    outcome.map_or_else(|e| e, |()| 0)
}
