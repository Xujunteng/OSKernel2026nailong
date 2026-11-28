// SPDX-License-Identifier: GPL-3.0-only
//! Constant clock primitives from team A, cd5a56b8ebd3e7a0eaad19a8b95b24f3a22cb169.
use core::arch::asm;

pub fn frequency() -> Option<u64> {
    let crystal: u64;
    let ratio: u64;
    // SAFETY: CPUCFG only reads the CPU's constant-clock parameters.
    unsafe {
        asm!("cpucfg {value}, {index}", value = out(reg) crystal, index = in(reg) 4usize, options(nomem, nostack));
        asm!("cpucfg {value}, {index}", value = out(reg) ratio, index = in(reg) 5usize, options(nomem, nostack));
    }
    let multiplier = ratio & 0xffff;
    let divisor = (ratio >> 16) & 0xffff;
    (crystal as u32 as u64 * multiplier)
        .checked_div(divisor)
        .filter(|&frequency| frequency != 0)
}

pub fn ticks() -> u64 {
    let counter;
    // SAFETY: RDTIME reads the architected monotonic counter.
    unsafe {
        asm!("rdtime.d {counter}, $zero", counter = out(reg) counter, options(nomem, nostack))
    }
    counter
}
