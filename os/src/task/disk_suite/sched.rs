// SPDX-License-Identifier: GPL-3.0-only
//! Linux task scheduling ABI for the boot hart. The run queue enforces FIFO
//! priorities; there is a single possible affinity after intersection with
//! the online CPU set. Ordinary time slices do not currently weight nice.
use super::{RUN, TaskControlBlock, current_task};
use crate::linux_priority::{Request, child_nice};
use crate::mm::{copy_from_user, copy_to_user};
use crate::task::{current_user_token, manager};
use alloc::sync::Arc;

const OTHER: i32 = 0;
const FIFO: i32 = 1;
const RESET_ON_FORK: i32 = 0x4000_0000;

#[derive(Clone, Copy, Default)]
pub(crate) struct Scheduling {
    /// Zero for time-sharing, 1..=99 for real-time FIFO.
    pub(crate) priority: i32,
    pub(crate) nice: i8,
    reset_on_fork: bool,
}

impl Scheduling {
    pub(crate) fn child(self) -> Self {
        Self {
            nice: child_nice(self.nice, self.priority != 0, self.reset_on_fork),
            priority: if self.reset_on_fork { 0 } else { self.priority },
            reset_on_fork: false,
        }
    }

    fn policy(self) -> i32 {
        let policy = if self.priority == 0 { OTHER } else { FIFO };
        if self.reset_on_fork {
            policy | RESET_ON_FORK
        } else {
            policy
        }
    }
}

fn priority_call(id: usize, args: [usize; 6]) -> Result<isize, isize> {
    let caller = current_task().expect("running thread");
    let cred = *caller.credentials.exclusive_access();
    let mut request = Request::new(id, args, caller.getpid(), caller.membership.pgid(), &cred)?;
    let mut run = RUN.exclusive_access();
    let pid = run.pid.0;
    request.visit_supervisor(pid, &mut run.supervisor_nice);
    for task in run.visible_tasks() {
        request.visit(
            task.getpid(),
            task.membership.pgid(),
            &task.credentials.exclusive_access(),
            task.resource_limits.nice_soft(),
            &mut task.inner_exclusive_access().scheduling.nice,
        );
    }
    request.finish()
}

fn target(tid: i32) -> Result<Arc<TaskControlBlock>, isize> {
    if tid == 0 {
        return Ok(current_task().unwrap());
    }
    RUN.exclusive_access()
        .tasks()
        .find(|t| t.getpid() == tid as usize)
        .cloned()
        .ok_or(-3)
}

// Copy only the kernel's cpumask on set and return the copied byte count
// on get. sched_getaffinity writes one unsigned long even for a larger set.
fn affinity(id: usize, tid: i32, length: u32, address: usize) -> Result<isize, isize> {
    const WORD: usize = size_of::<usize>();
    let size = length as usize;
    let token = current_user_token();
    if id == 123 {
        if size == 0 || !size.is_multiple_of(WORD) {
            return Err(-22);
        }
        target(tid)?;
        copy_to_user(token, address as *mut u8, &1usize.to_ne_bytes()).ok_or(-14isize)?;
        return Ok(WORD as isize);
    }
    let mut mask = [0u8; WORD];
    let count = size.min(WORD);
    if count != 0 {
        copy_from_user(token, address as *const u8, &mut mask[..count]).ok_or(-14isize)?;
    }
    target(tid)?;
    if mask[0] & 1 == 0 {
        return Err(-22);
    }
    Ok(0)
}

fn schedule_call(id: usize, [first, second, third, ..]: [usize; 6]) -> Result<isize, isize> {
    let first = first as i32;
    if id == 122 || id == 123 {
        return affinity(id, first, second as u32, third);
    }
    if id == 125 || id == 126 {
        return match first {
            FIFO | 2 => Ok(if id == 125 { 99 } else { 1 }),
            OTHER | 3 | 5 | 6 => Ok(0),
            _ => Err(-22),
        };
    }
    if first < 0 {
        return Err(-22);
    }
    let task = target(first)?;
    let old = task.inner_exclusive_access().scheduling;
    let token = current_user_token();
    if id == 120 {
        return Ok(old.policy() as isize);
    }
    if id == 121 {
        if second == 0 {
            return Err(-22);
        }
        copy_to_user(token, second as *mut u8, &old.priority.to_ne_bytes()).ok_or(-14isize)?;
        return Ok(0);
    }
    let (policy, param) = if id == 119 {
        (second as i32, third)
    } else {
        (old.policy(), second)
    };
    if policy < 0 || param == 0 {
        return Err(-22);
    }
    let mut bytes = [0; 4];
    copy_from_user(token, param as *const u8, &mut bytes).ok_or(-14isize)?;
    let priority = i32::from_ne_bytes(bytes);
    match policy & !RESET_ON_FORK {
        OTHER if priority == 0 => (),
        FIFO if (1..=99).contains(&priority) => (),
        // RR, BATCH, IDLE and DEADLINE require different dispatch rules.
        2 | 3 | 5 | 6 => return Err(-95),
        _ => return Err(-22),
    }
    task.inner_exclusive_access().scheduling = Scheduling {
        priority,
        reset_on_fork: policy & RESET_ON_FORK != 0,
        nice: old.nice,
    };
    if old.priority != priority {
        manager::reprioritize(&task, old.priority, priority);
        // A current or sleeping FIFO peer may now have a different rank.
        if let Some(wake) = manager::next_deadline() {
            crate::sbi::set_timer_earlier(wake);
        }
    }
    Ok(0)
}

pub(crate) fn syscall(id: usize, args: [usize; 6]) -> isize {
    match id {
        140 | 141 => priority_call(id, args),
        _ => schedule_call(id, args),
    }
    .unwrap_or_else(|errno| errno)
}
