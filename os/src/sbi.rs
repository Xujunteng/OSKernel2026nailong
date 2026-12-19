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
#[path = "sbi_alarm.rs"]
mod alarm;

// SAFETY: boot hart only, SIE masked. No scheduler or idle transition
// holds a reference into this cell.
#[cfg(feature = "disk-suite")]
static TIMER: crate::sync::UPSafeCell<alarm::Alarm> =
    unsafe { crate::sync::UPSafeCell::new(alarm::Alarm::NEW) };

#[cfg(feature = "disk-suite")]
pub(crate) fn set_timer_earlier(deadline: usize) {
    if let Some(t) = TIMER
        .exclusive_access()
        .shorten(crate::timer::get_time(), deadline)
    {
        sbi_rt::set_timer(t as _);
    }
}

#[cfg(feature = "disk-suite")]
pub(crate) fn dispatch_timer(deadline: usize, ordinary: bool) {
    if let Some(t) = TIMER
        .exclusive_access()
        .set(crate::timer::get_time(), deadline, ordinary)
    {
        sbi_rt::set_timer(t as _);
    }
}

#[cfg(feature = "disk-suite")]
pub(crate) fn early_timer_irq() -> bool {
    if let Some(t) = TIMER.exclusive_access().early_irq(crate::timer::get_time()) {
        sbi_rt::set_timer(t as _);
        return true;
    }
    false
}

/// Idle sleeps and prearmed wakeups require an exact interrupt.
pub fn set_timer(timer: usize) {
    #[cfg(feature = "disk-suite")]
    dispatch_timer(timer, false);
    #[cfg(not(feature = "disk-suite"))]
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
