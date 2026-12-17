// SPDX-License-Identifier: GPL-3.0-only
//! Linux ITIMER_REAL: one monotonic interval timer per process, shared by its threads.
use super::{current_task, signals};
use crate::linux_posix_timers::{Caller, Clock, Timers, ns};
use crate::{disk, mm::copy_to_user, sync::UPSafeCell, timer};
use alloc::vec::Vec;

// SAFETY: the boot hart releases this borrow before posting signals.
static POSIX: UPSafeCell<Timers> = unsafe { UPSafeCell::new(Timers::new()) };

fn sample(clock: Clock) -> Option<u64> {
    let ticks = match clock {
        Clock::Wall => return Some(timer::realtime_ns()),
        Clock::Tai => return Some(crate::linux_realtime::tai(timer::realtime_ns())),
        Clock::Mono => timer::get_time() as u64,
        Clock::Process(group) => {
            let run = super::RUN.exclusive_access();
            let leader = run.tasks().find(|t| t.getpid() == group)?;
            let time = super::usage::process_usage(&run, leader).0;
            time.user.saturating_add(time.system)
        }
        Clock::Thread(group, tid) => {
            let run = super::RUN.exclusive_access();
            let task = run
                .tasks()
                .find(|t| t.tgid() == group && t.getpid() == tid)?;
            let time = task.inner_exclusive_access().cpu_times;
            time.user.saturating_add(time.system)
        }
    };
    Some(ns(ticks, timer::frequency() as u64))
}

fn next_posix() -> Option<usize> {
    let timers = POSIX.exclusive_access();
    if timers.len() == 0 {
        return None;
    }
    timers
        .next(
            timer::get_time() as u64,
            timer::frequency() as u64,
            sample,
            crate::linux_realtime::counter_delay,
        )
        .map(|t| t as usize)
}

pub(super) fn exit_thread(group: usize, tid: usize) {
    POSIX.exclusive_access().exit_thread(group, tid);
}

pub(super) fn discard_posix(group: usize) {
    POSIX.exclusive_access().remove(group);
}

pub(super) fn posix_consumed(group: usize, signal: usize) {
    POSIX.exclusive_access().consumed(group, signal);
    // Dispatch skips already pending alarms. An otherwise lone thread can
    // run without a time slice after dequeuing the periodic notification.
    rearm_posix();
}

pub(super) fn rearm_posix() {
    if let Some(when) = next_posix() {
        crate::sbi::set_timer_earlier(when);
    }
}

pub(crate) fn posix_syscall(id: usize, args: [usize; 6]) -> isize {
    let task = current_task().expect("timer syscall from a running task");
    task.inner_exclusive_access()
        .charge_kernel_until(timer::get_time() as u64);
    let wake_alarm = task
        .credentials
        .exclusive_access()
        .capable(crate::linux_credentials::CAP_WAKE_ALARM);
    let result = POSIX.exclusive_access().syscall(
        id,
        args,
        Caller {
            group: task.tgid(),
            tid: task.getpid(),
            wake_alarm,
        },
        sample,
        disk::load_user_bytes,
        |addr, bytes| {
            copy_to_user(crate::task::current_user_token(), addr as *mut u8, bytes).ok_or(-14)
        },
    );
    rearm_posix();
    result.unwrap_or_else(|e| e)
}

fn poll_posix() {
    let count = POSIX.exclusive_access().len();
    for index in 0..count {
        let notice = POSIX.exclusive_access().poll(index, sample);
        if let Some(n) = notice
            && !signals::raise_posix(n)
        {
            posix_consumed(n.group, n.signal);
        }
    }
}

#[derive(Clone, Copy)]
struct Timer {
    tgid: usize,
    deadline: usize,
    interval: usize,
    awaiting_signal: bool,
}

// SAFETY: all timer mutations run on the boot hart; no borrow crosses a context switch.
static TIMERS: UPSafeCell<Vec<Timer>> = unsafe { UPSafeCell::new(Vec::new()) };

#[cfg(feature = "ltp-target-timeout")]
// SAFETY: Like TIMERS, only the boot hart accesses this state. Release the
// borrow before delivering signals since the wake path also queries timers.
static TARGETS: UPSafeCell<crate::suite::TargetBudget> =
    unsafe { UPSafeCell::new(crate::suite::TargetBudget::new()) };

#[cfg(feature = "ltp-target-timeout")]
pub(super) fn start_targets(shell: usize, seconds: u64) {
    TARGETS
        .exclusive_access()
        .start(shell, timer::frequency() as u64, seconds);
}

#[cfg(feature = "ltp-target-timeout")]
pub(super) fn fork_target(parent: usize, child: &super::TaskControlBlock) {
    #[cfg(feature = "ltp-job-groups")]
    if TARGETS.exclusive_access().starts_job(parent) {
        child.membership.lead_group(child.pid.clone());
    }
    TARGETS.exclusive_access().fork_with_signals(
        parent,
        child.tgid(),
        timer::get_time() as u64,
        child.inner_exclusive_access().signals.catches_user_signal(),
    );
}

#[cfg(feature = "ltp-target-timeout")]
pub(super) fn target_exec(pid: usize, image: u64, script: bool) {
    if let Some(deadline) = TARGETS.exclusive_access().exec(pid, image, script) {
        crate::sbi::set_timer_earlier(deadline as usize);
    }
}

#[cfg(feature = "ltp-target-timeout")]
pub(super) fn account_idle(start: usize, deadline: usize) {
    let end = timer::get_time().min(deadline);
    if end > start
        && let Some((tgid, handler)) = crate::task::manager::timed_sleeper(deadline)
    {
        let mut budget = TARGETS.exclusive_access();
        if TIMERS.exclusive_access().is_empty() && POSIX.exclusive_access().len() == 0 {
            budget.observe_idle(tgid, start as u64, end as u64, handler);
        }
        budget.account_idle(tgid, start as u64, end as u64);
    }
}

#[cfg(feature = "ltp-target-timeout")]
pub(super) fn check_unarmed_wait() {
    TARGETS.exclusive_access().idle();
    if TIMERS.exclusive_access().is_empty()
        && next_posix().is_none()
        && let Some((pid, _)) = crate::task::manager::timed_sleeper(usize::MAX)
    {
        TARGETS
            .exclusive_access()
            .unarmed_wait(pid, timer::get_time() as u64);
    }
}

pub(crate) fn next() -> Option<usize> {
    let alarms = TIMERS.exclusive_access();
    let deadlines = alarms
        .iter()
        .filter(|t| !t.awaiting_signal)
        .map(|t| t.deadline);
    #[cfg(feature = "ltp-target-timeout")]
    let deadlines = deadlines.chain(TARGETS.exclusive_access().next().map(|d| d as usize));
    deadlines.chain(next_posix()).min()
}

pub(crate) fn cancel(tgid: usize) {
    discard_posix(tgid);
    #[cfg(feature = "ltp-target-timeout")]
    TARGETS.exclusive_access().exit(tgid);
    TIMERS.exclusive_access().retain(|t| t.tgid != tgid);
}

pub(crate) fn clear() {
    *POSIX.exclusive_access() = Timers::new();
    TIMERS.exclusive_access().clear();
    #[cfg(feature = "ltp-target-timeout")]
    TARGETS.exclusive_access().start(0, 0, 0);
}

fn advance(t: &mut Timer, now: usize) {
    // Keep the initial phase. Standard SIGALRM coalesces across missed periods.
    let periods = (now.saturating_sub(t.deadline) / t.interval).saturating_add(1);
    t.deadline = t
        .deadline
        .saturating_add(periods.saturating_mul(t.interval));
    t.awaiting_signal = false;
}

pub(super) fn consumed(tgid: usize) {
    if let Some(t) = TIMERS
        .exclusive_access()
        .iter_mut()
        .find(|t| t.tgid == tgid && t.awaiting_signal)
    {
        advance(t, timer::get_time());
        crate::sbi::set_timer_earlier(t.deadline);
    }
}

pub(crate) fn expire() {
    poll_posix();
    let now = timer::get_time();
    #[cfg(feature = "ltp-target-timeout")]
    loop {
        let target = TARGETS
            .exclusive_access()
            .expire_with_sleep(now as u64, crate::task::manager::relative_sleep);
        let Some(pid) = target else {
            break;
        };
        signals::kill_target(pid);
    }
    loop {
        let mut timers = TIMERS.exclusive_access();
        let Some(index) = timers
            .iter()
            .position(|t| !t.awaiting_signal && t.deadline <= now)
        else {
            return;
        };
        let tgid = timers[index].tgid;
        if timers[index].interval == 0 {
            timers.swap_remove(index);
        } else {
            // Rearm a periodic timer when the process consumes the signal, so
            // a blocked signal cannot drive repeated hardware interrupts.
            timers[index].awaiting_signal = true;
        }
        drop(timers);
        if !signals::raise_alarm(tgid) {
            consumed(tgid);
        }
    }
}

fn read_timer(address: usize, hz: usize) -> Result<(usize, usize), isize> {
    if address == 0 {
        return Ok((0, 0));
    } // Linux treats setitimer(NULL) as a disarm.
    let mut wire = [0u8; 32];
    disk::load_user_bytes(address, &mut wire)?;
    let mut ticks = [0; 2];
    for (dst, tv) in ticks.iter_mut().zip(wire.as_chunks::<16>().0) {
        let sec = i64::from_ne_bytes(tv[..8].try_into().unwrap());
        let us = i64::from_ne_bytes(tv[8..].try_into().unwrap());
        if sec < 0 || !(0..1_000_000).contains(&us) {
            return Err(-22);
        }
        let value = sec as u128 * hz as u128 + (us as u128 * hz as u128).div_ceil(1_000_000);
        *dst = usize::try_from(value).unwrap_or(usize::MAX);
    }
    Ok((ticks[0], ticks[1]))
}

pub(crate) fn syscall(id: usize, [which, address, old, ..]: [usize; 6]) -> isize {
    match which as i32 {
        0 => (),
        1 | 2 => return -95, // CPU-time interval timers are not implemented.
        _ => return -22,
    }
    let set = id == 103;
    let hz = timer::frequency();
    let new = if set {
        match read_timer(address, hz) {
            Ok(new) => Some(new),
            Err(error) => return error,
        }
    } else {
        None
    };
    let task = current_task().unwrap();
    let tgid = task.tgid();
    let now = timer::get_time();
    let mut timers = TIMERS.exclusive_access();
    let old_timer = timers.iter().position(|t| t.tgid == tgid);
    let out = if set { old } else { address };
    if !set || out != 0 {
        let mut wire = [0u8; 32];
        if let Some(i) = old_timer {
            let t = timers[i];
            let remaining = if t.awaiting_signal {
                0
            } else {
                t.deadline.saturating_sub(now)
            };
            for (tv, ticks) in wire
                .as_chunks_mut::<16>()
                .0
                .iter_mut()
                .zip([t.interval, remaining])
            {
                tv[..8].copy_from_slice(&(ticks / hz).to_ne_bytes());
                let micros = ((ticks % hz) as u128 * 1_000_000 / hz as u128) as u64;
                tv[8..].copy_from_slice(&micros.to_ne_bytes());
            }
        }
        if copy_to_user(
            task.inner_exclusive_access().get_user_token(),
            out as *mut u8,
            &wire,
        )
        .is_none()
        {
            return -14;
        }
    }
    if let Some((interval, value)) = new {
        if let Some(i) = old_timer {
            timers.swap_remove(i);
        }
        if value != 0 {
            if timers.try_reserve(1).is_err() {
                return -12;
            }
            let deadline = now.saturating_add(value);
            timers.push(Timer {
                tgid,
                deadline,
                interval,
                awaiting_signal: false,
            });
            crate::sbi::set_timer_earlier(deadline);
        }
    }
    0
}
