// SPDX-License-Identifier: GPL-3.0-only
//! On the boot hart, an already armed *earlier* interrupt may service a
//! later dispatch deadline. Keep the two times distinct. In particular
//! a replaced quantum is not a reason to preempt the new owner early.

#[derive(Clone, Copy)]
pub(crate) struct Alarm {
    requested: usize,
    armed: usize,
}

impl Alarm {
    pub(crate) const NEW: Self = Self {
        requested: usize::MAX,
        armed: usize::MAX,
    };

    /// Some(t) means an actual SBI call is needed. A fired interrupt
    /// must be acknowledged even when its new deadline is unchanged.
    pub(crate) fn set(&mut self, now: usize, deadline: usize, allow_early: bool) -> Option<usize> {
        self.requested = deadline;
        if now < self.armed && (self.armed == deadline || allow_early && self.armed < deadline) {
            return None;
        }
        self.armed = deadline;
        Some(deadline)
    }

    /// New sleeps, signals and class budgets can shorten a postponed
    /// deadline even when the actual hardware timer is earlier still.
    pub(crate) fn shorten(&mut self, now: usize, deadline: usize) -> Option<usize> {
        if deadline < self.requested {
            return self.set(now, deadline, false);
        }
        None
    }

    pub(crate) fn early_irq(&mut self, now: usize) -> Option<usize> {
        if self.armed < self.requested && now < self.requested {
            self.armed = self.requested;
            return Some(self.requested);
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ping_pong_reuses_an_armed_slice_without_early_preemption() {
        let mut t = Alarm::NEW;
        assert_eq!(t.set(0, 10, true), Some(10));
        assert_eq!(t.set(2, 1000, true), None);
        assert_eq!(t.set(3, 13, true), None);
        assert_eq!(t.early_irq(10), Some(13));
        assert_eq!(t.early_irq(13), None);
        assert_eq!(t.set(13, 13, true), Some(13));
    }

    #[test]
    fn deadlines_are_never_postponed_by_an_earlier_hardware_timer() {
        let mut t = Alarm::NEW;
        t.set(0, 10, true);
        t.set(1, 1000, true);
        assert_eq!(t.shorten(2, 20), Some(20));
        assert_eq!(t.shorten(3, 30), None);
        assert_eq!(t.set(4, 25, true), None);
        assert_eq!(t.shorten(5, 8), Some(8));
        assert_eq!(t.early_irq(8), None);
    }

    #[test]
    fn first_shared_slice_cannot_cancel_a_sleep_irq_on_syscall_return() {
        for now in [4, 5, 6] {
            let mut alarm = Alarm::NEW;
            assert_eq!(alarm.set(0, 5, true), Some(5));
            // The running task has not yielded. Offering a fresh quantum
            // before, at or after the sleeper's deadline must not move it.
            assert_eq!(alarm.shorten(now, now + 10), None);
            assert_eq!((alarm.armed, alarm.requested), (5, 5));
            assert_eq!(alarm.early_irq(now.max(5)), None);
        }
        // Becoming contended well before the next wake still arms a slice.
        let mut alarm = Alarm::NEW;
        alarm.set(0, 100, true);
        assert_eq!(alarm.shorten(1, 11), Some(11));
    }

    #[test]
    fn idle_replaces_the_timer_and_overdue_irqs_run_the_scheduler() {
        let mut t = Alarm::NEW;
        t.set(0, 10, false);
        t.set(1, 11, true);
        assert_eq!(t.early_irq(12), None);
        assert_eq!(t.set(12, 15, true), Some(15));
        assert_eq!(t.set(13, 30, false), Some(30));
        assert_eq!(t.early_irq(30), None);
    }
}
