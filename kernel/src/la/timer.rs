//! Boot-hart constant timer, for bounded intervals of PLV3 execution.
use core::arch::asm;

pub(super) const IRQ: usize = 1 << 11;
const MAX_TICKS: usize = (1 << 48) - 4;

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

#[cfg_attr(
    not(any(feature = "la-platform", feature = "net-platform")),
    allow(dead_code)
)]
pub fn ticks() -> u64 {
    let counter;
    // SAFETY: RDTIME reads the architected monotonic counter.
    unsafe {
        asm!("rdtime.d {counter}, $zero", counter = out(reg) counter, options(nomem, nostack))
    }
    counter
}

pub(super) fn arm(interval: usize) {
    // TCFG.InitVal uses bits 47:2. Round up to a nonzero multiple of four.
    let value = ((interval.clamp(4, MAX_TICKS) + 3) & !3) | 1;
    // SAFETY: only the dispatch path uses the timer. Kernel interrupts stay
    // masked; ECFG's timer line is enabled only for this dispatch.
    unsafe {
        asm!(
            "csrwr {clear}, 0x44",
            "csrxchg {mask}, {timer}, 0x04",
            "csrwr {value}, 0x41",
            clear = inout(reg) 1usize => _,
            mask = inout(reg) IRQ => _,
            timer = in(reg) IRQ,
            value = inout(reg) value => _,
            options(nostack),
        );
    }
}

pub(super) fn stop() {
    // SAFETY: called with kernel IRQs off immediately after user trap entry.
    unsafe {
        asm!(
            "csrwr $zero, 0x41",
            "csrwr {clear}, 0x44",
            "csrxchg $zero, {timer}, 0x04",
            clear = inout(reg) 1usize => _,
            timer = in(reg) IRQ,
            options(nostack),
        );
    }
}
