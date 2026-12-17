// SPDX-License-Identifier: GPL-3.0-only
//! Estimate how long a one-shot timer takes to wake the idle hart.
//! This never alters a user deadline or a runnable task's scheduling slice.

pub(super) struct IdleLatency {
    estimate: u64,
    peak: u64,
    cap: u64,
}

impl IdleLatency {
    pub(super) fn new(hz: u64) -> Self {
        Self {
            estimate: 0,
            peak: 0,
            // WFI/IDLE can arrive more than half a millisecond late in TCG.
            // Clamp outliers before smoothing, not the user's deadline.
            cap: hz / 4_000 * 3, // up to 750 us
        }
    }

    pub(super) fn arm_at(&self, start: u64, deadline: u64) -> u64 {
        // Keep at least half of even the shortest wait in hardware IDLE.
        // Longer idle intervals had wider wake-up tails in both guests.
        // Spend at most 1/256 of the interval on extra jitter, capped at
        // one observed lag so the entire lead decays on fast hardware.
        let span = deadline.saturating_sub(start);
        let jitter = self.estimate / 4 + self.estimate.min(span / 256);
        let lead = (self.estimate + jitter).max(self.peak).min(self.cap);
        deadline - lead.min(span / 2)
    }

    pub(super) fn observe(&mut self, armed: u64, woke: u64) {
        if let Some(lag) = woke.checked_sub(armed) {
            // Smooth isolated host stalls and ignore spurious early wakes.
            let lag = lag.min(self.cap);
            self.estimate = (self.estimate * 3 + lag) / 4;
            // Host stalls tend to come in bursts. Retain a high sample
            // across a few quieter wakes without adding it to the EWMA.
            // Round the decay up so no permanent polling floor remains.
            self.peak = lag.max(self.peak - self.peak.div_ceil(8));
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
        assert!((9350..10_100).contains(&arm));
        assert_eq!(latency.arm_at(20, 100), 60);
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
