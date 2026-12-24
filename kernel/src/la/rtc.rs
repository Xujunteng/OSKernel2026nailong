// SPDX-License-Identifier: GPL-3.0-only
//! QEMU virt LS7A RTC. TOY supplies the UTC calendar (whole seconds) and
//! RTCREAD0 supplies a free-running 32 kHz counter on the same oscillator.
//! Register layout: QEMU v8.2.2 hw/rtc/ls7a_rtc.c and include/hw/pci-host/ls7a.h.
use core::ptr::{read_volatile, write_volatile};
use core::sync::atomic::{AtomicU64, Ordering};

const BASE: usize = 0x100d_0100;
const CALENDAR: usize = 0x2c;
const YEAR: usize = 0x30;
const CONTROL: usize = 0x40;
const COUNTER: usize = 0x68;
const HZ: u32 = 32_768;
const ENABLE: u32 = (1 << 8) | (1 << 11) | (1 << 13);
// u32::MAX is itself a valid phase, so use a wider sentinel.
static COUNTER_OFFSET: AtomicU64 = AtomicU64::new(u64::MAX);

fn read(offset: usize) -> u32 {
    // SAFETY: the single-hart kernel directly maps this device at PLV0.
    unsafe { read_volatile((BASE + offset) as *const u32) }
}

/// One coherent reading of the LS7A time-of-year registers.
struct Calendar {
    year: u32,
    month: u32,
    day: u32,
    hour: u32,
    minute: u32,
    second: u32,
}

impl Calendar {
    fn decode(year: u32, raw: u32) -> Option<Self> {
        let date = Self {
            year,
            month: raw >> 26,
            day: (raw >> 21) & 31,
            hour: (raw >> 16) & 31,
            minute: (raw >> 10) & 63,
            second: (raw >> 4) & 63,
        };
        let days_in_month = match date.month {
            2 => 28 + u32::from(date.is_leap_year()),
            4 | 6 | 9 | 11 => 30,
            1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
            _ => return None,
        };
        ((1970..=i32::MAX as u32).contains(&year)
            && (1..=days_in_month).contains(&date.day)
            && date.hour < 24
            && date.minute < 60
            && date.second < 60)
            .then_some(date)
    }

    fn is_leap_year(&self) -> bool {
        self.year.is_multiple_of(4)
            && (!self.year.is_multiple_of(100) || self.year.is_multiple_of(400))
    }

    /// January 1 is day 1, as in Linux rtc_time64_to_tm's rtc_time.tm_yday.
    fn day_of_year(&self) -> u32 {
        const MONTH_START: [u32; 12] = [0, 31, 59, 90, 120, 151, 181, 212, 243, 273, 304, 334];
        MONTH_START[(self.month - 1) as usize]
            + self.day
            + u32::from(self.month > 2 && self.is_leap_year())
    }

    fn days_since_epoch(&self) -> u64 {
        let leaps_before = |y: u64| (y - 1) / 4 - (y - 1) / 100 + (y - 1) / 400;
        (u64::from(self.year) - 1970) * 365 + leaps_before(u64::from(self.year))
            - leaps_before(1970)
            + u64::from(self.day_of_year() - 1)
    }

    fn unix_seconds(&self) -> u64 {
        self.days_since_epoch() * 86_400
            + u64::from(self.hour * 3600 + self.minute * 60 + self.second)
    }

    fn rtc_time(&self) -> [u8; 36] {
        // Linux UAPI struct rtc_time has nine 32-bit ints. UTC has no DST;
        // the Unix epoch was Thursday (weekday 4 when Sunday is 0).
        let mut bytes = [0; 36];
        for (out, value) in bytes.as_chunks_mut::<4>().0.iter_mut().zip([
            self.second,
            self.minute,
            self.hour,
            self.day,
            self.month - 1,
            self.year - 1900,
            ((self.days_since_epoch() + 4) % 7) as u32,
            self.day_of_year(),
            0,
        ]) {
            out.copy_from_slice(&value.to_le_bytes());
        }
        bytes
    }
}

fn sample(mut read: impl FnMut(usize) -> u32) -> Option<(Calendar, u32)> {
    for _ in 0..8 {
        // The registers do not latch each other. A second transition also
        // covers month and year rollovers, so retry if the calendar changed.
        let calendar = read(CALENDAR);
        let year = 1900u32.checked_add(read(YEAR))?;
        let counter = read(COUNTER);
        if read(CALENDAR) == calendar {
            return Some((Calendar::decode(year, calendar)?, counter));
        }
    }
    None
}

/// Calibrate at a TOY second edge. RDTIME only bounds the wait, never
/// supplies UTC or the fractional part of a timestamp.
fn calibrate(
    frequency: Option<u64>,
    mut ticks: impl FnMut() -> u64,
    mut read: impl FnMut(usize) -> u32,
) -> Option<u32> {
    let hz = frequency.filter(|&hz| hz != 0)?;
    // 用 RDTIME 控制轮询间隔，最多等待两秒。UTC 和亚秒相位仍取自 LS7A 的日历与计数器。
    let timeout = hz.checked_mul(2)?;
    // Poll about every 10 us, less than one LS7A counter tick (30.5 us).
    let spacing = hz.div_ceil(100_000);
    let start = ticks();
    let first = read(COUNTER);
    let mut previous = read(CALENDAR);
    let mut elapsed = 0u64;
    loop {
        let next = elapsed.checked_add(spacing)?;
        // Bound a stalled RDTIME separately. Each successful poll must
        // advance by at least spacing, even if the raw counter wraps.
        elapsed = (0..65_536).find_map(|_| {
            core::hint::spin_loop();
            let now = ticks().wrapping_sub(start);
            (now >= next).then_some(now)
        })?;
        if elapsed >= timeout {
            return None;
        }
        let calendar = read(CALENDAR);
        if calendar != previous {
            let (date, counter) = sample(&mut read)?;
            if counter != first {
                return Some(counter.wrapping_sub((date.unix_seconds() as u32).wrapping_mul(HZ)));
            }
            // An immediate edge may precede the first counter tick. Require
            // evidence of progress before advertising subsecond precision.
            // 日历可能先跨秒而计数尚未推进。继续等下一次边沿，超时则沿用整秒回退。
            previous = calendar;
        }
    }
}

pub fn init() {
    // SAFETY: preserve other control bits and enable both readout clocks.
    unsafe { write_volatile((BASE + CONTROL) as *mut u32, read(CONTROL) | ENABLE) };
    #[cfg(target_arch = "loongarch64")]
    {
        use super::constant_clock::{frequency, ticks};
        let phase = calibrate(frequency(), ticks, read);
        COUNTER_OFFSET.store(phase.map_or(u64::MAX, u64::from), Ordering::Relaxed);
    }
}

/// UTC calendar for RTC_RD_TIME, read directly from the enabled device.
pub fn read_time() -> Option<[u8; 36]> {
    let (date, _) = sample(read)?;
    Some(date.rtc_time())
}

pub fn unix_resolution_nanoseconds() -> u64 {
    if COUNTER_OFFSET.load(Ordering::Relaxed) == u64::MAX {
        1_000_000_000
    } else {
        1_000_000_000u64.div_ceil(u64::from(HZ))
    }
}

#[cfg(feature = "la-suite")]
pub fn unix_nanoseconds() -> Option<u64> {
    disciplined_nanoseconds().map(crate::linux_realtime::adjust)
}

#[cfg(feature = "la-suite")]
pub(crate) fn disciplined_nanoseconds() -> Option<u64> {
    rtc_nanoseconds().map(crate::la_timex::disciplined)
}

pub fn rtc_nanoseconds() -> Option<u64> {
    let (date, counter) = sample(read)?;
    timestamp(
        date.unix_seconds(),
        counter,
        COUNTER_OFFSET.load(Ordering::Relaxed),
    )
}

fn timestamp(seconds: u64, counter: u32, phase: u64) -> Option<u64> {
    let ns = seconds.checked_mul(1_000_000_000)?;
    let Ok(offset) = u32::try_from(phase) else {
        // Whole-second calendar time still works when calibration failed.
        return Some(ns);
    };
    let start = (seconds as u32).wrapping_mul(HZ).wrapping_add(offset);
    // Unsigned wrap handles the 32-bit hardware counter. Clamp possible
    // calibration skew at the second boundary instead of wrapping time back.
    let within_second = (counter.wrapping_sub(start) as i32).clamp(0, HZ as i32 - 1);
    ns.checked_add(within_second as u64 * 1_000_000_000 / u64::from(HZ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn toy(month: u32, day: u32, hour: u32, minute: u32, second: u32) -> u32 {
        month << 26 | day << 21 | hour << 16 | minute << 10 | second << 4
    }

    #[test]
    fn calendar_and_epoch_agree_on_the_utc_leap_day_and_new_year() {
        for (year, raw, epoch, fields) in [
            (1970, toy(1, 1, 0, 0, 0), 0, [0, 0, 0, 1, 0, 70, 4, 1, 0]),
            (
                1999,
                toy(12, 31, 23, 59, 59),
                946684799,
                [59, 59, 23, 31, 11, 99, 5, 365, 0],
            ),
            (
                2000,
                toy(1, 1, 0, 0, 0),
                946684800,
                [0, 0, 0, 1, 0, 100, 6, 1, 0],
            ),
            (
                2000,
                toy(2, 29, 12, 0, 0),
                951825600,
                [0, 0, 12, 29, 1, 100, 2, 60, 0],
            ),
            (
                2100,
                toy(3, 1, 0, 0, 0),
                4107542400,
                [0, 0, 0, 1, 2, 200, 1, 60, 0],
            ),
        ] {
            let date = Calendar::decode(year, raw).unwrap();
            assert_eq!(date.unix_seconds(), epoch);
            for (bytes, expected) in date.rtc_time().as_chunks::<4>().0.iter().zip(fields) {
                assert_eq!(i32::from_le_bytes(*bytes), expected);
            }
        }
    }

    #[test]
    fn corrupt_calendar_words_are_rejected() {
        for raw in [
            toy(0, 1, 0, 0, 0),
            toy(13, 1, 0, 0, 0),
            toy(1, 0, 0, 0, 0),
            toy(2, 29, 0, 0, 0),
            toy(4, 31, 0, 0, 0),
            toy(12, 1, 24, 0, 0),
            toy(12, 1, 0, 60, 0),
            toy(12, 1, 0, 0, 60),
        ] {
            assert!(Calendar::decode(2100, raw).is_none());
        }
    }

    #[test]
    fn calibrates_on_a_real_edge_across_both_counter_wraps() {
        use core::cell::Cell;
        let tick = Cell::new(0u64);
        let phase = calibrate(
            Some(100_000),
            || {
                let t = tick.get();
                tick.set(t + 1);
                (u64::MAX - 50_000).wrapping_add(t)
            },
            |reg| {
                let t = tick.get() - 1;
                match reg {
                    CALENDAR => toy(1, 1, 0, 0, (t / 100_000) as u32),
                    YEAR => 70,
                    COUNTER => ((t * u64::from(HZ) / 100_000) as u32).wrapping_sub(1),
                    _ => unreachable!(),
                }
            },
        );
        assert_eq!(phase, Some(u32::MAX));
        assert_eq!(tick.get(), 100_001);
    }

    #[test]
    fn invalid_frequency_or_a_stopped_clock_cannot_block_boot() {
        for hz in [None, Some(0), Some(u64::MAX)] {
            assert_eq!(calibrate(hz, || unreachable!(), |_| unreachable!()), None);
        }
        let mut calls = 0;
        let stuck = || {
            calls += 1;
            assert!(calls < 70_000);
            10
        };
        assert_eq!(calibrate(Some(100_000_000), stuck, |_| 0), None);

        // Stop either half of the RTC while RDTIME continues to advance.
        for frozen in [CALENDAR, COUNTER] {
            let t = core::cell::Cell::new(0);
            let phase = calibrate(
                Some(10),
                || {
                    assert!(t.get() <= 20);
                    t.set(t.get() + 1);
                    t.get() - 1
                },
                |reg| {
                    let value = if reg == frozen { 0 } else { t.get() as u32 };
                    match reg {
                        CALENDAR => toy(1, 1, 0, 0, value / 10),
                        YEAR => 70,
                        COUNTER => value,
                        _ => unreachable!(),
                    }
                },
            );
            assert_eq!(phase, None);
            assert_eq!(t.get(), 21);
        }
    }

    #[test]
    fn a_torn_new_year_sample_retries_all_registers() {
        let old = toy(12, 31, 23, 59, 59);
        let new = toy(1, 1, 0, 0, 0);
        let mut values = [old, 99, u32::MAX, new, new, 100, 0, new].into_iter();
        let (date, counter) = sample(|_| values.next().unwrap()).unwrap();
        assert_eq!((date.unix_seconds(), counter), (946684800, 0));
        let mut word = 0;
        assert!(
            sample(|_| {
                word += 1;
                word
            })
            .is_none()
        );
    }

    #[test]
    fn timestamps_clamp_skew_and_keep_whole_seconds_on_failure() {
        let phase = u64::from(u32::MAX);
        assert_eq!(timestamp(0, u32::MAX, phase), Some(0));
        assert_eq!(timestamp(0, 0, phase), Some(30_517));
        assert_eq!(timestamp(0, HZ, phase), Some(999_969_482));
        assert_eq!(timestamp(1, HZ - 2, phase), Some(1_000_000_000));
        assert_eq!(timestamp(1, HZ, phase), Some(1_000_030_517));
        assert_eq!(timestamp(1, HZ, u64::MAX), Some(1_000_000_000));
        assert_eq!(timestamp(u64::MAX, 0, phase), None);
    }
}
