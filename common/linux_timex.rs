// SPDX-License-Identifier: GPL-3.0-only
//! Linux LP64 timex for the single-hart guests. The hardware RTC is always
//! read-only. Only guest civil time is disciplined, never scheduler ticks.
use core::sync::atomic::{AtomicI64, AtomicU64, Ordering::Relaxed};

const OFFSET: u32 = 1;
const FREQUENCY: u32 = 2;
const MAXERROR: u32 = 4;
const ESTERROR: u32 = 8;
const STATUS: u32 = 16;
const TIMECONST: u32 = 32;
const TAI: u32 = 128;
const SETOFFSET: u32 = 256;
const MICRO: u32 = 0x1000;
const NANO: u32 = 0x2000;
const TICK: u32 = 0x4000;
const SINGLE: u32 = 0x8001;
const READ: u32 = 0xa001;
const SUPPORTED: u32 = OFFSET
    | FREQUENCY
    | MAXERROR
    | ESTERROR
    | STATUS
    | TIMECONST
    | TAI
    | SETOFFSET
    | MICRO
    | NANO
    | TICK;
const STA_PLL: i64 = 1;
const STA_UNSYNC: i64 = 0x40;
const STA_NANO: i64 = 0x2000;
const LIMIT: i64 = 500 << 16; // scaled ppm
const US_PER_TICK: i64 = 10_000; // Linux USER_HZ = 100
const NS: i64 = 1_000_000_000;

// LP64 timex has 26 eight-byte slots, including the reserved tail. Avoid
// aliasing user memory, and never return kernel stack padding to userspace.
#[derive(Clone)]
struct Timex([u8; 208]);

impl Timex {
    fn get(&self, i: usize) -> i64 {
        i64::from_le_bytes(self.0[i * 8..][..8].try_into().unwrap())
    }

    fn put(&mut self, i: usize, value: i64) {
        self.0[i * 8..][..8].copy_from_slice(&value.to_le_bytes());
    }
}

// A syscall updates the discipline without yielding on either single-hart
// port. Atomic fields also allow reads from timestamp paths without taking
// a lock or retaining a user-memory borrow across a clock operation.
struct Clock {
    epoch: AtomicU64,
    offset: AtomicI64,
    freq: AtomicI64,
    tick: AtomicI64,
    single: AtomicI64,
    phase: AtomicI64,
    status: AtomicI64,
    constant: AtomicI64,
    maxerror: AtomicI64,
    esterror: AtomicI64,
    tai: AtomicI64,
}

static CLOCK: Clock = Clock::new();

impl Clock {
    const fn new() -> Self {
        Self {
            epoch: AtomicU64::new(0),
            offset: AtomicI64::new(0),
            freq: AtomicI64::new(0),
            tick: AtomicI64::new(US_PER_TICK),
            single: AtomicI64::new(0),
            phase: AtomicI64::new(0),
            status: AtomicI64::new(STA_UNSYNC),
            constant: AtomicI64::new(2),
            maxerror: AtomicI64::new(16_000_000),
            esterror: AtomicI64::new(16_000_000),
            tai: AtomicI64::new(0),
        }
    }

    // Return adjusted time and the two unapplied corrections, all in ns.
    // Rate changes are anchored at the update instant, not at UNIX epoch.
    fn rate_delta(&self) -> i64 {
        (self.tick.load(Relaxed) - US_PER_TICK) * (100 << 16) + self.freq.load(Relaxed)
    }

    // Project an absolute wall interval onto the monotonic counter. Both
    // positive slews may contribute up to 500 ppm. The queue rechecks the
    // wall target before waking even if either slew ends during the wait.
    fn counter_delay(&self, ns: u64) -> u64 {
        const UNIT: i64 = 1_000_000 << 16;
        let slews =
            i64::from(self.single.load(Relaxed) > 0) + i64::from(self.phase.load(Relaxed) > 0);
        let rate = UNIT + self.rate_delta() + slews * (500 << 16);
        let delay = (u128::from(ns) * UNIT as u128).div_ceil(rate as u128);
        u64::try_from(delay).unwrap_or(u64::MAX)
    }

    fn sample(&self, raw: u64) -> (u64, i64, i64) {
        let base = raw.saturating_add_signed(self.offset.load(Relaxed));
        let epoch = self.epoch.load(Relaxed);
        if epoch == 0 {
            return (base, 0, 0);
        }
        let elapsed = raw.saturating_sub(epoch);
        let ppm = self.rate_delta();
        let drift = (i128::from(elapsed) * i128::from(ppm) / (1_000_000 << 16)) as i64;
        let single = self.single.load(Relaxed);
        let phase = self.phase.load(Relaxed);
        let step = (elapsed / 2000) as i64; // bound each slew to 500 us/s
        let paid = single.clamp(-step, step);
        let window = 1_i64 << (self.constant.load(Relaxed) + 2);
        let limit = step.min(
            (i128::from(elapsed) * i128::from(phase.abs()) / (i128::from(NS) * i128::from(window)))
                as i64,
        );
        let corrected = phase.clamp(-limit, limit);
        (
            base.saturating_add_signed(drift.saturating_add(paid).saturating_add(corrected)),
            single - paid,
            phase - corrected,
        )
    }

    fn anchor(&self, raw: u64, offset: i64, single: i64, phase: i64) {
        self.offset.store(offset, Relaxed);
        self.single.store(single, Relaxed);
        self.phase.store(phase, Relaxed);
        let active = single != 0
            || phase != 0
            || self.tick.load(Relaxed) != US_PER_TICK
            || self.freq.load(Relaxed) != 0;
        self.epoch
            .store(if active { raw.max(1) } else { 0 }, Relaxed);
    }

    fn apply(
        &self,
        tx: &Timex,
        raw: u64,
        allowed: bool,
        store: impl FnOnce(&[u8]) -> Result<(), isize>,
    ) -> Result<isize, isize> {
        let modes = tx.get(0) as u32;
        let legacy = matches!(modes, SINGLE | READ);
        let update = modes != 0 && modes != READ;
        if !legacy && modes & !SUPPORTED != 0 {
            return Err(-22);
        }
        if update && !allowed {
            return Err(-1);
        }
        let has = |bit| !legacy && modes & bit != 0;
        let (mut wall, mut single, mut phase) = self.sample(raw);
        let old_single = single;
        let mut status = self.status.load(Relaxed);
        if has(STATUS) {
            let requested = tx.get(5) & 0xff;
            // No PPS input, FLL or leap-second scheduler on either platform.
            if requested & !(STA_PLL | STA_UNSYNC | 0x80) != 0 {
                return Err(-95);
            }
            status = (status & STA_NANO) | requested;
            if status & STA_PLL == 0 {
                phase = 0;
            }
        }
        if has(MICRO) {
            status &= !STA_NANO;
        }
        if has(NANO) {
            status |= STA_NANO;
        }
        let unit = if status & STA_NANO != 0 { 1 } else { 1000 };
        let mut constant = self.constant.load(Relaxed);
        let mut tai = self.tai.load(Relaxed);
        if has(TIMECONST) {
            constant = tx
                .get(6)
                .saturating_add(if unit == 1 { 0 } else { 4 })
                .clamp(0, 10);
        }
        if has(TAI) {
            if has(TIMECONST) || !(0..=i32::MAX as i64).contains(&tx.get(6)) {
                return Err(-22);
            }
            tai = tx.get(6);
        }
        if has(SETOFFSET) {
            let sub = tx.get(10);
            let scale = if has(NANO) { 1 } else { 1000 };
            if !(0..NS / scale).contains(&sub) {
                return Err(-22);
            }
            let target =
                i128::from(wall) + i128::from(tx.get(9)) * i128::from(NS) + i128::from(sub * scale);
            if !(0..=i128::from(i64::MAX)).contains(&target) {
                return Err(-22);
            }
            wall = target as u64;
        }
        if modes == SINGLE {
            single = tx.get(1).checked_mul(1000).ok_or(-22isize)?;
        } else if has(OFFSET) && status & STA_PLL != 0 {
            phase = tx.get(1).saturating_mul(unit).clamp(-NS / 2, NS / 2);
        }
        let field = |bit, i, saved: &AtomicI64| {
            if has(bit) {
                tx.get(i)
            } else {
                saved.load(Relaxed)
            }
        };
        let tick = field(TICK, 11, &self.tick);
        if !(9000..=11000).contains(&tick) {
            return Err(-22);
        }
        let freq = field(FREQUENCY, 2, &self.freq).clamp(-LIMIT, LIMIT);
        let maxerror = field(MAXERROR, 3, &self.maxerror);
        let esterror = field(ESTERROR, 4, &self.esterror);
        let offset = i64::try_from(i128::from(wall) - i128::from(raw)).map_err(|_| -22isize)?;
        let mut out = Timex([0; 208]);
        out.put(0, i64::from(modes));
        out.put(
            1,
            if legacy {
                old_single / 1000
            } else {
                phase / unit
            },
        );
        out.put(2, freq);
        out.put(3, maxerror);
        out.put(4, esterror);
        out.put(5, status);
        out.put(6, constant);
        out.put(7, 1);
        out.put(8, LIMIT);
        out.put(9, (wall / NS as u64) as i64);
        out.put(10, (wall % NS as u64) as i64 / unit);
        out.put(11, tick);
        out.put(20, tai);
        store(&out.0)?;
        if update {
            self.freq.store(freq, Relaxed);
            self.tick.store(tick, Relaxed);
            self.maxerror.store(maxerror, Relaxed);
            self.esterror.store(esterror, Relaxed);
            self.status.store(status, Relaxed);
            self.constant.store(constant, Relaxed);
            self.tai.store(tai, Relaxed);
            self.anchor(raw, offset, single, phase);
        }
        Ok(if status & STA_UNSYNC != 0 { 5 } else { 0 })
    }
}

pub(super) fn reset(raw: u64, offset: i64) {
    CLOCK.anchor(raw, offset, 0, 0);
}

pub(super) fn adjust(raw: u64) -> u64 {
    CLOCK.sample(raw).0
}

pub(crate) fn counter_delay(ns: u64) -> u64 {
    CLOCK.counter_delay(ns)
}

pub(crate) fn tai(wall: u64) -> u64 {
    wall.saturating_add((CLOCK.tai.load(Relaxed) * NS) as u64)
}

// 调时请求使用同一块用户缓冲传入模式并接收结果。先检查时钟类型与
// 完整结构范围，再读取输入，避免把输出阶段的字段当成本次设置参数。
pub(crate) fn discipline(
    clock: i32,
    addr: usize,
    allowed: bool,
    raw: impl FnOnce() -> Option<u64>,
    load: impl FnOnce(usize, &mut [u8]) -> Result<(), isize>,
    store: impl FnOnce(usize, &[u8]) -> Result<(), isize>,
) -> isize {
    if clock != 0 {
        return if matches!(clock, 1..=9 | 11) {
            -95
        } else {
            -22
        };
    }
    let mut tx = Timex([0; 208]);
    if addr == 0 || addr.checked_add(207).is_none() {
        return -14;
    }
    if let Err(e) = load(addr, &mut tx.0) {
        return e;
    }
    let Some(now) = raw() else {
        return -5;
    };
    CLOCK
        .apply(&tx, now, allowed, |out| store(addr, out))
        .unwrap_or_else(|e| e)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(modes: u32) -> Timex {
        let mut tx = Timex([0; 208]);
        tx.put(0, i64::from(modes));
        tx
    }

    fn run(c: &Clock, tx: &Timex, at: u64, allowed: bool) -> Result<Timex, isize> {
        let mut out = Timex([0xff; 208]);
        c.apply(tx, at, allowed, |b| {
            out.0.copy_from_slice(b);
            Ok(())
        })?;
        Ok(out)
    }

    #[test]
    fn wall_waits_track_both_rate_limits_without_overflow() {
        let c = Clock::new();
        let mut tx = request(TICK);
        assert_eq!(c.counter_delay(0), 0);
        assert_eq!(c.counter_delay(1), 1);
        tx.put(11, 9_000);
        run(&c, &tx, 1, true).unwrap();
        assert_eq!(c.counter_delay(900_000_000), 1_000_000_000);
        assert_eq!(c.counter_delay(u64::MAX), u64::MAX);
        tx.put(11, 11_000);
        run(&c, &tx, 2, true).unwrap();
        assert_eq!(c.counter_delay(1_100_000_000), 1_000_000_000);
    }

    #[test]
    fn tick_and_scaled_ppm_discipline_future_time_without_a_jump() {
        let c = Clock::new();
        let t = 1_731_234_567_000_000_000;
        let mut tx = request(TICK | FREQUENCY);
        tx.put(11, 11_000);
        tx.put(2, i64::MAX);
        let resp = run(&c, &tx, t, true).unwrap();
        assert_eq!(resp.get(2), LIMIT);
        assert_eq!(c.sample(t).0, t);
        assert_eq!(c.sample(t + 1_000_000_000).0, t + 1_100_500_000);
        tx.put(11, 10_000);
        tx.put(2, 0);
        run(&c, &tx, t + 1_000_000_000, true).unwrap();
        assert_eq!(c.sample(t + 2_000_000_000).0, t + 2_100_500_000);
    }

    #[test]
    fn single_shot_is_gradual_readable_and_replaceable() {
        let c = Clock::new();
        let mut tx = request(SINGLE);
        tx.put(1, -1500);
        let t = 10_000_000_000;
        assert_eq!(run(&c, &tx, t, true).unwrap().get(1), 0);
        let t1 = t + 1_000_000_000;
        assert_eq!(run(&c, &request(READ), t1, false).unwrap().get(1), -1000);
        assert_eq!(c.sample(t1).0, t1 - 500_000);
        assert_eq!(c.sample(t1 + 3_000_000_000).0, t1 + 2_998_500_000);
        tx.put(1, 0);
        assert_eq!(run(&c, &tx, t1, true).unwrap().get(1), -1000);
        assert_eq!(c.sample(t1 + 1_000_000_000).0, t1 + 999_500_000);
    }

    #[test]
    fn invalid_or_unwritable_requests_do_not_partially_update_state() {
        let c = Clock::new();
        let mut tx = request(TICK | MAXERROR);
        tx.put(3, 9);
        for bad in [8999, 11001] {
            tx.put(11, bad);
            assert_eq!(run(&c, &tx, 42, true).err(), Some(-22));
        }
        tx.put(11, 9000);
        assert_eq!(run(&c, &tx, 42, false).err(), Some(-1));
        assert_eq!(c.apply(&tx, 42, true, |_| Err(-14)), Err(-14));
        assert_eq!(run(&c, &request(0x8000), 42, true).err(), Some(-22));
        let mut garbage = Timex([0xff; 208]);
        garbage.put(0, 0);
        let resp = run(&c, &garbage, 42, false).unwrap();
        assert_eq!(resp.get(3), 16_000_000);
        assert_eq!(resp.get(11), 10_000);
        assert!(resp.0[96..].iter().all(|&v| v == 0));
    }

    #[test]
    fn offset_units_bounds_and_pll_rate() {
        let c = Clock::new();
        let mut tx = request(NANO | SETOFFSET);
        tx.put(9, -1);
        tx.put(10, NS);
        let t = 10_000_000_000;
        assert_eq!(run(&c, &tx, t, true).err(), Some(-22));
        tx.put(10, 123);
        let resp = run(&c, &tx, t, true).unwrap();
        assert_eq!((resp.get(9), resp.get(10)), (9, 123));
        let mut phase = request(STATUS | OFFSET | TIMECONST);
        phase.put(5, STA_PLL);
        phase.put(1, 1_000_000);
        run(&c, &phase, t, true).unwrap();
        assert_eq!(c.sample(t + 1_000_000_000).0, t + 250_123);
        let mut tai = request(TAI);
        tai.put(6, 37);
        let resp = run(&c, &tai, t + 1_000_000_000, true).unwrap();
        assert_eq!(resp.get(20), 37);
        assert_eq!(resp.get(1), 750_000);
    }
}
