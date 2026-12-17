// SPDX-License-Identifier: GPL-3.0-only
//! Interval timers belong to the process and survive exec.
use super::{SignalInfo, Tasks, User, UserMemory, constant_clock};
use crate::linux_times::itimer::{encode, read};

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
        let which = which as i32;
        if !(0..=2).contains(&which) {
            return Err(-22);
        }
        let new = (id == 103)
            .then(|| read(address, hz, UserMemory::load))
            .transpose()?;
        let group = self.slots[self.active].group;
        let now = constant_clock::ticks();
        if which != 0 {
            // Close just the elapsed part of this syscall. The scheduler
            // will charge the rest once, including the old-value copyout.
            if let Some((slot, start)) = self.kernel_slice {
                self.kernel_slice = Some((slot, now));
                self.charge_cpu(slot, 0, now.wrapping_sub(start));
            }
            let previous = self.slots[group]
                .cpu_timers
                .update(which, self.process_cpu[group], new);
            let out = if new.is_some() { old } else { address };
            if new.is_none() || out != 0 {
                UserMemory::store(out, &encode(previous, hz))?;
            }
            return Ok(());
        }
        let index = self.real_timers.iter().position(|t| t.group == group);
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
        let Some([interval, value]) = new else {
            return UserMemory::store(address, &encode(previous, hz));
        };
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
            UserMemory::store(old, &encode(previous, hz))?;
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
