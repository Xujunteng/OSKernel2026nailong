//! Single-hart one-shot timer adapted from team A's #18 (cd5a56b).
use core::arch::asm;

#[cfg(any(
    feature = "la-platform",
    feature = "net-platform",
    feature = "la-suite"
))]
pub use super::constant_clock::{frequency, ticks};

#[cfg(feature = "la-suite")]
#[path = "dispatch_timer.rs"]
mod dispatch_timer;
#[cfg(feature = "la-suite")]
pub(crate) use dispatch_timer::DispatchTimer;

pub(super) const IRQ: usize = 1 << 11;
const MAX_TICKS: usize = (1 << 48) - 4;

pub(super) fn arm(interval: usize) {
    // TCFG.InitVal uses bits 47:2. Round up to a nonzero multiple of four.
    let value = ((interval.clamp(4, MAX_TICKS) + 3) & !3) | 1;
    // SAFETY: only the dispatch path uses the timer. Kernel interrupts stay
    // masked; the suite can leave this one-shot armed between user entries.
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
    // SAFETY: called with kernel IRQs off by the current owner of the one-shot.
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

#[cfg(feature = "la-suite")]
pub(crate) fn idle_until(deadline: u64) {
    let now = super::constant_clock::ticks();
    if deadline > now {
        arm((deadline - now) as usize);
        // CRMD.IE stays clear in PLV0. The enabled timer line wakes IDLE
        // without delivering a kernel exception. The caller checks the clock
        // again after spurious wakes or intervals longer than TCFG can encode.
        unsafe { asm!("idle 0", options(nostack)) };
        stop();
    }
}
