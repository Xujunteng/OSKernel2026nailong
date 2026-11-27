//! Source: rCore-Tutorial-v3/ch5@a55bd5598a19cd5878af9bd8211540cff48dd4d1, GPL-3.0.
//! Imported/adapted 2026-11-17; modification details in THIRD_PARTY.md.
//! RISC-V timer-related functionality

use crate::device_tree::clock_freq;
use crate::sbi::set_timer;
use riscv::register::time;

const TICKS_PER_SEC: usize = 100;
const MSEC_PER_SEC: usize = 1000;
///get current time
pub fn get_time() -> usize {
    time::read()
}
/// get current time in microseconds
pub fn get_time_ms() -> usize {
    time::read() / (clock_freq() / MSEC_PER_SEC)
}
/// Read nanoseconds since the Unix epoch from QEMU virt's Goldfish RTC.
#[cfg(feature = "disk-suite")]
pub(crate) fn realtime_ns() -> u64 {
    let base = crate::board::GOLDFISH_RTC_BASE as *const u32;
    // Reading TIME_LOW latches TIME_HIGH on the device. Both words are in
    // the board's supervisor MMIO mapping; order the two device reads.
    unsafe {
        let low = base.read_volatile();
        core::arch::asm!("fence i, i", options(nostack));
        let high = base.wrapping_add(1).read_volatile();
        (u64::from(high) << 32) | u64::from(low)
    }
}
/// set the next timer interrupt
pub fn set_next_trigger() {
    set_timer(get_time() + clock_freq() / TICKS_PER_SEC);
}
