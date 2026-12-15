// SPDX-License-Identifier: GPL-3.0-only
//! Estimate how long a one-shot timer takes to wake the idle hart.
//! This never alters a user deadline or a runnable task's scheduling slice.

pub(super) struct IdleLatency {
    estimate: u64,
    cap: u64,
}

impl IdleLatency {
    pub(super) fn new(hz: u64) -> Self {
        Self {
            estimate: 0,
            cap: hz / 4000, // At most 250 us of final polling.
        }
    }

    pub(super) fn arm_at(&self, start: u64, deadline: u64) -> u64 {
        // Keep at least 7/8 of even the shortest wait in hardware IDLE.
        deadline - self.estimate.min(deadline.saturating_sub(start) / 8)
    }

    pub(super) fn observe(&mut self, armed: u64, woke: u64) {
        if let Some(lag) = woke.checked_sub(armed) {
            // Smooth isolated host stalls and ignore spurious early wakes.
            self.estimate = (self.estimate * 3 + lag.min(self.cap)) / 4;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn idle_lead_is_bounded_even_after_a_large_stall() {
        let mut latency = IdleLatency::new(1_000_000);
        assert_eq!(latency.arm_at(50, 750), 750);
        for _ in 0..50 {
            latency.observe(100, u64::MAX);
        }
        let arm = latency.arm_at(100, 10_100);
        assert!((9850..10_100).contains(&arm));
        assert_eq!(latency.arm_at(20, 100), 90);
        assert_eq!(latency.arm_at(100, 101), 101);
        assert_eq!(latency.arm_at(200, 100), 100);
        latency.observe(arm, arm - 1);
        assert_eq!(latency.arm_at(100, 10_100), arm);
        for _ in 0..50 {
            latency.observe(100, 100);
        }
        assert_eq!(latency.arm_at(100, 10_100), 10_100);
    }
}
