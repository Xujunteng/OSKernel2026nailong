// SPDX-License-Identifier: GPL-3.0-only
//! ITIMER_REAL belongs to the process, survives exec and is cleared at the last thread's exit.
use super::{SignalInfo, Tasks, User, UserMemory, constant_clock};
use core::time::Duration;

const SIGALRM: usize = 14;
use crate::linux_posix_timers::{Caller, Clock, ns};

fn sample(
    clock: Clock,
    slots: &[super::Task],
    cpu: &[crate::linux_times::CpuTimes],
    hz: u64,
) -> Option<u64> {
    let time = match clock {
        Clock::Wall => return crate::la::rtc::unix_nanoseconds(),
        Clock::Tai => return crate::la::rtc::unix_nanoseconds().map(crate::la_timex::tai),
        Clock::Mono => return Some(ns(constant_clock::ticks(), hz)),
        Clock::Process(group) => cpu[group],
        Clock::Thread(group, tid) => {
            slots
                .iter()
                .find(|t| t.group == group && t.id.pid == tid && t.state.is_live())?
                .thread_cpu
        }
    };
    Some(ns(time.user.saturating_add(time.system), hz))
}

pub(super) struct RealTimer {
    pub(super) group: usize,
    deadline: u64,
    interval: u64,
    // Linux restarts a periodic real timer when its shared SIGALRM is dequeued.
    waiting_for_dequeue: bool,
}

fn read_itimerval(address: usize, hz: u64) -> Result<[u64; 2], isize> {
    let mut ticks = [0; 2];
    if address != 0 {
        let mut wire = [0u8; 32];
        UserMemory::load(address, &mut wire)?;
        for (tick, tv) in ticks.iter_mut().zip(wire.as_chunks::<16>().0) {
            let sec = i64::from_le_bytes(tv[..8].try_into().unwrap());
            let us = i64::from_le_bytes(tv[8..].try_into().unwrap());
            if sec < 0 || !(0..1_000_000).contains(&us) {
                return Err(-22);
            }
            *tick = crate::linux_sleep::ticks(Duration::new(sec as u64, us as u32 * 1000), hz)?;
        }
    }
    Ok(ticks) // Linux also accepts setitimer(which, NULL, old) to disarm.
}

fn write_itimerval(address: usize, values: [u64; 2], hz: u64) -> Result<(), isize> {
    let mut wire = [0u8; 32];
    for (tv, ticks) in wire.as_chunks_mut::<16>().0.iter_mut().zip(values) {
        tv[..8].copy_from_slice(&(ticks / hz).to_le_bytes());
        let micros = (u128::from(ticks % hz) * 1_000_000 / u128::from(hz)) as u64;
        tv[8..].copy_from_slice(&micros.to_le_bytes());
    }
    UserMemory::store(address, &wire)
}

impl Tasks<'_> {
    pub(super) fn posix_syscall(&mut self, id: usize, args: [usize; 6]) -> isize {
        let task = &self.slots[self.active];
        self.posix
            .syscall(
                id,
                args,
                Caller {
                    group: task.group,
                    tid: task.id.pid,
                    wake_alarm: task
                        .credentials
                        .capable(crate::linux_credentials::CAP_WAKE_ALARM),
                },
                |clock| sample(clock, self.slots, self.process_cpu, self.timer_hz),
                UserMemory::load,
                UserMemory::store,
            )
            .unwrap_or_else(|e| e)
    }

    pub(super) fn posix_deadline(&self) -> Option<u64> {
        if self.posix.len() == 0 {
            return None;
        }
        self.posix.next(
            constant_clock::ticks(),
            self.timer_hz,
            |clock| sample(clock, self.slots, self.process_cpu, self.timer_hz),
            crate::la_timex::counter_delay,
        )
    }

    pub(super) fn itimer(
        &mut self,
        id: usize,
        [which, address, old, ..]: [usize; 6],
        hz: u64,
    ) -> Result<(), isize> {
        match which as i32 {
            0 => (),
            1 | 2 => return Err(-95), // ITIMER_VIRTUAL and ITIMER_PROF need CPU time.
            _ => return Err(-22),
        }
        let group = self.slots[self.active].group;
        let index = self.real_timers.iter().position(|t| t.group == group);
        let now = constant_clock::ticks();
        let previous = index.map_or([0, 0], |i| {
            let t = &self.real_timers[i];
            [
                t.interval,
                if t.waiting_for_dequeue {
                    0
                } else {
                    t.deadline.saturating_sub(now)
                },
            ]
        });
        if id == 102 {
            return write_itimerval(address, previous, hz);
        }
        // Read the entire input before copying the old value: both pointers may alias.
        let [interval, value] = read_itimerval(address, hz)?;
        if value == 0 {
            if let Some(i) = index {
                self.real_timers.swap_remove(i);
            }
        } else {
            let timer = RealTimer {
                group,
                deadline: now.saturating_add(value),
                interval,
                waiting_for_dequeue: false,
            };
            if let Some(i) = index {
                self.real_timers[i] = timer;
            } else {
                self.real_timers.try_reserve(1).map_err(|_| -12isize)?;
                self.real_timers.push(timer);
            }
        }
        if old != 0 {
            write_itimerval(old, previous, hz)?;
        }
        Ok(())
    }

    pub(super) fn next_alarm(&self) -> Option<u64> {
        let deadlines = self
            .real_timers
            .iter()
            .filter(|t| !t.waiting_for_dequeue)
            .map(|t| t.deadline);
        #[cfg(feature = "ltp-target-timeout")]
        let deadlines = deadlines.chain(self.target_budget.next());
        deadlines.chain(self.posix_deadline()).min()
    }

    pub(super) fn expire_alarms(&mut self, now: u64) -> bool {
        let mut fired = false;
        for i in 0..self.posix.len() {
            if let Some(n) = self.posix.poll(i, |clock| {
                sample(clock, self.slots, self.process_cpu, self.timer_hz)
            }) {
                let result = self.send_process_signal(
                    n.group,
                    n.signal,
                    SignalInfo::timer(n.id, n.overrun, n.value),
                );
                if result.is_err()
                    || self.slots[n.group].shared_pending.mask & (1 << (n.signal - 1)) == 0
                {
                    self.posix.consumed(n.group, n.signal);
                } else {
                    fired = true;
                }
            }
        }
        #[cfg(feature = "ltp-target-timeout")]
        while let Some(pid) = self.target_budget.expire_with_sleep(now, |pid| {
            self.slots.iter().find_map(|task| match task.state {
                super::State::ClockSleep {
                    relative_start,
                    deadline,
                    ..
                } if task.id.pid == pid && relative_start != 0 => {
                    Some((relative_start, deadline.ticks))
                }
                _ => None,
            })
        }) {
            if let Some(slot) = self
                .slots
                .iter()
                .position(|t| t.id.pid == pid && t.state.is_live())
            {
                // SIGKILL is process-directed, including a leader with live workers.
                let _ = self.send_process_signal(slot, 9, SignalInfo::KERNEL);
                fired = true;
            }
        }
        let mut i = 0;
        while i < self.real_timers.len() {
            let t = &mut self.real_timers[i];
            if t.waiting_for_dequeue || t.deadline > now {
                i += 1;
                continue;
            }
            let group = t.group;
            if t.interval == 0 {
                self.real_timers.swap_remove(i);
            } else {
                t.waiting_for_dequeue = true;
                i += 1;
            }
            let _ = self.send_process_signal(group, SIGALRM, SignalInfo::KERNEL);
            fired = true;
        }
        fired
    }

    pub(super) fn consume_pending(&mut self, slot: usize, sig: usize) {
        let group = self.slots[slot].group;
        let shared = self.slots[slot].signals.pending.mask & (1 << (sig - 1)) == 0;
        if shared {
            self.posix.consumed(group, sig);
        }
        let shared_alarm = sig == SIGALRM && shared;
        self.pending_queue(slot, sig).consume(sig);
        if shared_alarm
            && let Some(t) = self
                .real_timers
                .iter_mut()
                .find(|t| t.group == group && t.waiting_for_dequeue)
        {
            let now = constant_clock::ticks();
            // Advance from the original expiry, skipping any periods that elapsed
            // while SIGALRM was blocked. Standard signals only have one pending bit.
            let elapsed = now.saturating_sub(t.deadline);
            t.deadline = now.saturating_add(t.interval - elapsed % t.interval);
            t.waiting_for_dequeue = false;
        }
    }
}
