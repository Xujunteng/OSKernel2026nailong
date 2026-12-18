// SPDX-License-Identifier: GPL-3.0-only
//! Linux LP64 timex for the LA suite. Only discipline the guest realtime
//! sample. Never write the RTC or change the counter used for scheduling.

const WORDS: usize = 208 / 8;
const NS: u64 = 1_000_000_000;
const OFFSET: i64 = 1;
const FREQUENCY: i64 = 2;
const MAXERROR: i64 = 4;
const ESTERROR: i64 = 8;
const STATUS: i64 = 16;
const TIMECONST: i64 = 32;
const TAI: i64 = 0x80;
const SETOFFSET: i64 = 0x100;
const MICRO: i64 = 0x1000;
const NANO: i64 = 0x2000;
const STA_NANO: i64 = 0x2000;
const TICK: i64 = 0x4000;
const SINGLE: i64 = 0x8001;
const READ: i64 = 0xa001;
const UNSYNC: i64 = 0x40;
const TOLERANCE: i64 = 500 << 16; // scaled ppm
const NOMINAL: i64 = 10_000; // microseconds at USER_HZ=100

#[derive(Clone, Copy)]
struct Clock {
    epoch: u64,
    base: u64,
    phase: i64,
    freq: i64,
    tick: i64,
    maxerror: i64,
    esterror: i64,
    constant: i64,
    tai: i64,
    nano: bool,
}

impl Clock {
    const NEW: Self = Self {
        epoch: 0,
        base: 0,
        phase: 0,
        freq: 0,
        tick: NOMINAL,
        maxerror: 0,
        esterror: 0,
        constant: 0,
        tai: 0,
        nano: false,
    };

    fn applied(self, elapsed: u64) -> i64 {
        // Slew at most 500 us per second, without overshooting either sign.
        let limit = (elapsed / 2000) as i64;
        self.phase.clamp(-limit, limit)
    }

    // Convert a wall interval to the earliest plausible raw duration.
    // Positive phase slew can run at most 500 ppm faster. A slower or
    // exhausted slew is handled by rechecking the wall target on wake.
    fn counter_delay(self, ns: u64) -> u64 {
        const SCALE: i64 = 1_000_000 << 16;
        let slew = if self.phase > 0 { TOLERANCE } else { 0 };
        let rate = self.tick * (SCALE / NOMINAL) + self.freq + slew;
        let delay = (u128::from(ns) * SCALE as u128).div_ceil(rate as u128);
        u64::try_from(delay).unwrap_or(u64::MAX)
    }

    fn time(self, raw: u64) -> u64 {
        if self.epoch == 0
            && self.base == 0
            && self.phase == 0
            && self.tick == NOMINAL
            && self.freq == 0
        {
            return raw;
        }
        let delta = raw.saturating_sub(self.epoch);
        let tick = i128::from(delta) * i128::from(self.tick) / i128::from(NOMINAL);
        let fine = i128::from(delta) * i128::from(self.freq) / (1_000_000 << 16);
        (i128::from(self.base) + tick + fine + i128::from(self.applied(delta)))
            .clamp(0, i128::from(u64::MAX)) as u64
    }

    // u32 modes and i32 status occupy the low half of their LP64 slots.
    // Rebase only on a successful change, preserving accumulated corrections.
    // Return a pending clock_settime offset separately. The caller commits
    // it with the candidate clock only after the user copy succeeds.
    fn update(
        &mut self,
        w: &mut [i64; WORDS],
        allowed: bool,
        raw: u64,
        precision: i64,
        wall: impl FnOnce(u64) -> u64,
    ) -> Result<Option<i64>, isize> {
        let mode = i64::from(w[0] as u32);
        if mode & 0x8000 != 0 && !matches!(mode, SINGLE | READ) {
            return Err(-22);
        }
        let changing = !matches!(mode, 0 | READ);
        if changing && !allowed {
            return Err(-1);
        }
        let now = self.time(raw);
        let mut reported = wall(now);
        let mut offset = None;
        let remaining = self.phase - self.applied(raw.saturating_sub(self.epoch));
        if changing {
            let mut next = *self;
            next.epoch = raw;
            next.base = now;
            next.phase = remaining;
            if mode == SINGLE {
                next.phase = w[1].checked_mul(1000).ok_or(-22isize)?;
            } else {
                let supported = OFFSET
                    | FREQUENCY
                    | MAXERROR
                    | ESTERROR
                    | STATUS
                    | TIMECONST
                    | MICRO
                    | NANO
                    | TAI
                    | SETOFFSET
                    | TICK;
                // No NTP peer, PLL, PPS or leap-second scheduler. STA_NANO
                // is a read-only flag, controlled by ADJ_NANO/ADJ_MICRO.
                if mode & !supported != 0
                    || (mode & STATUS != 0 && w[5] as u32 & !(STA_NANO as u32) != UNSYNC as u32)
                {
                    return Err(-95);
                }
                if mode & TICK != 0 {
                    if !(9000..=11000).contains(&w[11]) {
                        return Err(-22);
                    }
                    next.tick = w[11];
                }
                // Like Linux ntp_update_offset, ADJ_OFFSET has no effect
                // without STA_PLL. It must not replace an adjtime slew.
                if mode & MICRO != 0 {
                    next.nano = false;
                }
                if mode & NANO != 0 {
                    next.nano = true;
                }
                if mode & TAI != 0 {
                    // ADJ_TAI uses constant for input and tai for output.
                    if mode & TIMECONST != 0 || !(0..=i32::MAX as i64).contains(&w[6]) {
                        return Err(-22);
                    }
                    next.tai = w[6];
                }
                if mode & SETOFFSET != 0 {
                    let scale = if mode & NANO != 0 { 1 } else { 1000 };
                    if !(0..NS as i64 / scale).contains(&w[10]) {
                        return Err(-22);
                    }
                    let target = i128::from(reported)
                        + i128::from(w[9]) * i128::from(NS)
                        + i128::from(w[10] * scale);
                    if !(0..=i128::from(i64::MAX)).contains(&target) {
                        return Err(-22);
                    }
                    offset = Some(i64::try_from(target - i128::from(now)).map_err(|_| -22isize)?);
                    reported = target as u64;
                }
                if mode & FREQUENCY != 0 {
                    next.freq = w[2].clamp(-TOLERANCE, TOLERANCE);
                }
                if mode & MAXERROR != 0 {
                    next.maxerror = w[3];
                }
                if mode & ESTERROR != 0 {
                    next.esterror = w[4];
                }
                if mode & TIMECONST != 0 {
                    next.constant = w[6].clamp(0, 10);
                }
            }
            *self = next;
        }
        w.fill(0);
        w[0] = mode;
        // Ordinary queries report the PLL offset. Only the two legacy
        // operations return the outstanding single-shot delta.
        if matches!(mode, READ | SINGLE) {
            w[1] = remaining / 1000;
        }
        w[2] = self.freq;
        w[3] = self.maxerror;
        w[4] = self.esterror;
        w[5] = UNSYNC | if self.nano { STA_NANO } else { 0 };
        w[6] = self.constant;
        w[7] = precision;
        w[8] = TOLERANCE;
        w[9] = (reported / NS) as i64;
        w[10] = ((reported % NS) / if self.nano { 1 } else { 1000 }) as i64;
        w[11] = self.tick;
        w[20] = self.tai;
        Ok(offset)
    }
}

#[cfg(not(test))]
static mut CLOCK: Clock = Clock::NEW;

#[cfg(not(test))]
pub(crate) fn tai(wall: u64) -> u64 {
    // SAFETY: the suite is single-hart, and no IRQ handler adjusts CLOCK.
    wall.saturating_add(unsafe { CLOCK.tai } as u64 * NS)
}

#[cfg(not(test))]
pub(crate) fn counter_delay(ns: u64) -> u64 {
    // SAFETY: same single-hart ownership as disciplined().
    unsafe { CLOCK.counter_delay(ns) }
}

#[cfg(not(test))]
pub(crate) fn disciplined(raw: u64) -> u64 {
    // SAFETY: suite code runs on one hart with no interrupt-side writers.
    unsafe { CLOCK.time(raw) }
}

#[cfg(not(test))]
pub(crate) fn adjust(
    address: usize,
    allowed: bool,
    load: impl FnOnce(usize, &mut [u8]) -> Result<(), isize>,
    store: impl FnOnce(usize, &[u8]) -> Result<(), isize>,
) -> Result<isize, isize> {
    let mut wire = [0u8; WORDS * 8];
    load(address, &mut wire)?;
    let mut words = wire
        .as_chunks::<8>()
        .0
        .first_chunk::<WORDS>()
        .unwrap()
        .map(i64::from_le_bytes);
    // SAFETY: PLV3 is stopped. No shared borrow spans a user copy.
    let mut candidate = unsafe { CLOCK };
    let raw = crate::la::rtc::rtc_nanoseconds().ok_or(-5isize)?;
    let precision = crate::la::rtc::unix_resolution_nanoseconds().div_ceil(1000);
    let offset = candidate.update(
        &mut words,
        allowed,
        raw,
        precision as i64,
        crate::linux_realtime::adjust,
    )?;
    for (out, word) in wire.as_chunks_mut::<8>().0.iter_mut().zip(words) {
        out.copy_from_slice(&word.to_le_bytes());
    }
    store(address, &wire)?;
    // SAFETY: commit only after a successful copy out on the same hart.
    unsafe { CLOCK = candidate };
    if let Some(offset) = offset {
        crate::linux_realtime::commit_offset(raw, offset);
    }
    Ok(5) // TIME_ERROR: no external synchronization source.
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::convert::identity;

    #[test]
    fn counter_delay_tracks_rate_and_saturates() {
        let mut c = Clock::NEW;
        assert_eq!(c.counter_delay(NS), NS);
        c.tick = 9000;
        assert_eq!(c.counter_delay(900_000_000), NS);
        assert_eq!(c.counter_delay(u64::MAX), u64::MAX);
        c.tick = 11000;
        assert_eq!(c.counter_delay(1_100_000_000), NS);
        c.freq = -TOLERANCE;
        assert_eq!(c.counter_delay(1_099_500_000), NS);
        c.phase = 10_000_000;
        assert_eq!(c.counter_delay(1_100_000_000), NS);
    }

    #[test]
    fn pll_offset_is_separate_from_single_shot_slew() {
        let mut clock = Clock::NEW;
        let mut w = [0; WORDS];
        w[0] = SINGLE;
        w[1] = 3000;
        clock.update(&mut w, true, NS, 31, identity).unwrap();
        w[0] = OFFSET;
        w[1] = 12_000;
        clock.update(&mut w, true, 2 * NS, 31, identity).unwrap();
        assert_eq!(w[1], 0); // no PLL
        w[0] = READ;
        clock.update(&mut w, false, 3 * NS, 31, identity).unwrap();
        assert_eq!(w[1], 2000);
    }

    #[test]
    fn restore_microsecond_parameters_after_a_rate_change() {
        let mut clock = Clock::NEW;
        let mut saved = [0; WORDS];
        clock.update(&mut saved, false, NS, 31, identity).unwrap();
        let mut other = saved;
        other[0] = TICK;
        other[11] += 10;
        clock.update(&mut other, true, NS, 31, identity).unwrap();
        saved[0] = OFFSET | FREQUENCY | MAXERROR | ESTERROR | STATUS | TIMECONST | TICK | MICRO;
        clock
            .update(&mut saved, true, 2 * NS, 31, identity)
            .unwrap();
        assert_eq!(clock.time(3 * NS) - clock.time(2 * NS), NS);
    }

    #[test]
    fn query_masks_padding_and_reports_the_set_wall_clock() {
        let mut clock = Clock::NEW;
        let mut query = [-1; WORDS];
        query[0] = 0xFFFF_0000_i64 << 32;
        assert_eq!(
            clock.update(&mut query, false, NS, 31, |t| t + 2 * NS),
            Ok(None)
        );
        assert_eq!(query[5], UNSYNC);
        assert_eq!(query[9..12], [3, 0, NOMINAL]);
        assert!(query[12..].iter().all(|v| *v == 0));
        query[0] = OFFSET | FREQUENCY | MAXERROR | ESTERROR | STATUS | TIMECONST | TICK;
        query[2] = i64::MAX;
        query[3] = 120;
        query[4] = 40;
        assert_eq!(clock.update(&mut query, true, NS, 31, identity), Ok(None));
        assert_eq!(query[2..5], [TOLERANCE, 120, 40]);
        assert_eq!(clock.time(2 * NS), 2 * NS + 500_000);
    }

    #[test]
    fn tai_and_wall_steps_preserve_rate_and_reject_invalid_fractions() {
        let mut clock = Clock::NEW;
        let mut w = [0; WORDS];
        w[0] = TAI | NANO | SETOFFSET | TICK;
        w[6] = 37;
        w[9] = -1;
        w[10] = 250_000_000;
        w[11] = 11000;
        assert_eq!(clock.update(&mut w, false, NS, 31, identity), Err(-1));
        let delta = clock.update(&mut w, true, NS, 31, |t| t + 2 * NS).unwrap();
        assert_eq!(delta, Some(1_250_000_000));
        assert_eq!([w[9], w[10], w[20]], [2, 250_000_000, 37]);
        assert_eq!(w[5] & STA_NANO, STA_NANO);
        assert_eq!(clock.time(2 * NS), NS + 1_100_000_000);
        w[0] = TAI | SETOFFSET | MICRO;
        w[6] = 12;
        w[10] = 1_000_000;
        assert_eq!(clock.update(&mut w, true, 2 * NS, 31, identity), Err(-22));
        assert_eq!(clock.tai, 37);
        assert!(clock.nano);
        w[0] = MICRO | SETOFFSET;
        w[9] = 0;
        w[10] = 500;
        assert_eq!(
            clock.update(&mut w, true, 2 * NS, 31, identity),
            Ok(Some(500_000))
        );
        assert_eq!([w[9], w[10], w[20]], [2, 100_500, 37]);
    }

    #[test]
    fn rate_changes_are_continuous_and_queries_do_not_rebase() {
        let mut clock = Clock::NEW;
        let mut words = [0; WORDS];
        words[0] = TICK | FREQUENCY;
        words[2] = 100 << 16;
        words[11] = 10_001;
        clock.update(&mut words, true, NS, 31, identity).unwrap();
        assert_eq!(clock.time(NS), NS);
        assert_eq!(clock.time(2 * NS), 2 * NS + 200_000);
        let mut query = [0; WORDS];
        clock
            .update(&mut query, false, 2 * NS, 31, identity)
            .unwrap();
        assert_eq!(query[9..12], [2, 200, 10_001]);
        assert_eq!(query[2], 100 << 16);
        assert_eq!(clock.time(3 * NS), 3 * NS + 400_000);
    }

    #[test]
    fn failed_requests_leave_previous_parameters_intact() {
        let mut clock = Clock::NEW;
        for (mode, tick, privileged, errno) in [
            (TICK, 9_999, false, -1),
            (TICK, 8_999, true, -22),
            (TICK, 11_001, true, -22),
            (0x8000, 0, true, -22),
            (0x8002, 0, true, -22),
            (0x200, 0, true, -95),
        ] {
            let mut words = [0; WORDS];
            words[0] = mode;
            words[11] = tick;
            assert_eq!(
                clock.update(&mut words, privileged, NS, 31, identity),
                Err(errno)
            );
        }
        assert_eq!(clock.time(3 * NS), 3 * NS);
    }

    #[test]
    fn negative_single_shot_is_bounded_and_can_be_cancelled() {
        let mut clock = Clock::NEW;
        let mut words = [0; WORDS];
        words[0] = SINGLE;
        words[1] = -1500;
        clock.update(&mut words, true, NS, 31, identity).unwrap();
        assert_eq!(words[1], 0);
        assert_eq!(clock.time(2 * NS), 2 * NS - 500_000);
        words[0] = READ;
        clock
            .update(&mut words, false, 2 * NS, 31, identity)
            .unwrap();
        assert_eq!(words[1], -1000);
        assert_eq!(clock.time(6 * NS), 6 * NS - 1_500_000);
        words[0] = SINGLE;
        words[1] = 0;
        clock
            .update(&mut words, true, 2 * NS, 31, identity)
            .unwrap();
        assert_eq!(words[1], -1000);
        assert_eq!(clock.time(6 * NS), 6 * NS - 500_000);
    }
}
