// SPDX-License-Identifier: GPL-3.0-only
//! Constant clock primitives from team A, cd5a56b8ebd3e7a0eaad19a8b95b24f3a22cb169.
use core::arch::asm;

fn cpu_config(index: usize) -> u64 {
    let value: u64;
    // SAFETY: CPUCFG only reads the processor configuration register.
    unsafe {
        asm!("cpucfg {value}, {index}", value = out(reg) value, index = in(reg) index, options(nomem, nostack));
    }
    value
}

pub fn frequency() -> Option<u64> {
    let crystal = cpu_config(4) as u32;
    let ratio = cpu_config(5);
    let multiplier = ratio & 0xffff;
    let divisor = (ratio >> 16) & 0xffff;
    (u64::from(crystal) * multiplier)
        .checked_div(divisor)
        .filter(|&frequency| frequency != 0)
}

#[cfg(feature = "la-suite")]
pub(crate) fn write_cpuinfo(out: &mut impl core::fmt::Write) -> core::fmt::Result {
    writeln!(out, "processor\t\t: 0\nCPU Family\t\t: LoongArch")?;
    writeln!(out, "CPU Revision\t\t: 0x{:08x}", cpu_config(0) as u32)?;
    if let Some(hz) = frequency() {
        writeln!(out, "Constant timer frequency\t: {hz}")?;
    }
    writeln!(out)
}

pub fn ticks() -> u64 {
    let counter;
    // SAFETY: RDTIME reads the architected monotonic counter.
    unsafe {
        asm!("rdtime.d {counter}, $zero", counter = out(reg) counter, options(nomem, nostack))
    }
    counter
}
