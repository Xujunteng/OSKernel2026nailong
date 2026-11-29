//! Source: rCore-Tutorial-v3/ch5@a55bd5598a19cd5878af9bd8211540cff48dd4d1, GPL-3.0.
//! Imported/adapted 2026-11-17; modification details in THIRD_PARTY.md.
//! SBI call wrappers
#![allow(unused)]

/// use sbi call to putchar in console (qemu uart handler)
pub fn console_putchar(c: usize) {
    #[allow(deprecated)]
    sbi_rt::legacy::console_putchar(c);
}

/// use sbi call to getchar from console (qemu uart handler)
pub fn console_getchar() -> usize {
    #[allow(deprecated)]
    sbi_rt::legacy::console_getchar()
}

#[cfg(feature = "disk-suite")]
use core::sync::atomic::{AtomicUsize, Ordering};
#[cfg(feature = "disk-suite")]
static PROGRAMMED: AtomicUsize = AtomicUsize::new(usize::MAX);

/// Arming an interval timer in a syscall must not postpone the active time slice.
#[cfg(feature = "disk-suite")]
pub(crate) fn set_timer_earlier(deadline: usize) {
    if deadline < PROGRAMMED.load(Ordering::Relaxed) {
        set_timer(deadline);
    }
}

/// use sbi call to set timer
pub fn set_timer(timer: usize) {
    #[cfg(feature = "disk-suite")]
    PROGRAMMED.store(timer, Ordering::Relaxed);
    sbi_rt::set_timer(timer as _);
}

/// use sbi call to shutdown the kernel
pub fn shutdown(failure: bool) -> ! {
    use sbi_rt::{NoReason, Shutdown, SystemFailure, system_reset};
    if !failure {
        system_reset(Shutdown, NoReason);
    } else {
        system_reset(Shutdown, SystemFailure);
    }
    unreachable!()
}
