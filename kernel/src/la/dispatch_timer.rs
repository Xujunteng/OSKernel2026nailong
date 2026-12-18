// SPDX-License-Identifier: GPL-3.0-only
//! One owner per single-hart suite run. The constant counter and the timer
//! use the same tick rate. PLV0 keeps interrupts masked while dispatching.
use super::{MAX_TICKS, arm, stop, ticks};

#[derive(Default)]
pub(crate) struct DispatchTimer {
    armed_until: Option<u64>,
}

impl DispatchTimer {
    /// Reuse the running one-shot only for the same, still-future deadline.
    /// The scheduler still recomputes deadlines after every trap. In
    /// particular, a newly runnable peer can shorten a long sleep deadline.
    pub(crate) fn arm_until(&mut self, deadline: u64) {
        let now = ticks();
        if self.armed_until == Some(deadline) && now < deadline {
            return;
        }
        self.cancel();
        let remaining = deadline.saturating_sub(now).min(MAX_TICKS as u64);
        // arm rounds up to a nonzero hardware interval. Never associate a
        // clamped interval with a later deadline that it cannot cover.
        arm(remaining as usize);
        self.armed_until = Some(now + remaining);
    }

    /// Acknowledge pending timer interrupts before handing off to IDLE,
    /// replacing a deadline, or leaving the suite.
    pub(crate) fn cancel(&mut self) {
        if self.armed_until.take().is_some() {
            stop();
        }
    }
}

impl Drop for DispatchTimer {
    fn drop(&mut self) {
        self.cancel();
    }
}
