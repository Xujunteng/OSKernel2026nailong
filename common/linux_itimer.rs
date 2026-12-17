// SPDX-License-Identifier: GPL-3.0-only
//! Linux LP64 interval timers. CPU deadlines are absolute group CPU ticks,
//! never wall time: sleeping, running another group and changing the guest
//! clock rate cannot advance them.
use super::CpuTimes;

const SIGVTALRM: usize = 26;
const SIGPROF: usize = 27;

/// Both architectures use two signed 64-bit timevals (interval, then value).
/// Read them together before any old-value copyout: the pointers may alias.
pub fn read(
    address: usize,
    hz: u64,
    load: impl FnOnce(usize, &mut [u8]) -> Result<(), isize>,
) -> Result<[u64; 2], isize> {
    if address == 0 {
        return Ok([0, 0]); // Linux setitimer(which, NULL, old) disarms.
    }
    let mut wire = [0; 32];
    load(address, &mut wire)?;
    let mut ticks = [0; 2];
    for (dst, tv) in ticks.iter_mut().zip(wire.as_chunks::<16>().0) {
        let sec = i64::from_le_bytes(tv[..8].try_into().unwrap());
        let us = i64::from_le_bytes(tv[8..].try_into().unwrap());
        if sec < 0 || !(0..1_000_000).contains(&us) {
            return Err(-22);
        }
        let value =
            sec as u128 * u128::from(hz) + (us as u128 * u128::from(hz)).div_ceil(1_000_000);
        *dst = u64::try_from(value).unwrap_or(u64::MAX);
    }
    Ok(ticks)
}

pub fn encode(values: [u64; 2], hz: u64) -> [u8; 32] {
    let mut wire = [0; 32];
    for (tv, ticks) in wire.as_chunks_mut::<16>().0.iter_mut().zip(values) {
        tv[..8].copy_from_slice(&(ticks / hz).to_le_bytes());
        let micros = (u128::from(ticks % hz) * 1_000_000 / u128::from(hz)) as u64;
        tv[8..].copy_from_slice(&micros.to_le_bytes());
    }
    wire
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
struct Timer {
    interval: u64,
    deadline: u64, // zero means disarmed, even with a nonzero interval
}

impl Timer {
    const EMPTY: Self = Self {
        interval: 0,
        deadline: 0,
    };

    fn remaining(self, now: u64) -> u64 {
        self.deadline.saturating_sub(now)
    }

    fn expire(&mut self, now: u64) -> bool {
        if self.deadline == 0 || now < self.deadline {
            return false;
        }
        // CPU timers reload at expiration, even with the signal blocked.
        // Skip whole periods in O(1); the group queue coalesces duplicates.
        self.deadline = if self.interval == 0 {
            0
        } else {
            let late = now - self.deadline;
            now.checked_add(self.interval - late % self.interval)
                .unwrap_or(0)
        };
        true
    }
}

/// One pair per thread group. A fresh process starts empty. exec leaves
/// this state (and the group's cumulative CPU usage) intact.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub struct CpuTimers([Timer; 2]);

fn clocks(cpu: CpuTimes) -> [u64; 2] {
    [cpu.user, cpu.user.saturating_add(cpu.system)]
}

impl CpuTimers {
    pub const EMPTY: Self = Self([Timer::EMPTY; 2]);

    /// Caller has validated which (ITIMER_VIRTUAL=1 or ITIMER_PROF=2).
    /// Return the previous setting even for a replacement or disarm.
    pub fn update(&mut self, which: i32, cpu: CpuTimes, new: Option<[u64; 2]>) -> [u64; 2] {
        let i = (which - 1) as usize;
        let now = clocks(cpu)[i];
        let t = &mut self.0[i];
        let old = [t.interval, t.remaining(now)];
        if let Some([interval, value]) = new {
            t.interval = interval;
            t.deadline = if value == 0 {
                0
            } else {
                now.saturating_add(value)
            };
        }
        old
    }

    pub fn poll(&mut self, cpu: CpuTimes) -> [Option<usize>; 2] {
        let [user, total] = clocks(cpu);
        [
            self.0[0].expire(user).then_some(SIGVTALRM),
            self.0[1].expire(total).then_some(SIGPROF),
        ]
    }

    /// Only program a wake for the group about to execute. This is a
    /// sampling interrupt, not proof of expiration. Bound the interrupt
    /// frequency for sub-millisecond intervals so PLV3/U-mode can progress.
    pub fn delay(&self, cpu: CpuTimes, hz: u64) -> Option<u64> {
        self.0
            .iter()
            .zip(clocks(cpu))
            .filter(|(timer, _)| timer.deadline != 0)
            .map(|(timer, now)| timer.remaining(now))
            .min()
            .map(|ticks| ticks.max(hz.div_ceil(1000)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cpu(user: u64, system: u64) -> CpuTimes {
        CpuTimes {
            user,
            system,
            ..CpuTimes::ZERO
        }
    }

    #[test]
    fn group_clocks_exclude_children_and_only_prof_charges_kernel_ticks() {
        let mut t = CpuTimers::EMPTY;
        let mut at = cpu(37, 12);
        assert_eq!(t.update(1, at, Some([0, 10])), [0, 0]);
        assert_eq!(t.update(2, at, Some([0, 10])), [0, 0]);
        at.reap(cpu(500, 500));
        assert_eq!(t.poll(at), [None, None]);
        at.add_system(10);
        assert_eq!(t.poll(at), [None, Some(27)]);
        assert_eq!(t.update(1, at, None), [0, 10]);
        assert_eq!(t.update(2, at, None), [0, 0]);
        // A second thread contributes to the same cumulative group clock.
        at.add_user(10);
        assert_eq!(t.poll(at), [Some(26), None]);
        assert_eq!(t.poll(at), [None, None]);
        assert_eq!(t.delay(at, 1000), None);
    }

    #[test]
    fn periods_keep_phase_and_expire_independently_of_dequeue() {
        let mut t = CpuTimers::EMPTY;
        t.update(1, cpu(3, 1), Some([5, 7]));
        t.update(2, cpu(3, 1), Some([7, 8]));
        assert_eq!(t.poll(cpu(9, 2)), [None, None]);
        assert_eq!(t.poll(cpu(10, 2)), [Some(26), Some(27)]);
        assert_eq!(t.poll(cpu(10, 2)), [None, None]);
        // One notification each despite many elapsed periods.
        assert_eq!(t.poll(cpu(103, 9)), [Some(26), Some(27)]);
        assert_eq!(t.update(1, cpu(103, 9), None), [5, 2]);
        assert_eq!(t.update(2, cpu(103, 9), Some([0, 0])), [7, 5]);
        assert_eq!(t.poll(cpu(104, 999)), [None, None]);
        assert_eq!(t.poll(cpu(105, 999)), [Some(26), None]);
    }

    #[test]
    fn sampling_only_predicts_cpu_expiration() {
        let mut t = CpuTimers::EMPTY;
        let start = cpu(80, 20);
        t.update(1, start, Some([30, 12]));
        t.update(2, start, Some([0, 15]));
        assert_eq!(t.delay(start, 1000), Some(12));
        // Descheduling, sleeping or changing wall time does not change the sample.
        assert_eq!(t.poll(start), [None, None]);
        let now = cpu(82, 30);
        assert_eq!(t.delay(now, 1000), Some(3));
        assert_eq!(t.delay(now, 100_000), Some(100));
        assert_eq!(t.update(1, now, Some([12, 0])), [30, 10]);
        assert_eq!(t.update(1, now, None), [12, 0]);
        assert_eq!(t.poll(cpu(1000, 1000)), [None, Some(27)]);
        assert_eq!(t.delay(cpu(1000, 1000), 1000), None);
    }

    #[test]
    fn old_value_and_very_long_timers_do_not_wrap() {
        let mut t = CpuTimers::EMPTY;
        t.update(2, cpu(9, 20), Some([u64::MAX, u64::MAX]));
        assert_eq!(t.update(2, cpu(12, 30), None), [u64::MAX, u64::MAX - 42]);
        assert_eq!(t.poll(cpu(u64::MAX, 1)), [None, Some(27)]);
        assert_eq!(t.poll(cpu(u64::MAX, 1)), [None, None]);
    }

    #[test]
    fn lp64_validates_both_timevals_and_loads_the_entire_input() {
        let decode = |fields: [i64; 4], hz| {
            read(1, hz, |_, bytes| {
                assert_eq!(bytes.len(), 32);
                for (dst, word) in bytes.chunks_exact_mut(8).zip(fields) {
                    dst.copy_from_slice(&word.to_le_bytes());
                }
                Ok(())
            })
        };
        for bad in [
            [-1, 0, 0, 0],
            [0, 1_000_000, 0, 0],
            [0, 0, -1, 0],
            [0, 0, 0, -1],
            [0, 0, 0, 1_000_000],
        ] {
            assert_eq!(decode(bad, 1000), Err(-22));
        }
        assert_eq!(read(0, 1000, |_, _| unreachable!()), Ok([0, 0]));
        assert_eq!(read(1, 1000, |_, _| Err(-14)), Err(-14));
        assert_eq!(decode([0, 1, i64::MAX, 999_999], 32768), Ok([1, u64::MAX]));
        for hz in [10_000_000, 100_000_000] {
            let values = decode([10, 3000, 1, 999_999], hz).unwrap();
            let wire = encode(values, hz);
            let fields = core::array::from_fn(|i| {
                i64::from_le_bytes(wire[i * 8..i * 8 + 8].try_into().unwrap())
            });
            assert_eq!(fields, [10, 3000, 1, 999_999]);
        }
    }

    #[test]
    fn only_alarm_read_ids_alias_base_clocks() {
        for clock in -1..=12 {
            assert_eq!(
                super::super::read_clock_id(clock),
                match clock {
                    8 => 0,
                    9 => 7,
                    _ => clock,
                }
            );
        }
    }
}
