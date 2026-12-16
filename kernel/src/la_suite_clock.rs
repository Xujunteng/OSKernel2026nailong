// SPDX-License-Identifier: GPL-3.0-only
//! Linux clock_nanosleep on the LoongArch suite's one-hart scheduler.
use super::{State, Task, User, UserMemory, constant_clock};
use crate::{la::rtc, linux_sleep};
use core::time::Duration;

const REALTIME: i32 = 0;
const MONOTONIC: i32 = 1;
const BOOTTIME: i32 = 7;
const TIMER_ABSTIME: usize = 1;
const NS: u64 = 1_000_000_000;

/// Wall and counter clocks do not need to commit a CPU accounting slice.
/// Process/thread clocks still require a complete scheduler round trip.
pub(super) fn sample(id: i32, hz: u64) -> Option<u64> {
    match id {
        0 | 5 => rtc::unix_nanoseconds(),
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

impl Task {
    /// Return true if the scheduler must suspend this task. Relative waits
    /// use the constant clock even when the caller selected wall time.
    pub(super) fn clock_nanosleep(&mut self, args: [usize; 6], hz: u64) -> bool {
        let [clock, flags, request, remaining, ..] = args;
        let clock = clock as i32;
        let absolute = flags & TIMER_ABSTIME != 0;
        let result = (|| {
            match clock {
                REALTIME | MONOTONIC | BOOTTIME => (),
                2..=6 => return Err(-95), // these clocks do not support sleeps here
                _ => return Err(-22),
            }
            let mut delay = linux_sleep::read_timespec(request, UserMemory::load)?;
            if clock == REALTIME && absolute {
                let realtime = Duration::from_nanos(rtc::unix_nanoseconds().ok_or(-5isize)?);
                delay = delay.saturating_sub(realtime);
            }
            let now = constant_clock::ticks();
            let ticks = linux_sleep::ticks(delay, hz)?;
            let deadline = if absolute && clock != REALTIME {
                ticks
            } else {
                now.saturating_add(ticks)
            };
            Ok((now, deadline))
        })();
        match result {
            Err(errno) => {
                self.complete_syscall(errno);
                false
            }
            Ok((now, deadline)) => {
                self.complete_syscall(0);
                if deadline <= now {
                    return false;
                }
                self.state = State::ClockSleep {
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
            deadline,
            remaining,
        } = self.state
        else {
            return;
        };
        self.state = State::Ready;
        let now = constant_clock::ticks();
        if deadline <= now {
            return;
        }
        self.context.regs[4] = -4isize as usize; // EINTR, even for SA_RESTART
        if remaining != 0 {
            let ticks = deadline - now;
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
