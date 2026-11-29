// SPDX-License-Identifier: GPL-3.0-only
//! Resource limits for RISC-V disk processes. Threads share all process limits;
//! fork copies them and exec retains them while applying the stack soft limit.
use super::RUN;
use crate::mm::{RV_DISK_STACK_SIZE, copy_to_user};
use crate::sync::UPSafeCell;
use crate::task::{current_task, current_user_token};
use alloc::sync::Arc;

const RLIMIT_STACK: u32 = 3;
const RLIMIT_NOFILE: u32 = 7;
const RLIM_NLIMITS: u32 = 16;

#[derive(Clone, Copy)]
struct Limit {
    soft: usize,
    hard: usize,
}

impl Limit {
    fn read(address: usize) -> Result<Self, isize> {
        let mut bytes = [0; 16];
        crate::disk::load_user_bytes(address, &mut bytes)?;
        Ok(Self {
            soft: usize::from_le_bytes(bytes[..8].try_into().unwrap()),
            hard: usize::from_le_bytes(bytes[8..].try_into().unwrap()),
        })
    }

    fn write(self, address: usize) -> Result<(), isize> {
        let mut bytes = [0; 16];
        bytes[..8].copy_from_slice(&self.soft.to_le_bytes());
        bytes[8..].copy_from_slice(&self.hard.to_le_bytes());
        copy_to_user(current_user_token(), address as *mut u8, &bytes).ok_or(-14)
    }
}

#[derive(Clone, Copy)]
struct Limits {
    stack: Limit,
    nofile: Limit,
}

pub(crate) struct ProcessLimits(Arc<UPSafeCell<Limits>>);

impl Default for ProcessLimits {
    fn default() -> Self {
        Self::new(Limits {
            stack: Limit {
                soft: RV_DISK_STACK_SIZE,
                hard: RV_DISK_STACK_SIZE,
            },
            // Match the current descriptor table capacity. No process in the
            // disk suite holds CAP_SYS_RESOURCE to raise this hard ceiling.
            nofile: Limit {
                soft: crate::disk::MAX_FDS,
                hard: crate::disk::MAX_FDS,
            },
        })
    }
}

impl ProcessLimits {
    fn new(value: Limits) -> Self {
        // SAFETY: one hart, no scheduling or user-memory copies during a borrow.
        Self(Arc::new(unsafe { UPSafeCell::new(value) }))
    }

    pub(crate) fn child(&self, thread: bool) -> Self {
        if thread {
            Self(self.0.clone())
        } else {
            Self::new(*self.0.exclusive_access())
        }
    }
}

pub(crate) fn stack_soft_limit() -> usize {
    current_task()
        .expect("stack limit of a running process")
        .resource_limits
        .0
        .exclusive_access()
        .stack
        .soft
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

pub(crate) fn syscall(id: usize, [a, b, c, d, ..]: [usize; 6]) -> isize {
    let (pid, resource, new, old) = match id {
        163 => (0, a, 0, b),           // getrlimit validates resource before output
        164 if b != 0 => (0, a, b, 0), // setrlimit
        164 => return -14,
        261 => (a as i32, b, c, d), // prlimit64; either pointer may be NULL
        _ => unreachable!(),
    };
    match prlimit(id, pid, resource as u32, new, old) {
        Ok(()) => 0,
        Err(error) => error,
    }
}

fn prlimit(id: usize, pid: i32, resource: u32, new: usize, old: usize) -> Result<(), isize> {
    // Snapshot input before copying output; the pointers may alias.
    let change = (new != 0).then(|| Limit::read(new)).transpose()?;
    let task = if pid == 0 {
        current_task().expect("resource limit from a running process")
    } else {
        // All user tasks in this isolated suite share credentials. The boot
        // supervisor is outside that namespace and has no user limits.
        RUN.exclusive_access()
            .tasks()
            .find(|t| t.getpid() == pid as usize)
            .cloned()
            .ok_or(-3isize)?
    };
    if resource >= RLIM_NLIMITS {
        return Err(-22);
    }
    if !matches!(resource, RLIMIT_STACK | RLIMIT_NOFILE) {
        super::missing_syscall(id);
        return Err(-38);
    }
    let prior = {
        let mut limits = task.resource_limits.0.exclusive_access();
        let limit = match resource {
            RLIMIT_STACK => &mut limits.stack,
            RLIMIT_NOFILE => &mut limits.nofile,
            _ => unreachable!(),
        };
        let prior = *limit;
        if let Some(next) = change {
            if next.soft > next.hard {
                return Err(-22);
            }
            // No disk task holds CAP_SYS_RESOURCE. Once lowered, a hard
            // limit cannot be raised, including by an inherited child.
            if next.hard > prior.hard {
                return Err(-1);
            }
            *limit = next;
        }
        prior
    };
    // Linux installs a valid new limit even if writing old_limit then faults.
    if old != 0 || id == 163 {
        prior.write(old)?;
    }
    Ok(())
}
