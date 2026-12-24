// SPDX-License-Identifier: GPL-3.0-only
//! Linux LP64 POSIX timers. Only the scheduler adapters know how to sample
//! per-task CPU clocks or post signals. No host timers are allocated.
use alloc::vec::Vec;
const NS: u64 = 1_000_000_000;
const EINVAL: isize = -22;
const EFAULT: isize = -14;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Clock {
    Wall,
    Tai,
    Mono,
    Process(usize),
    Thread(usize, usize),
}

impl Clock {
    fn for_arm(self, absolute: bool) -> Self {
        if matches!(self, Self::Wall | Self::Tai) && !absolute {
            Self::Mono
        } else {
            self
        }
    }
}
pub(crate) fn ns(ticks: u64, hz: u64) -> u64 {
    (u128::from(ticks) * u128::from(NS) / u128::from(hz)).min(u128::from(u64::MAX)) as u64
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Notice {
    pub group: usize,
    pub id: i32,
    pub signal: usize,
    pub value: u64,
    pub overrun: i32,
}

struct Timer {
    notice: Notice,
    clock: Clock,
    source: Clock,
    deadline: Option<u64>,
    interval: u64,
    pending: bool,
    last_overrun: i32,
}

impl Timer {
    fn read(&self, now: u64) -> [u8; 32] {
        let mut wire = [0; 32];
        let left = match self.deadline {
            Some(end) if end > now => end - now,
            Some(end) if self.interval != 0 => self.interval - (now - end) % self.interval,
            Some(_) if self.notice.signal != 0 => 1,
            _ => 0,
        };
        for (buf, n) in wire
            .as_chunks_mut::<16>()
            .0
            .iter_mut()
            .zip([self.interval, left])
        {
            buf[..8].copy_from_slice(&(n / NS).to_ne_bytes());
            buf[8..].copy_from_slice(&(n % NS).to_ne_bytes());
        }
        wire
    }
}

fn decode(buf: &[u8]) -> Result<u64, isize> {
    let sec = i64::from_ne_bytes(buf[..8].try_into().unwrap());
    let sub = i64::from_ne_bytes(buf[8..].try_into().unwrap());
    if sec < 0 || !(0..NS as i64).contains(&sub) {
        return Err(EINVAL);
    }
    Ok((sec as u64)
        .saturating_mul(NS)
        .saturating_add(sub as u64)
        .min(i64::MAX as u64))
}

pub(crate) struct Caller {
    pub group: usize,
    pub tid: usize,
    pub wake_alarm: bool,
}

pub(crate) struct Timers {
    entries: Vec<Timer>,
    next_id: i32,
}
impl Timers {
    pub const fn new() -> Self {
        Self {
            entries: Vec::new(),
            next_id: 0,
        }
    }
    pub fn remove(&mut self, group: usize) {
        self.entries.retain(|t| t.notice.group != group);
    }
    // Do not let a recycled thread ID charge a previous thread's timer.
    pub fn exit_thread(&mut self, group: usize, tid: usize) {
        self.entries
            .retain(|t| t.clock != Clock::Thread(group, tid));
    }
    pub fn len(&self) -> usize {
        self.entries.len()
    }
    pub fn syscall(
        &mut self,
        id: usize,
        args: [usize; 6],
        owner: Caller,
        now: impl Fn(Clock) -> Option<u64>,
        load: impl Fn(usize, &mut [u8]) -> Result<(), isize>,
        store: impl Fn(usize, &[u8]) -> Result<(), isize>,
    ) -> Result<isize, isize> {
        let Caller {
            group,
            tid,
            wake_alarm,
        } = owner;
        let [a, b, c, d, ..] = args;
        if id == 107 {
            let clock = match a as i32 {
                8 | 9 if !wake_alarm => return Err(-1),
                0 | 8 => Clock::Wall,
                // On both single-hart platforms idle is clocked. There is
                // no suspend-to-RAM interval to add to the boot counter.
                1 | 7 | 9 => Clock::Mono,
                11 => Clock::Tai,
                2 => Clock::Process(group),
                3 => Clock::Thread(group, tid),
                _ => return Err(EINVAL),
            };
            let mut num = self.next_id;
            while self
                .entries
                .iter()
                .any(|t| t.notice.group == group && t.notice.id == num)
            {
                num = num.wrapping_add(1) & i32::MAX;
            }
            let (signal, value) = if b == 0 {
                (14, num as u64)
            } else {
                let mut ev = [0u8; 64];
                load(b, &mut ev)?;
                let signo = i32::from_ne_bytes(ev[8..12].try_into().unwrap());
                let sig = match i32::from_ne_bytes(ev[12..16].try_into().unwrap()) {
                    0 if (1..=64).contains(&signo) => signo as usize, // SIGEV_SIGNAL
                    1 => 0,                                           // SIGEV_NONE
                    4 => return Err(-95),                             // SIGEV_THREAD_ID
                    _ => return Err(EINVAL),
                };
                (sig, u64::from_ne_bytes(ev[..8].try_into().unwrap()))
            };
            if c == 0 {
                return Err(EFAULT);
            }
            self.entries.try_reserve(1).map_err(|_| -11isize)?;
            store(c, &num.to_ne_bytes())?;
            self.next_id = num.wrapping_add(1) & i32::MAX;
            self.entries.push(Timer {
                notice: Notice {
                    group,
                    id: num,
                    signal,
                    value,
                    overrun: 0,
                },
                clock,
                source: clock,
                deadline: None,
                interval: 0,
                pending: false,
                last_overrun: 0,
            });
            return Ok(0);
        }
        let index = self
            .entries
            .iter()
            .position(|t| t.notice.id == a as i32 && t.notice.group == group)
            .ok_or(EINVAL)?;
        let t = &mut self.entries[index];
        match id {
            108 => {
                if b == 0 {
                    return Err(EFAULT);
                }
                store(b, &t.read(now(t.source).ok_or(EINVAL)?))?;
            }
            109 => return Ok(t.last_overrun as isize),
            110 => {
                if c == 0 || (b as i32 & !1) != 0 {
                    return Err(EINVAL);
                }
                let mut wire = [0u8; 32];
                load(c, &mut wire)?;
                let interval = decode(&wire[..16])?;
                let value = decode(&wire[16..])?;
                let absolute = b & 1 != 0;
                let source = t.clock.for_arm(absolute);
                let current = now(source).ok_or(EINVAL)?;
                if d != 0 {
                    store(d, &t.read(now(t.source).ok_or(EINVAL)?))?;
                }
                t.source = source;
                t.interval = interval;
                t.deadline = if value == 0 {
                    None
                } else if absolute {
                    Some(value)
                } else {
                    Some(current.saturating_add(value))
                };
                t.pending = false;
                t.last_overrun = 0;
            }
            111 => {
                self.entries.swap_remove(index);
            }
            _ => return Err(EINVAL),
        }
        Ok(0)
    }

    // Sample CPU timers at accounting boundaries. A periodic sample also
    // keeps a single busy task from running past its CPU alarm indefinitely.
    pub fn next(
        &self,
        ticks: u64,
        hz: u64,
        sample: impl Fn(Clock) -> Option<u64>,
        counter_delay: impl Fn(u64) -> u64,
    ) -> Option<u64> {
        self.entries
            .iter()
            .filter_map(|t| {
                let end = t.deadline?;
                if t.pending || t.notice.signal == 0 {
                    return None;
                }
                let left = match t.source {
                    // Re-project on each arm, including after adjtimex. Relative
                    // wall and TAI timers were converted to Mono at settime.
                    Clock::Wall | Clock::Tai => {
                        counter_delay(end.saturating_sub(sample(t.source)?))
                    }
                    Clock::Mono => end.saturating_sub(ns(ticks, hz)),
                    _ => return Some(ticks.saturating_add(hz.div_ceil(100))),
                };
                let dt = (u128::from(left) * u128::from(hz)).div_ceil(u128::from(NS));
                Some(ticks.saturating_add(u64::try_from(dt).unwrap_or(u64::MAX)))
            })
            .min()
    }
    // 每个定时器按创建时选定的时钟检查到期。已有待处理通知时不再重复投递，
    // 错过的周期由原截止时刻计算，避免把调度延迟叠加到下一次到期时间。
    pub fn poll(&mut self, index: usize, now: impl Fn(Clock) -> Option<u64>) -> Option<Notice> {
        let t = self.entries.get_mut(index)?;
        let due = t.deadline?;
        if t.pending || t.notice.signal == 0 {
            return None;
        }
        let n = now(t.source)?;
        if n < due {
            return None;
        }
        // Preserve phase across missed periods. Never loop once per period.
        let missed = (n - due).checked_div(t.interval);
        t.deadline = missed.and_then(|_| n.checked_add(t.interval - (n - due) % t.interval));
        let missed = missed.unwrap_or(0);
        t.notice.overrun = missed.min(i32::MAX as u64) as i32;
        t.pending = true;
        Some(t.notice)
    }

    pub fn consumed(&mut self, group: usize, signal: usize) {
        for t in &mut self.entries {
            if t.pending && t.notice.group == group && t.notice.signal == signal {
                t.last_overrun = t.notice.overrun;
                t.pending = false;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::cell::RefCell;
    const GROUP: usize = 5;

    fn call(
        table: &mut Timers,
        group: usize,
        id: usize,
        args: [usize; 4],
        memory: &RefCell<[u8; 128]>,
    ) -> Result<isize, isize> {
        let [a, b, c, d] = args;
        table.syscall(
            id,
            [a, b, c, d, 0, 0],
            Caller {
                group,
                tid: group + 1,
                wake_alarm: true,
            },
            |clock| {
                Some(match clock {
                    Clock::Wall => 10 * NS,
                    Clock::Tai => 47 * NS,
                    Clock::Mono => NS,
                    Clock::Process(_) => NS / 2,
                    Clock::Thread(_, _) => NS / 4,
                })
            },
            |addr, dst| {
                dst.copy_from_slice(memory.borrow().get(addr..addr + dst.len()).ok_or(EFAULT)?);
                Ok(())
            },
            |addr, src| {
                memory
                    .borrow_mut()
                    .get_mut(addr..addr + src.len())
                    .ok_or(EFAULT)?
                    .copy_from_slice(src);
                Ok(())
            },
        )
    }

    #[test]
    fn alarm_and_tai_relative_timers_ignore_realtime_steps() {
        for id in [8, 9, 11] {
            let mut timers = Timers::new();
            let mem = RefCell::new([0; 128]);
            assert_eq!(call(&mut timers, GROUP, 107, [id, 0, 4, 0], &mem), Ok(0));
            mem.borrow_mut()[24..32].copy_from_slice(&1u64.to_ne_bytes());
            assert_eq!(call(&mut timers, GROUP, 110, [0, 0, 8, 0], &mem), Ok(0));
            assert_eq!(timers.entries[0].source, Clock::Mono);
            assert!(timers.poll(0, |_| Some(2 * NS - 1)).is_none());
            assert_eq!(timers.poll(0, |_| Some(2 * NS)).unwrap().signal, 14);
            assert_eq!(call(&mut timers, GROUP, 111, [0; 4], &mem), Ok(0));
        }
    }

    #[test]
    fn absolute_alarm_clocks_project_and_expire_in_their_own_domain() {
        for (id, domain, start) in [
            (8, Clock::Wall, 10),
            (9, Clock::Mono, 1),
            (11, Clock::Tai, 47),
        ] {
            let mut timers = Timers::new();
            let mem = RefCell::new([0; 128]);
            assert_eq!(call(&mut timers, GROUP, 107, [id, 0, 4, 0], &mem), Ok(0));
            mem.borrow_mut()[24..32].copy_from_slice(&(start + 1u64).to_ne_bytes());
            assert_eq!(call(&mut timers, GROUP, 110, [0, 1, 8, 0], &mem), Ok(0));
            let end = (start + 1) * NS;
            let sample = |clock| {
                assert_eq!(clock, domain);
                Some(end - NS)
            };
            let expected = if domain == Clock::Mono { 2000 } else { 1500 };
            assert_eq!(timers.next(1000, 1000, sample, |d| d / 2), Some(expected));
            if domain != Clock::Mono {
                assert_eq!(
                    timers.next(1000, 1000, |_| Some(end + 1), |d| d),
                    Some(1000)
                );
            }
            assert!(timers.poll(0, sample).is_none());
            assert!(
                timers
                    .poll(0, |clock| {
                        assert_eq!(clock, domain);
                        Some(end)
                    })
                    .is_some()
            );
        }
    }

    #[test]
    fn failed_copyout_does_not_publish_a_timer_or_replace_a_live_setting() {
        let mut timers = Timers::new();
        let mem = RefCell::new([0; 128]);
        assert_eq!(
            call(&mut timers, GROUP, 107, [0, 0, 126, 0], &mem),
            Err(EFAULT)
        );
        assert_eq!(timers.len(), 0);
        assert_eq!(call(&mut timers, GROUP, 107, [0, 0, 4, 0], &mem), Ok(0));
        assert_eq!(call(&mut timers, GROUP + 1, 111, [0; 4], &mem), Err(EINVAL));
        mem.borrow_mut()[24..32].copy_from_slice(&1u64.to_ne_bytes());
        assert_eq!(call(&mut timers, GROUP, 110, [0, 0, 8, 0], &mem), Ok(0));
        // A relative realtime timer measures an interval on the monotonic clock.
        assert_eq!(
            timers.next(
                1000,
                1000,
                |_| Some(50 * NS),
                |_| panic!("relative timer used wall rate")
            ),
            Some(2000)
        );
        assert_eq!(
            call(&mut timers, GROUP, 110, [0, 1, 8, 115], &mem),
            Err(EFAULT)
        );
        assert_eq!(
            timers.next(
                1000,
                1000,
                |_| Some(50 * NS),
                |_| panic!("relative timer used wall rate")
            ),
            Some(2000)
        );
        assert!(timers.poll(0, |_| Some(2 * NS - 1)).is_none());
        let alarm = timers.poll(0, |_| Some(2 * NS)).unwrap();
        assert_eq!((alarm.signal, alarm.id, alarm.value), (14, 0, 0));
        assert!(timers.poll(0, |_| Some(2 * NS)).is_none());
        timers.remove(GROUP);
        assert_eq!(timers.len(), 0);
    }

    #[test]
    fn wall_deadlines_rebase_and_periodic_notifications_retain_phase() {
        let mut timers = Timers::new();
        let mem = RefCell::new([0; 128]);
        let value = 0x1842_0010_abcdef00u64;
        mem.borrow_mut()[8..16].copy_from_slice(&value.to_ne_bytes());
        mem.borrow_mut()[16..20].copy_from_slice(&6i32.to_ne_bytes());
        assert_eq!(call(&mut timers, GROUP, 107, [0, 8, 4, 0], &mem), Ok(0));
        mem.borrow_mut()[80..88].copy_from_slice(&100u64.to_ne_bytes());
        mem.borrow_mut()[88..96].copy_from_slice(&12u64.to_ne_bytes());
        assert_eq!(call(&mut timers, GROUP, 110, [0, 1, 72, 0], &mem), Ok(0));
        assert_eq!(
            timers.next(1000, 1000, |_| Some(11 * NS), |ns| ns),
            Some(2000)
        );
        assert_eq!(
            timers.next(1000, 1000, |_| Some(13 * NS), |ns| ns),
            Some(1000)
        );
        // One absolute timer, re-armed at different rates. An early
        // projection still cannot post a signal before the wall target.
        for tick in [9000u64, 11000] {
            let left = tick * 100_000;
            assert_eq!(
                timers.next(
                    1000,
                    1000,
                    |_| Some(12 * NS - left),
                    |delta| (delta * 10_000).div_ceil(tick)
                ),
                Some(2000)
            );
        }
        assert!(timers.poll(0, |_| Some(12 * NS - 1)).is_none());
        let alarm = timers.poll(0, |_| Some(12 * NS + 305)).unwrap();
        assert_eq!((alarm.signal, alarm.value, alarm.overrun), (6, value, 3));
        assert!(timers.poll(0, |_| Some(12 * NS + 501)).is_none());
        timers.consumed(GROUP, 6);
        assert_eq!(call(&mut timers, GROUP, 109, [0; 4], &mem), Ok(3));
        assert_eq!(timers.poll(0, |_| Some(12 * NS + 501)).unwrap().overrun, 1);
        timers.consumed(GROUP, 6);
        assert_eq!(
            timers.poll(0, |_| Some(500 * NS)).unwrap().overrun,
            i32::MAX
        );
    }

    #[test]
    fn cpu_clock_uses_creation_identity_and_does_not_charge_wall_sleep() {
        let mut timers = Timers::new();
        let mem = RefCell::new([0; 128]);
        assert_eq!(call(&mut timers, GROUP, 107, [3, 0, 4, 0], &mem), Ok(0));
        mem.borrow_mut()[24..32].copy_from_slice(&1u64.to_ne_bytes());
        assert_eq!(call(&mut timers, GROUP, 110, [0, 0, 8, 0], &mem), Ok(0));
        let sample = |clock| {
            if clock == Clock::Thread(GROUP, GROUP + 1) {
                Some(NS / 4)
            } else {
                Some(20 * NS)
            }
        };
        assert!(timers.poll(0, sample).is_none());
        assert!(timers.poll(0, |_| Some(NS + NS / 4)).is_some());
        assert_eq!(call(&mut timers, GROUP, 111, [0; 4], &mem), Ok(0));
        assert_eq!(call(&mut timers, GROUP, 109, [0; 4], &mem), Err(EINVAL));
        assert_eq!(call(&mut timers, GROUP, 107, [3, 0, 4, 0], &mem), Ok(0));
        timers.exit_thread(GROUP, GROUP + 1);
        assert_eq!(timers.len(), 0);
        assert_eq!(ns(25, 10), 2 * NS + NS / 2);
    }
}
