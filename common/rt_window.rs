// SPDX-License-Identifier: GPL-3.0-only
//! Single-hart FIFO bandwidth. Sleeping must not consume the budget or
//! delay the next periodic wakeup merely because of its wall-clock phase.

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum RtPhase {
    Realtime,
    LocalOrdinary,
    GlobalOrdinary,
}

pub(crate) struct RtWindow {
    pub period: u64,
    pub end: u64,
    budget: u64,
    used: u64,
    since: Option<u64>,
}

impl RtWindow {
    pub fn new(now: u64, hz: u64, tenths: u64) -> Self {
        let period = (hz / 50).max(20);
        Self {
            period,
            end: now.saturating_add(period),
            budget: period * tenths / 10,
            used: 0,
            since: None,
        }
    }

    // Account once when the current dispatch ends or changes policy. A
    // delayed timer may cross several periods. Only charge the overlap with
    // this one, without accumulating debt from earlier periods.
    pub fn running(&mut self, now: u64, fifo: bool) {
        if now >= self.end {
            self.end = now.saturating_add(self.period - (now - self.end) % self.period);
            self.used = 0;
        }
        // since 记录上一次开始计费的时刻。跨窗口时只扣本窗口内的重叠部分，
        // 再按新的调度状态决定是否继续计费，避免把睡眠时间算入实时预算。
        if let Some(start) = self.since {
            self.used += now.saturating_sub(start.max(self.end - self.period));
        }
        self.since = fifo.then_some(now);
    }

    /// A dispatch and a timer round trip may cost more than the time left.
    /// Allow one short tail (at most 125 us), charged to the RT class, and
    /// never cross another timer, the case limit or a class boundary.
    pub fn near(&self, now: u64, wake: u64, stop: u64) -> bool {
        let (phase, boundary) = self.phase(now);
        phase == RtPhase::Realtime
            && wake > now
            && wake - now <= self.period / 160
            && wake < stop.min(boundary)
    }

    /// 同时返回当前调度阶段和下次需要重新判断的时刻。计算时把尚未结束的
    /// 运行区间计入预算，避免每次查询都从上一次记账点重新获得一段时间。
    pub fn phase(&self, now: u64) -> (RtPhase, u64) {
        let elapsed = self.since.map_or(0, |start| now.saturating_sub(start));
        let left = self.budget.saturating_sub(self.used + elapsed);
        let global = self.end - self.period / 10;
        if left > 0 {
            (RtPhase::Realtime, now.saturating_add(left).min(self.end))
        } else if now < global {
            (RtPhase::LocalOrdinary, global)
        } else {
            (RtPhase::GlobalOrdinary, self.end)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dispatch_guard_preserves_competing_deadlines_and_budget() {
        let mut window = RtWindow::new(0, 1_000_000, 7);
        assert!(window.near(800, 925, 930));
        assert!(!window.near(800, 926, 930));
        assert!(!window.near(800, 925, 925));
        assert!(!window.near(800, 800, 930));
        window.running(0, true);
        assert!(!window.near(13_990, 14_000, 20_000));
        window.running(14_005, false);
        assert!(!window.near(14_005, 14_010, 20_000));
        assert!(!window.near(19_999, 20_001, 21_000));
    }

    #[test]
    fn idle_time_does_not_throttle_a_new_wakeup() {
        let mut b = RtWindow::new(0, 1_000_000, 7);
        b.running(200, true);
        b.running(300, false);
        assert_eq!(b.phase(19_100), (RtPhase::Realtime, 20_000));
        b.running(19_100, true);
        b.running(20_300, false);
        assert_eq!(b.phase(20_500), (RtPhase::Realtime, 34_200));
    }

    #[test]
    fn continuous_and_fragmented_fifo_leave_ordinary_turns() {
        for share in [7, 8] {
            let mut b = RtWindow::new(500, 1_000_000, share);
            let limit = share * 2000;
            b.running(500, true);
            b.running(5000, true);
            assert_eq!(b.phase(5100), (RtPhase::Realtime, 500 + limit));
            b.running(500 + limit, false);
            assert_eq!(b.phase(500 + limit), (RtPhase::LocalOrdinary, 18_500));
            assert_eq!(b.phase(18_500), (RtPhase::GlobalOrdinary, 20_500));
            b.running(40_500, true);
            b.running(41_000, false);
            b.running(41_100, true);
            assert_eq!(b.phase(40_600 + limit).0, RtPhase::LocalOrdinary);
            assert_eq!(b.phase(59_000).0, RtPhase::GlobalOrdinary);
        }
    }

    #[test]
    fn long_runnable_or_blocked_intervals_do_not_accumulate_debt() {
        let mut b = RtWindow::new(100, 1_000_000, 8);
        b.running(200, true);
        b.running(1_019_100, false);
        assert_eq!(b.phase(1_019_100).0, RtPhase::GlobalOrdinary);
        b.running(2_019_000, true);
        assert_eq!(b.phase(2_019_000), (RtPhase::Realtime, 2_020_100));
    }
}
