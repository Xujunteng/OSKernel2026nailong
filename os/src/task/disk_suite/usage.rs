// SPDX-License-Identifier: GPL-3.0-only
//! RV64 CPU usage for times(2) and getrusage(2). Sample before copyout;
//! the current thread's active kernel interval has not yet been closed.
use super::{RUN, TaskControlBlock, current_task, timer};
use crate::linux_times::CpuTimes;
use crate::mm::copy_to_user;

fn process_usage(task: &TaskControlBlock) -> CpuTimes {
    let run = RUN.exclusive_access();
    let group = task.tgid();
    let mut total = run
        .leader(group)
        .inner_exclusive_access()
        .cpu_times_with_retired_workers();
    for worker in run
        .tasks()
        .filter(|t| t.tgid() == group && t.getpid() != group)
    {
        let worker = worker.inner_exclusive_access();
        if !worker.is_zombie() {
            total.add_user(worker.cpu_times.user);
            total.add_system(worker.cpu_times.system);
        }
    }
    total
}

pub(crate) fn times(address: usize) -> isize {
    let task = current_task().unwrap();
    let now = timer::get_time() as u64;
    let mut inner = task.inner_exclusive_access();
    inner.charge_kernel_until(now);
    let token = inner.get_user_token();
    drop(inner);
    crate::linux_times::times(
        address,
        process_usage(&task),
        now,
        timer::frequency() as u64,
        |ptr, bytes| copy_to_user(token, ptr as *mut u8, bytes).ok_or(-14),
    )
}

pub(crate) fn getrusage(who: i32, address: usize) -> isize {
    let task = current_task().unwrap();
    let mut inner = task.inner_exclusive_access();
    inner.charge_kernel_until(timer::get_time() as u64);
    let token = inner.get_user_token();
    let current = inner.cpu_times;
    drop(inner);
    let (user, system) = match who {
        0 => {
            let group = process_usage(&task);
            (group.user, group.system)
        }
        1 => (current.user, current.system),
        -1 => {
            // Only wait4 on a zombie transfers its usage to the parent group.
            let reaped = RUN
                .exclusive_access()
                .leader(task.tgid())
                .inner_exclusive_access()
                .cpu_times;
            (reaped.children_user, reaped.children_system)
        }
        _ => return -22,
    };
    // Two 64-bit timevals followed by 14 long counters. This kernel currently
    // maintains CPU accounting only; the non-CPU fields are returned zero.
    let mut bytes = [0u8; 144];
    let hz = timer::frequency() as u64;
    for (tv, ticks) in bytes[..32]
        .as_chunks_mut::<16>()
        .0
        .iter_mut()
        .zip([user, system])
    {
        let micros = (u128::from(ticks % hz) * 1_000_000 / u128::from(hz)) as u64;
        tv[..8].copy_from_slice(&(ticks / hz).to_ne_bytes());
        tv[8..].copy_from_slice(&micros.to_ne_bytes());
    }
    copy_to_user(token, address as *mut u8, &bytes).map_or(-14, |()| 0)
}
