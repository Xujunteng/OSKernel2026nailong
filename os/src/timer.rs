//! Source: rCore-Tutorial-v3/ch5@a55bd5598a19cd5878af9bd8211540cff48dd4d1, GPL-3.0.
//! Imported/adapted 2026-11-17; modification details in THIRD_PARTY.md.
//! RISC-V timer-related functionality

use crate::device_tree::clock_freq;
use riscv::register::time;

/// Scheduler tick rate used for time slices and coarse clock resolution.
pub(crate) const TICKS_PER_SEC: usize = 100;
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
pub(crate) fn rtc_ns() -> u64 {
    let base = crate::board::register(crate::board::GOLDFISH_RTC_BASE) as *const u32;
    // Reading TIME_LOW latches TIME_HIGH on the device. Both words are in
    // the board's supervisor MMIO mapping; order the two device reads.
    unsafe {
        let low = base.read_volatile();
        core::arch::asm!("fence i, i", options(nostack));
        let high = base.wrapping_add(1).read_volatile();
        (u64::from(high) << 32) | u64::from(low)
    }
}
/// Guest wall time, independent of the device RTC and scheduler tick counter.
#[cfg(feature = "disk-suite")]
pub(crate) fn realtime_ns() -> u64 {
    crate::linux_realtime::adjust(rtc_ns())
}
#[cfg(all(feature = "timer-platform", not(feature = "disk-suite")))]
pub(super) fn verify_sleep_once() {
    use core::sync::atomic::{AtomicBool, Ordering};
    static VERIFIED: AtomicBool = AtomicBool::new(false);
    if VERIFIED.swap(true, Ordering::Relaxed) {
        return;
    }
    let start = get_time();
    let frequency = frequency();
    let deadline = start + (frequency / 500).max(1);
    crate::task::sleep_until(deadline);
    let woke = get_time();
    assert!(woke >= deadline);
    println!(
        "[rv-timer] slept_ticks={} frequency={}",
        woke - start,
        frequency
    );
}

#[cfg(all(feature = "timer-platform", not(feature = "disk-suite")))]
mod wait_probe {
    use crate::task::{WaitQueue, current_task};
    use core::sync::atomic::{AtomicUsize, Ordering};

    lazy_static::lazy_static! {
        static ref QUEUE: WaitQueue = WaitQueue::new();
    }
    static CHILD: AtomicUsize = AtomicUsize::new(0);

    pub(crate) fn after_fork(result: isize) {
        if result <= 0 || current_task().unwrap().getpid() != 1 {
            return;
        }
        let child = result as usize;
        if CHILD
            .compare_exchange(0, child, Ordering::Relaxed, Ordering::Relaxed)
            .is_ok()
        {
            QUEUE.park_if(|| CHILD.load(Ordering::Relaxed) == child);
            assert_eq!(CHILD.load(Ordering::Relaxed), usize::MAX);
            println!("[rv-wait] parent=1 child={} resumed=1", child);
            if option_env!("CH5_INIT_APP") == Some("rv_timer_busy") {
                let frequency = super::frequency();
                let requested = frequency / 500;
                let start = super::get_time();
                crate::task::sleep_until(start + requested);
                println!(
                    "[rv-short-sleep] elapsed={} requested={} frequency={}",
                    super::get_time() - start,
                    requested,
                    frequency
                );
            }
        }
    }

    pub(crate) fn on_return() {
        let child = CHILD.load(Ordering::Relaxed);
        if child != 0 && child != usize::MAX && current_task().unwrap().getpid() == child {
            CHILD.store(usize::MAX, Ordering::Relaxed);
            assert!(QUEUE.wake_one());
            assert!(!QUEUE.wake_one());
        }
    }
}

#[cfg(all(feature = "timer-platform", not(feature = "disk-suite")))]
pub(crate) use wait_probe::{after_fork, on_return};
