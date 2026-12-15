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

fn sample() -> Option<(Calendar, u32)> {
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

pub fn init() {
    // SAFETY: preserve other control bits and enable both readout clocks.
    unsafe { write_volatile((BASE + CONTROL) as *mut u32, read(CONTROL) | ENABLE) };
    // Align the free-running counter to a UTC second once at boot. QEMU's
    // TOY subsecond field is always zero. No user syscall waits for this edge.
    let initial = read(CALENDAR);
    let start = read(COUNTER);
    // A stopped oscillator cannot hold up boot. With the normal stable QEMU
    // RTC the first new second arrives within 32768 counter ticks.
    for _ in 0..8_000_000 {
        if read(CALENDAR) != initial {
            if let Some((date, counter)) = sample() {
                let phase = counter.wrapping_sub((date.unix_seconds() as u32).wrapping_mul(HZ));
                COUNTER_OFFSET.store(u64::from(phase), Ordering::Relaxed);
            }
            return;
        }
        if read(COUNTER).wrapping_sub(start) > HZ * 2 {
            break;
        }
        core::hint::spin_loop();
    }
}

/// UTC calendar for RTC_RD_TIME, read directly from the enabled device.
pub fn read_time() -> Option<[u8; 36]> {
    let (date, _) = sample()?;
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
    rtc_nanoseconds().map(crate::linux_realtime::adjust)
}

// The LS7A time-of-year clock and the counter have the same oscillator.
// Use the counter only inside the last sampled calendar second. Fall back
// at both edges (calibration skew), on a stale sample or on counter wrap
// outside the sampled second. A 32-bit counter alone can alias after 36 h.
#[cfg(any(feature = "la-suite", test))]
fn sampled_ns(seconds: u64, offset: u32, counter: u32) -> Option<u64> {
    let first = (seconds as u32).wrapping_mul(HZ).wrapping_add(offset);
    let delta = counter.wrapping_sub(first);
    if !(8..HZ - 8).contains(&delta) {
        return None;
    }
    seconds
        .checked_mul(1_000_000_000)?
        .checked_add(u64::from(delta) * 1_000_000_000 / u64::from(HZ))
}

/// File timestamps read the device counter on every operation without
/// repeatedly decoding an unchanged calendar. Never cache guest adjustments.
#[cfg(feature = "la-suite")]
pub fn file_nanoseconds() -> Option<u64> {
    // One boot hart with interrupts masked throughout the syscall.
    static SECOND: AtomicU64 = AtomicU64::new(0);
    static EXPIRES: AtomicU64 = AtomicU64::new(0);
    let now = super::constant_clock::ticks();
    if now < EXPIRES.load(Ordering::Relaxed)
        && let Some(ns) = sampled_ns(
            SECOND.load(Ordering::Relaxed),
            COUNTER_OFFSET.load(Ordering::Relaxed) as u32,
            read(COUNTER),
        )
    {
        return Some(crate::linux_realtime::adjust(ns));
    }
    let raw = rtc_nanoseconds()?;
    if COUNTER_OFFSET.load(Ordering::Relaxed) != u64::MAX
        && let Some(hz) = super::constant_clock::frequency()
    {
        SECOND.store(raw / 1_000_000_000, Ordering::Relaxed);
        EXPIRES.store(now.saturating_add(hz), Ordering::Relaxed);
    }
    Some(crate::linux_realtime::adjust(raw))
}

pub fn rtc_nanoseconds() -> Option<u64> {
    let (date, counter) = sample()?;
    let seconds = date.unix_seconds();
    let ns = seconds.checked_mul(1_000_000_000)?;
    let Ok(offset) = u32::try_from(COUNTER_OFFSET.load(Ordering::Relaxed)) else {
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

    #[test]
    fn sampled_second_checks_edges_and_handles_wrapped_counter() {
        let second = 1_700_000_000u64;
        let start = u32::MAX - 12;
        let offset = start.wrapping_sub((second as u32).wrapping_mul(HZ));
        let sample = |n| sampled_ns(second, offset, start.wrapping_add(n));
        assert_eq!(sample(0), None);
        assert_eq!(sample(7), None);
        assert_eq!(sample(HZ / 2), Some(second * 1_000_000_000 + 500_000_000));
        assert_eq!(sample(HZ - 8), None);
        assert_eq!(sample(HZ), None);
        assert_eq!(sample(u32::MAX), None);
    }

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
}
