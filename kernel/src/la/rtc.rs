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

fn seconds_since_epoch(year: u32, calendar: u32) -> Option<u64> {
    const MONTH_START: [u32; 12] = [0, 31, 59, 90, 120, 151, 181, 212, 243, 273, 304, 334];
    let leap_years_before = |y: u32| (y - 1) / 4 - (y - 1) / 100 + (y - 1) / 400;
    let month = calendar >> 26;
    let day = (calendar >> 21) & 31;
    if !(1970..=2554).contains(&year) || !(1..=12).contains(&month) || day == 0 {
        return None;
    }
    let leap_day = month > 2 && leap_years_before(year + 1) != leap_years_before(year);
    let days = (year - 1970) * 365 + leap_years_before(year) - leap_years_before(1970)
        + MONTH_START[month as usize - 1]
        + u32::from(leap_day)
        + day
        - 1;
    Some(
        u64::from(days) * 86_400
            + u64::from((calendar >> 16) & 31) * 3600
            + u64::from((calendar >> 10) & 63) * 60
            + u64::from((calendar >> 4) & 63),
    )
}

fn sample() -> Option<(u64, u32)> {
    for _ in 0..8 {
        // The registers do not latch each other. A second transition also
        // covers month and year rollovers, so retry if the calendar changed.
        let calendar = read(CALENDAR);
        let year = 1900u32.checked_add(read(YEAR))?;
        let counter = read(COUNTER);
        if read(CALENDAR) == calendar {
            return Some((seconds_since_epoch(year, calendar)?, counter));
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
            if let Some((seconds, counter)) = sample() {
                let phase = counter.wrapping_sub((seconds as u32).wrapping_mul(HZ));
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

pub fn unix_nanoseconds() -> Option<u64> {
    let (seconds, counter) = sample()?;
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
