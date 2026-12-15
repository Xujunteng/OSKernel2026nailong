// SPDX-License-Identifier: GPL-3.0-only
//! Timing policy for an ordinary task waiting alone on the boot hart.
#[derive(Default)]
pub(crate) struct IdleTimer {
    estimate: usize,
}

impl IdleTimer {
    pub(crate) fn arm(&self, now: usize, deadline: usize, other: usize) -> Option<usize> {
        if now >= deadline || deadline >= other {
            return None;
        }
        // Leave at least two thirds of even a short wait to the hardware.
        Some(deadline - self.estimate.min((deadline - now) / 3))
    }

    pub(crate) fn observe(&mut self, armed: usize, returned: usize, hz: usize) {
        // Smooth the observed WFI + timer restore delay. Ignore spurious
        // wakes and cap each sample at 400 us even if the host stalls.
        if let Some(lag) = returned.checked_sub(armed) {
            // Allow half a sample of headroom for variation between wakes.
            let sample = lag.saturating_add(lag / 2).min(hz / 2500);
            self.estimate = (self.estimate * 3 + sample) / 4;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn never_displace_an_earlier_or_equal_event() {
        let timer = IdleTimer::default();
        assert_eq!(timer.arm(1, 10, 10), None);
        assert_eq!(timer.arm(1, 11, 10), None);
        assert_eq!(timer.arm(10, 10, 20), None);
        assert_eq!(timer.arm(10, usize::MAX, usize::MAX), None);
    }

    #[test]
    fn adapt_without_paying_for_a_host_stall_on_every_short_wait() {
        let mut timer = IdleTimer::default();
        assert_eq!(timer.arm(100, 1100, 2000), Some(1100));
        timer.observe(1100, 1300, 1_000_000);
        assert_eq!(timer.arm(100, 1100, 2000), Some(1025));
        timer.observe(1100, 900, 1_000_000);
        assert_eq!(timer.arm(100, 1100, 2000), Some(1025));
        for _ in 0..50 {
            timer.observe(1, usize::MAX, 1_000_000);
        }
        assert_eq!(timer.arm(100, 130, 200), Some(120));
        assert!(timer.arm(0, 4000, 5000).unwrap() >= 3600);
        assert_eq!(timer.arm(3, 4, 6), Some(4));
    }
}
