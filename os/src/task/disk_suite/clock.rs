// SPDX-License-Identifier: GPL-3.0-only
//! RV disk-suite clocks and interruptible, tick-rounded Linux sleeps.

use super::super::manager::{self, SleepDeadline};
use super::{RUN, current_task, signals};
use crate::{disk, linux_sleep, timer};
use core::time::Duration;

const REALTIME: i32 = 0;
const MONOTONIC: i32 = 1;
const PROCESS_CPU: i32 = 2;
const THREAD_CPU: i32 = 3;
const MONOTONIC_RAW: i32 = 4;
const REALTIME_COARSE: i32 = 5;
const MONOTONIC_COARSE: i32 = 6;
const BOOTTIME: i32 = 7;
const REALTIME_ALARM: i32 = 8;
const BOOTTIME_ALARM: i32 = 9;
const TAI: i32 = 11;
const TIMER_ABSTIME: usize = 1;
const NS_PER_S: u64 = 1_000_000_000;

// Round both coarse clocks down to the most recent scheduler-tick boundary.
const COARSE_NS: u32 = (NS_PER_S / timer::TICKS_PER_SEC as u64) as u32;

fn coarse(value: Duration) -> Duration {
    Duration::new(
        value.as_secs(),
        value.subsec_nanos() / COARSE_NS * COARSE_NS,
    )
}

fn tick_time(ticks: usize, hz: u64) -> Duration {
    let ticks = ticks as u64;
    let nanos = (u128::from(ticks % hz) * u128::from(NS_PER_S) / u128::from(hz)) as u32;
    Duration::new(ticks / hz, nanos)
}

pub(crate) fn set(clock: i32, addr: usize) -> isize {
    let task = current_task().expect("clock_settime from a running task");
    let allowed = task
        .credentials
        .exclusive_access()
        .capable(crate::linux_credentials::CAP_SYS_TIME);
    let result = crate::linux_realtime::set(
        clock,
        addr,
        allowed,
        timer::get_time() as u64,
        timer::frequency() as u64,
        || Some(timer::rtc_ns()),
        disk::load_user_bytes,
    );
    if result == 0 {
        manager::rearm_realtime();
        super::itimer::rearm_posix();
    }
    result
}

pub(crate) fn discipline(id: usize, args: [usize; 6]) -> isize {
    let (clock, addr) = if id == 171 {
        (REALTIME, args[0])
    } else {
        (args[0] as i32, args[1])
    };
    let allowed = current_task()
        .expect("clock adjustment from a running task")
        .credentials
        .exclusive_access()
        .capable(crate::linux_credentials::CAP_SYS_TIME);
    let result = crate::linux_realtime::discipline(
        clock,
        addr,
        allowed,
        || Some(timer::rtc_ns()),
        disk::load_user_bytes,
        |p, b| {
            crate::mm::copy_to_user(crate::task::current_user_token(), p as *mut u8, b).ok_or(-14)
        },
    );
    if result >= 0 {
        manager::rearm_realtime();
        super::itimer::rearm_posix();
    }
    result
}

fn timespec(value: Duration) -> [u8; 16] {
    let mut bytes = [0; 16];
    bytes[..8].copy_from_slice(&value.as_secs().to_le_bytes());
    bytes[8..].copy_from_slice(&u64::from(value.subsec_nanos()).to_le_bytes());
    bytes
}

fn write_timespec(address: usize, value: Duration) -> Result<(), isize> {
    let bytes = timespec(value);
    crate::mm::copy_to_user(
        crate::task::current_user_token(),
        address as *mut u8,
        &bytes,
    )
    .ok_or(-14)
}

fn monotonic() -> Duration {
    tick_time(timer::get_time(), timer::frequency() as u64)
}

pub(crate) fn resident_read(clock: i32, address: usize) -> Option<(usize, bool)> {
    if !matches!(clock, MONOTONIC | MONOTONIC_RAW | BOOTTIME) {
        return None;
    }
    let (page, is_exec) = crate::mm::resident_user_slice(
        crate::task::current_user_token(),
        address,
        16,
        crate::mm::UserAccess::Write,
    )?;
    let bytes = timespec(monotonic());
    // SAFETY: one present and user-writable leaf. No dispatch or change
    // of mappings can occur between translation and this unaligned copy.
    unsafe { bytes.as_ptr().copy_to_nonoverlapping(page, bytes.len()) };
    Some((0, is_exec))
}

pub(crate) fn read(clock: i32, resolution: bool, address: usize) -> isize {
    let hz = timer::frequency() as u64;
    let clock = crate::linux_times::read_clock_id(clock);
    let value = match (clock, resolution) {
        (REALTIME | TAI, true) => Duration::from_nanos(1), // Goldfish RTC reports nanoseconds
        (REALTIME_COARSE | MONOTONIC_COARSE, true) => Duration::from_nanos(u64::from(COARSE_NS)),
        (REALTIME_COARSE, false) => coarse(Duration::from_nanos(timer::realtime_ns())),
        (MONOTONIC_COARSE, false) => coarse(tick_time(timer::get_time(), hz)),
        (REALTIME, false) => Duration::from_nanos(timer::realtime_ns()),
        (TAI, false) => Duration::from_nanos(crate::linux_realtime::tai(timer::realtime_ns())),
        (PROCESS_CPU | THREAD_CPU | MONOTONIC | MONOTONIC_RAW | BOOTTIME, true) => {
            Duration::from_nanos(NS_PER_S.div_ceil(hz))
        }
        (PROCESS_CPU | THREAD_CPU, false) => tick_time(
            super::usage::cpu_clock_ticks(clock == THREAD_CPU) as usize,
            hz,
        ),
        // Scheduler clocks are independent of guest wall-time adjustments.
        (MONOTONIC | MONOTONIC_RAW | BOOTTIME, false) => monotonic(),
        _ => return -22,
    };
    if resolution && address == 0 {
        return 0; // clock_getres permits a null output.
    }
    write_timespec(address, value).map_or_else(|errno| errno, |()| 0)
}

/// Convert a 64-bit userspace timespec to the RV scheduler's monotonic ticks.
pub(super) enum Timeout {
    Relative,
    AbsoluteMonotonic,
    AbsoluteRealtime,
    AbsoluteTai,
}

impl Timeout {
    pub(super) fn deadline(self, request: usize) -> Result<SleepDeadline, isize> {
        let value = linux_sleep::read_timespec(request, disk::load_user_bytes)?;
        if matches!(self, Self::AbsoluteRealtime | Self::AbsoluteTai) {
            let ns = u64::try_from(value.as_nanos()).unwrap_or(u64::MAX);
            return Ok(SleepDeadline::wall(if matches!(self, Self::AbsoluteTai) {
                linux_sleep::WallTarget::Tai(ns)
            } else {
                linux_sleep::WallTarget::Realtime(ns)
            }));
        }
        let ticks = linux_sleep::ticks(value, timer::frequency() as u64)? as usize;
        Ok(SleepDeadline::counter(match self {
            Self::AbsoluteMonotonic => ticks,
            _ => timer::get_time().saturating_add(ticks),
        }))
    }
}

pub(crate) fn sleep(clock: i32, flags: usize, request: usize, remaining: usize) -> isize {
    match clock {
        REALTIME | MONOTONIC | BOOTTIME | TAI => {}
        REALTIME_ALARM | BOOTTIME_ALARM => {
            if flags as u32 & !1 != 0 {
                return -22;
            }
            if !current_task()
                .unwrap()
                .credentials
                .exclusive_access()
                .capable(crate::linux_credentials::CAP_WAKE_ALARM)
            {
                return -1;
            }
        }
        MONOTONIC_RAW | PROCESS_CPU | THREAD_CPU | REALTIME_COARSE | MONOTONIC_COARSE => {
            return -95;
        } // no timers on these clocks
        _ => return -22,
    }
    let absolute = flags & TIMER_ABSTIME != 0;
    // charge_user_until recorded this ecall's entry, before copying the
    // timespec. Do not restart a relative wait after argument validation.
    let start = current_task()
        .unwrap()
        .inner_exclusive_access()
        .cpu_interval_start as usize;
    let hz = timer::frequency() as u64;
    let end = if !absolute {
        linux_sleep::deadline(request, start as u64, hz, disk::load_user_bytes)
            .map(|ticks| SleepDeadline::counter(ticks as usize))
    } else if clock == TAI {
        Timeout::AbsoluteTai.deadline(request)
    } else if matches!(clock, REALTIME | REALTIME_ALARM) {
        Timeout::AbsoluteRealtime.deadline(request)
    } else {
        Timeout::AbsoluteMonotonic.deadline(request)
    };
    let mut deadline = match end {
        Ok(end) => end,
        Err(errno) => return errno,
    };
    if !absolute {
        deadline.relative_start = start;
    }
    let woke = loop {
        let now = timer::get_time();
        deadline.refresh(now);
        if now >= deadline.ticks {
            break now;
        }
        if signals::current_has_deliverable() {
            if !absolute
                && remaining != 0
                && let Err(errno) = write_timespec(remaining, tick_time(deadline.ticks - now, hz))
            {
                return errno;
            }
            return -4; // EINTR; Linux never automatically restarts nanosleep.
        }
        if absolute
            && matches!(clock, MONOTONIC | BOOTTIME)
            && manager::idle_on_stack(deadline.ticks)
        {
            break timer::get_time();
        }
        crate::task::sleep_until_deadline(deadline);
    };
    let pid = current_task().expect("resumed suite process").getpid();
    RUN.exclusive_access().last_sleep = Some((pid, start, deadline.ticks, woke));
    0
}
