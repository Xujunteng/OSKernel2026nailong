// SPDX-License-Identifier: GPL-3.0-only
//! RV64 CPU usage for times(2) and getrusage(2). Sample before copyout;
//! the current thread's active kernel interval has not yet been closed.
use super::{RUN, Run, TaskControlBlock, current_task, disk, timer};
use crate::linux_times::CpuTimes;
use crate::mm::copy_to_user;
use crate::task::TaskStatus;

pub(super) fn process_usage(run: &Run, leader: &TaskControlBlock) -> (CpuTimes, usize) {
    let inner = leader.inner_exclusive_access();
    let mut total = inner.cpu_times_with_retired_workers();
    // finish_worker charges every retired thread before the leader becomes
    // waitable. SIGCHLD, wait and /proc can use that final sum directly.
    // ExitedThread still has live workers and must take the normal path.
    if inner.is_zombie() {
        return (total, 1);
    }
    drop(inner);
    let group = leader.tgid();
    let mut threads = 1;
    for worker in run
        .tasks()
        .filter(|t| t.tgid() == group && t.getpid() != group)
    {
        let worker = worker.inner_exclusive_access();
        if !worker.is_zombie() {
            threads += 1;
            total.add_user(worker.cpu_times.user);
            total.add_system(worker.cpu_times.system);
        }
    }
    (total, threads)
}

fn current_process_times(task: &TaskControlBlock) -> CpuTimes {
    let run = RUN.exclusive_access();
    process_usage(&run, &run.leader(task.tgid())).0
}

/// Sample at the current kernel interval boundary, as in getrusage.
/// The process clock counts live and retired threads but excludes children.
pub(super) fn cpu_clock_ticks(thread: bool) -> u64 {
    let task = current_task().expect("CPU clock from a suite task");
    let mut inner = task.inner_exclusive_access();
    inner.charge_kernel_until(timer::get_time() as u64);
    let time = if thread {
        inner.cpu_times
    } else {
        drop(inner);
        current_process_times(&task)
    };
    time.user.saturating_add(time.system)
}

/// Publish live group leaders and unreaped exits while the caller is in the kernel.
pub(crate) fn publish_proc_stats(files: &mut disk::FileState) {
    let run = RUN.exclusive_access();
    let supervisor = run.pid.0;
    let hz = timer::frequency() as u64;
    let ticks = |raw| crate::linux_times::clock_ticks(raw, hz);
    files.proc_supervisor(supervisor, ticks(run.started_at));
    files.proc_priority(None, run.supervisor_nice, 0);
    if files.cgroup_memory_active() {
        for leader in run.visible_tasks().filter(|t| t.getpid() == t.tgid()) {
            let (anon, file) = leader.inner_exclusive_access().memory_set.resident_bytes();
            files.cgroup_set_memory(leader.tgid(), anon, file);
        }
    }
    let processes = run
        .visible_tasks()
        .filter(|task| task.getpid() == task.tgid())
        .map(|leader| {
            let (cpu, threads) = process_usage(&run, leader);
            let inner = leader.inner_exclusive_access();
            let state = match inner.task_status {
                _ if !inner.is_zombie() && inner.signals.stopped() => b'T',
                TaskStatus::Ready | TaskStatus::Running => b'R',
                TaskStatus::Sleeping
                | TaskStatus::Blocked
                | TaskStatus::WaitingForChild
                | TaskStatus::WaitingForVfork(_)
                | TaskStatus::WaitingForSignal(_)
                | TaskStatus::WaitingForVector(_)
                | TaskStatus::WaitingForFutex { .. } => b'S',
                TaskStatus::Zombie | TaskStatus::ExitedThread => b'Z',
            };
            let parent = inner.parent.as_ref().and_then(|parent| parent.upgrade());
            disk::ProcStat {
                pid: leader.tgid() as u32,
                ppid: parent.map_or(supervisor, |parent| parent.tgid()) as u32,
                pgid: leader.membership.pgid() as i32,
                sid: leader.membership.sid() as i32,
                state,
                nice: inner.scheduling.nice,
                rt_priority: inner.scheduling.priority as u8,
                threads,
                cpu_ticks: [cpu.user, cpu.system, cpu.children_user, cpu.children_system]
                    .map(ticks),
                start_ticks: ticks(inner.started_at),
                comm: inner.comm,
                dumpable: inner.dumpable,
                credentials: *leader.credentials.exclusive_access(),
            }
        });
    files.publish_proc_stats(processes);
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
        current_process_times(&task),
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
            let group = current_process_times(&task);
            (group.user, group.system)
        }
        1 => (current.user, current.system),
        -1 => {
            // Consuming a child exit transfers its usage to the parent group.
            let reaped = RUN
                .exclusive_access()
                .leader(task.tgid())
                .inner_exclusive_access()
                .cpu_times;
            (reaped.children_user, reaped.children_system)
        }
        _ => return -22,
    };
    let bytes = crate::linux_times::rusage(user, system, timer::frequency() as u64);
    copy_to_user(token, address as *mut u8, &bytes).map_or(-14, |()| 0)
}
