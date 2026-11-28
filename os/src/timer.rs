//! Source: rCore-Tutorial-v3/ch5@a55bd5598a19cd5878af9bd8211540cff48dd4d1, GPL-3.0.
//! Imported/adapted 2026-11-17; modification details in THIRD_PARTY.md.
//! RISC-V timer-related functionality

use crate::device_tree::clock_freq;
use crate::sbi::set_timer;
use riscv::register::time;

const TICKS_PER_SEC: usize = 100;
const MSEC_PER_SEC: usize = 1000;
/// Get the number of ticks per second from the boot device tree.
pub fn frequency() -> usize {
    clock_freq()
}
///get current time
pub fn get_time() -> usize {
    time::read()
}
/// Get current time in milliseconds, rounded down.
pub fn get_time_ms() -> usize {
    ((get_time() as u128 * MSEC_PER_SEC as u128) / clock_freq() as u128) as usize
}
/// Absolute timer deadline for a newly dispatched task's time slice.
pub(crate) fn slice_deadline() -> usize {
    get_time().saturating_add((frequency() / TICKS_PER_SEC).max(1))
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
    set_timer(slice_deadline());
}
