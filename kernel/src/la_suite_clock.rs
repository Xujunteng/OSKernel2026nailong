// SPDX-License-Identifier: GPL-3.0-only
//! Linux clock_nanosleep on the LoongArch suite's one-hart scheduler.
use super::{State, Task, Tasks, User, UserMemory, constant_clock};
use crate::{la::rtc, linux_sleep};
use core::time::Duration;

const REALTIME: i32 = 0;
const MONOTONIC: i32 = 1;
const BOOTTIME: i32 = 7;
const REALTIME_ALARM: i32 = 8;
const BOOTTIME_ALARM: i32 = 9;
const TAI: i32 = 11;
const TIMER_ABSTIME: usize = 1;
const NS: u64 = 1_000_000_000;

/// Wall and counter clocks do not need to commit a CPU accounting slice.
/// Process/thread clocks still require a complete scheduler round trip.
pub(super) fn sample(id: i32, hz: u64) -> Option<u64> {
    match crate::linux_times::read_clock_id(id) {
        0 | 5 => rtc::unix_nanoseconds(),
        TAI => rtc::unix_nanoseconds().map(crate::la_timex::tai),
        1 | 4 | 6 | 7 => {
            Some((u128::from(constant_clock::ticks()) * 1_000_000_000 / u128::from(hz)) as u64)
        }
        _ => None,
    }
}

pub(super) fn timespec(ns: u64) -> [u8; 16] {
    let mut ts = [0; 16];
    ts[..8].copy_from_slice(&(ns / 1_000_000_000).to_le_bytes());
    ts[8..].copy_from_slice(&(ns % 1_000_000_000).to_le_bytes());
    ts
}

// Absolute realtime and TAI waits have a wall-clock target. The cached
// counter value arms the timer, but cannot by itself establish expiration.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Deadline {
    pub(super) ticks: u64,
    wall_ns: Option<linux_sleep::WallTarget>,
}

impl Deadline {
    pub(super) fn counter(ticks: u64) -> Self {
        Self {
            ticks,
            wall_ns: None,
        }
    }

    pub(super) fn wall(target: Duration, hz: u64, tai: bool) -> Result<Self, isize> {
        let wall_ns = u64::try_from(target.as_nanos()).unwrap_or(u64::MAX);
        let wall = rtc::unix_nanoseconds().ok_or(-5isize)?;
        let mut deadline = Self {
            ticks: 0,
            wall_ns: Some(if tai {
                linux_sleep::WallTarget::Tai(wall_ns)
            } else {
                linux_sleep::WallTarget::Realtime(wall_ns)
            }),
        };
        deadline.project(constant_clock::ticks(), wall, hz);
        Ok(deadline)
    }

    fn project(&mut self, now: u64, wall: u64, hz: u64) {
        let delta = self.wall_ns.unwrap().remaining(wall, crate::la_timex::tai);
        let ns = crate::la_timex::counter_delay(delta);
        let ticks = (u128::from(ns) * u128::from(hz)).div_ceil(u128::from(NS));
        self.ticks = now.saturating_add(u64::try_from(ticks).unwrap_or(u64::MAX));
    }

    pub(super) fn expired(&mut self, now: u64, hz: u64) -> bool {
        if self.ticks <= now {
            self.refresh(now, hz);
        }
        self.ticks <= now
    }

    /// 绝对墙钟等待保留原始时刻，调时后需要重新投影到计数器。
    /// 短暂读不到 RTC 时仅安排下一次检查，不能据此宣布睡眠已满。
    pub(super) fn refresh(&mut self, now: u64, hz: u64) {
        if self.wall_ns.is_some() {
            if let Some(wall) = rtc::unix_nanoseconds() {
                self.project(now, wall, hz);
            } else {
                // A transient RTC read failure is not an expiration.
                self.ticks = now.saturating_add((hz / 1000).max(1));
            }
        }
    }
}

impl Tasks<'_> {
    // Called on the single hart before choosing the next runnable task.
    pub(super) fn rearm_realtime(&mut self) {
        let now = constant_clock::ticks();
        for slot in self.used_slots() {
            if let State::ClockSleep { deadline, .. } | State::Futex { deadline, .. } =
                &mut self.slots[slot].state
            {
                deadline.refresh(now, self.timer_hz);
            }
        }
    }
}

impl Task {
    /// Return true if the scheduler must suspend this task. Relative waits
    /// use the constant clock even when the caller selected wall time.
    pub(super) fn clock_nanosleep(&mut self, args: [usize; 6], hz: u64) -> bool {
        let [clock, flags, request, remaining, ..] = args;
        let clock = clock as i32;
        let absolute = flags & TIMER_ABSTIME != 0;
        let start = self.context.trap_ticks();
        let result = (|| {
            match clock {
                REALTIME | MONOTONIC | BOOTTIME | TAI => (),
                REALTIME_ALARM | BOOTTIME_ALARM => {
                    if flags as u32 & !1 != 0 {
                        return Err(-22);
                    }
                    if !self
                        .credentials
                        .capable(crate::linux_credentials::CAP_WAKE_ALARM)
                    {
                        return Err(-1);
                    }
                }
                2..=6 => return Err(-95), // these clocks do not support sleeps here
                _ => return Err(-22),
            }
            if !absolute {
                // Include argument validation in the relative interval. Still
                // compare against the current clock before parking below.
                let end = linux_sleep::deadline(request, start, hz, UserMemory::load)?;
                return Ok((constant_clock::ticks(), Deadline::counter(end)));
            }
            let delay = linux_sleep::read_timespec(request, UserMemory::load)?;
            if matches!(clock, REALTIME | REALTIME_ALARM | TAI) {
                let deadline = Deadline::wall(delay, hz, clock == TAI)?;
                return Ok((constant_clock::ticks(), deadline));
            }
            let ticks = linux_sleep::ticks(delay, hz)?;
            Ok((constant_clock::ticks(), Deadline::counter(ticks)))
        })();
        match result {
            Err(errno) => {
                self.complete_syscall(errno);
                false
            }
            Ok((now, mut deadline)) => {
                self.complete_syscall(0);
                if deadline.expired(now, hz) {
                    return false;
                }
                self.state = State::ClockSleep {
                    #[cfg(feature = "ltp-target-timeout")]
                    relative_start: if absolute { 0 } else { start },
                    deadline,
                    remaining: if absolute { 0 } else { remaining },
                };
                true
            }
        }
    }

    /// Resolve the wait after selecting a caught signal with this task's
    /// user mappings active. A signal may have been withdrawn while queued.
    pub(super) fn interrupt_clock_sleep(&mut self, hz: u64) {
        let State::ClockSleep {
            mut deadline,
            remaining,
            ..
        } = self.state
        else {
            return;
        };
        self.state = State::Ready;
        let now = constant_clock::ticks();
        if deadline.expired(now, hz) {
            return;
        }
        self.context.regs[4] = -4isize as usize; // EINTR, even for SA_RESTART
        if remaining != 0 {
            let ticks = deadline.ticks - now;
            let mut bytes = [0; 16];
            bytes[..8].copy_from_slice(&(ticks / hz).to_le_bytes());
            let fraction = (u128::from(ticks % hz) * u128::from(NS) / u128::from(hz)) as u64;
            bytes[8..].copy_from_slice(&fraction.to_le_bytes());
            if let Err(errno) = UserMemory::store(remaining, &bytes) {
                self.context.regs[4] = errno as usize;
            }
        }
    }
}
