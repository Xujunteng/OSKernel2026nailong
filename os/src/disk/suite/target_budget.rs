// SPDX-License-Identifier: GPL-3.0-only
//! One bounded deadline per supervised shell child. Track TGIDs across exec,
//! setsid and reparenting. Threads share their process's signal and lifetime.
use alloc::vec::Vec;

// Direct children only. Threads, grandchildren and occasional bursts do
// not consume the leader's sustained process-creation allowance.
#[derive(Default)]
struct ForkWindow {
    first: u64,
    last: u64,
    count: u32,
    window_start: u64,
    retired: u32,
    completed: u32,
    busy_windows: u8,
}

impl ForkWindow {
    fn record(&mut self, now: u64, hz: u64) -> bool {
        if self.count == 0 || now < self.last || now - self.last > hz / 3 {
            *self = Self {
                first: now,
                window_start: now,
                ..Self::default()
            };
        } else if now - self.window_start >= hz {
            // Count actual exits in consecutive windows. A large initial
            // burst, slow replenishment, and a pool of live workers are
            // different from continuously replacing short-lived children.
            if self.retired >= 32 {
                self.busy_windows = self.busy_windows.saturating_add(1);
            } else {
                self.busy_windows = 0;
                self.completed = 0;
            }
            self.window_start = now;
            self.retired = 0;
        }
        self.last = now;
        self.count = self.count.saturating_add(1);
        self.busy_windows >= 3 && self.completed >= 128
    }

    fn retire(&mut self, born: u64, hz: u64) {
        // An overlapping long-lived child (e.g. a shell's alarm helper)
        // protects the cleanup phase too. Use the last observed fork as
        // a lower bound on its lifetime, without a clock read on exit.
        if self.last.saturating_sub(born) >= hz {
            *self = Self::default();
        } else if born >= self.first {
            self.retired = self.retired.saturating_add(1);
            self.completed = self.completed.saturating_add(1);
        }
    }
}

struct Member {
    born: u64,
    forks: ForkWindow,
    pid: usize,
    root: bool,
    direct: bool,
    job: u64,
    deadline: u64,
    hard_stop: u64,
    signalled: bool,
}

pub(crate) struct TargetBudget {
    shell: usize,
    hz: u64,
    limit: u64,
    idle_limit: u64,
    sequence: u64,
    members: Vec<Member>,
}

impl TargetBudget {
    pub(crate) const fn new() -> Self {
        Self {
            shell: 0,
            hz: 0,
            limit: 0,
            idle_limit: 0,
            sequence: 0,
            members: Vec::new(),
        }
    }

    pub(crate) fn start(&mut self, shell: usize, hz: u64, seconds: u64) {
        self.shell = shell;
        self.hz = hz;
        self.limit = hz.saturating_mul(seconds);
        // Cover finite sequences of short waits without allowing a sleeping
        // loop to consume a second full interval. For shorter budgets, cap
        // the credit at the base interval itself.
        self.idle_limit = self.limit.min(hz.saturating_mul(8));
        self.members.clear();
        self.sequence = 0;
    }

    // Job control is independent of timeout accounting. A separate process
    // group prevents a job's group signals from reaching the script shell.
    #[cfg(feature = "ltp-job-groups")]
    pub(crate) fn starts_job(&self, parent: usize) -> bool {
        self.limit != 0 && parent == self.shell
    }

    // A single task parked indefinitely cannot wake itself in an otherwise
    // idle guest. The scheduler must exclude all finite sleeps and alarms.
    pub(crate) fn unarmed_wait(&mut self, pid: usize, now: u64) {
        if let [m] = self.members.as_mut_slice()
            && m.root
            && m.pid == pid
            && !m.signalled
        {
            let grace = now.saturating_add(self.hz.saturating_mul(3));
            m.deadline = m.deadline.min(grace);
            m.hard_stop = m.hard_stop.min(grace);
        }
    }

    fn limit_forks(&mut self, leader: usize, now: u64) {
        let root = &self.members[leader];
        if !root.root || root.signalled || now >= root.deadline {
            return;
        }
        let job = root.job;
        let root = &mut self.members[leader];
        // Evaluate only when another direct child is created. A finite burst
        // followed by computation or a wait keeps its original deadline.
        let rapid = root.forks.record(now, self.hz);
        let stop = if rapid {
            now
        } else if root.forks.count >= 128 && now - root.forks.first >= self.hz.saturating_mul(6) {
            now.saturating_add(self.hz.saturating_mul(2))
        } else {
            return;
        };
        if stop >= root.deadline
            || self
                .members
                .iter()
                .any(|m| m.job == job && !m.root && now.saturating_sub(m.born) >= self.hz)
        {
            return;
        }
        for m in &mut self.members {
            if m.job == job && !m.signalled {
                m.deadline = m.deadline.min(stop);
                m.hard_stop = m.hard_stop.min(stop);
            }
        }
    }

    pub(crate) fn fork(&mut self, parent: usize, child: usize, now: u64) {
        if self.limit == 0 {
            return;
        }
        let root = parent == self.shell;
        let (job, deadline, hard_stop, direct) = if root {
            // PID reuse must not link a new command to surviving descendants.
            self.sequence = self.sequence.wrapping_add(1);
            let deadline = now.saturating_add(self.limit);
            (
                self.sequence,
                deadline,
                deadline.saturating_add(self.idle_limit),
                false,
            )
        } else if let Some(index) = self.members.iter().position(|m| m.pid == parent) {
            self.limit_forks(index, now);
            let m = &self.members[index];
            (m.job, m.deadline, m.hard_stop, m.root)
        } else {
            return;
        };
        self.members.push(Member {
            born: now,
            forks: ForkWindow::default(),
            pid: child,
            root,
            direct,
            job,
            deadline,
            hard_stop,
            signalled: false,
        });
    }

    /// Called once per idle interval, for the task whose timed wait set the
    /// next wakeup. Never count other runnable work, late delivery, a job alarm
    /// or time spent waiting indefinitely with no task deadline. All descendants
    /// share the same extension, bounded separately from the script clock.
    pub(crate) fn account_idle(&mut self, tgid: usize, start: u64, end: u64) {
        let elapsed = end.saturating_sub(start);
        if elapsed == 0 {
            return;
        }
        let Some(owner) = self.members.iter().find(|m| m.pid == tgid) else {
            return;
        };
        if owner.signalled || start >= owner.deadline || owner.deadline == owner.hard_stop {
            return;
        }
        let job = owner.job;
        let deadline = owner.deadline.saturating_add(elapsed).min(owner.hard_stop);
        for m in &mut self.members {
            if m.job == job && !m.signalled {
                m.deadline = deadline;
            }
        }
    }

    pub(crate) fn exit(&mut self, pid: usize) {
        if let Some(i) = self.members.iter().position(|m| m.pid == pid) {
            // Surviving descendants retain the original deadline even if the
            // leader exits and its numeric PID becomes available again.
            let child = self.members.swap_remove(i);
            if child.direct
                && !child.signalled
                && let Some(root) = self
                    .members
                    .iter_mut()
                    .find(|m| m.root && m.job == child.job)
            {
                root.forks.retire(child.born, self.hz);
            }
        }
    }

    pub(crate) fn next(&self) -> Option<u64> {
        self.members
            .iter()
            .filter(|m| !m.signalled)
            .map(|m| m.deadline)
            .min()
    }

    pub(crate) fn take_expired(&mut self, now: u64) -> Option<usize> {
        // Queue descendants before their leader can wake the shell. Signal
        // dispatch stays outside this borrow, via ordinary process cleanup.
        let m = self
            .members
            .iter_mut()
            .filter(|m| !m.signalled && now >= m.deadline)
            .min_by_key(|m| (m.deadline, m.root))?;
        m.signalled = true;
        if m.root {
            #[cfg(not(test))]
            crate::suite::reportln!("[ltp-budget] expired pid={}", m.pid);
        }
        Some(m.pid)
    }
}

#[cfg(test)]
extern crate alloc;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zero_disables_tracking_and_start_resets_state() {
        let mut b = TargetBudget::new();
        b.start(2, 100, 15);
        b.fork(2, 3, 1);
        assert_eq!(b.next(), Some(1501));
        b.start(2, 100, 0);
        b.fork(2, 4, 2);
        assert_eq!(b.next(), None);
        assert_eq!(b.take_expired(u64::MAX), None);
        #[cfg(feature = "ltp-job-groups")]
        assert!(!b.starts_job(2));
    }

    #[test]
    fn expire_descendants_before_their_leader_once() {
        let mut b = TargetBudget::new();
        b.start(2, 100, 15);
        b.fork(1, 99, 0); // Outside the supervised tree.
        b.fork(2, 3, 10);
        b.fork(3, 4, 100);
        b.fork(4, 5, 1509);
        b.exit(4);
        assert_eq!(b.take_expired(1509), None);
        assert_eq!(b.take_expired(1510), Some(5));
        assert_eq!(b.take_expired(1510), Some(3));
        assert_eq!(b.take_expired(1511), None);
        assert_eq!(b.next(), None);
        #[cfg(feature = "ltp-job-groups")]
        {
            assert!(b.starts_job(2));
            assert!(!b.starts_job(3));
        }
    }

    #[test]
    fn orphan_keeps_its_deadline_across_leader_pid_reuse() {
        let mut b = TargetBudget::new();
        b.start(2, 1, 15);
        b.fork(2, 3, 10);
        b.fork(3, 4, 15);
        b.exit(3);
        b.fork(2, 3, 20);
        b.fork(4, 5, 24);
        let mut expired = [b.take_expired(25), b.take_expired(25)];
        expired.sort();
        assert_eq!(expired, [Some(4), Some(5)]);
        assert_eq!(b.next(), Some(35));
        assert_eq!(b.take_expired(35), Some(3));
    }

    #[test]
    fn idle_credit_is_shared_and_bounded_across_forks() {
        let mut b = TargetBudget::new();
        b.start(1, 100, 12);
        b.fork(1, 2, 10);
        b.fork(2, 3, 11);
        b.account_idle(3, 12, 712);
        assert_eq!(b.next(), Some(1910));
        b.fork(3, 4, 713);
        b.account_idle(2, 714, 1800);
        assert_eq!(b.next(), Some(2010));
        b.account_idle(4, 1801, 2009);
        assert_eq!(b.take_expired(2009), None);
        assert_eq!(b.take_expired(2010), Some(3));
        assert_eq!(b.take_expired(2010), Some(4));
        assert_eq!(b.take_expired(2010), Some(2));
    }

    #[test]
    fn credit_does_not_follow_recycled_pids_or_restart_expired_jobs() {
        let mut b = TargetBudget::new();
        b.start(1, 1, 12);
        b.fork(1, 2, 1);
        b.fork(2, 3, 2);
        b.exit(2);
        b.fork(1, 2, 3);
        b.account_idle(3, 4, 10);
        b.account_idle(1, 4, 12);
        b.account_idle(2, 12, 11);
        b.account_idle(2, 15, 17);
        assert_eq!(b.take_expired(15), Some(2));
        assert_eq!(b.next(), Some(19));
        b.account_idle(3, 18, u64::MAX);
        assert_eq!(b.next(), Some(21));
        assert_eq!(b.take_expired(21), Some(3));
    }

    #[test]
    fn idle_credit_stops_at_the_shorter_of_eight_seconds_and_the_base() {
        let mut b = TargetBudget::new();
        for (seconds, cap) in [(3, 6), (8, 16), (12, 20), (15, 23)] {
            b.start(1, 100, seconds);
            b.fork(1, 2, 1);
            b.account_idle(2, 2, 10_000);
            assert_eq!(b.next(), Some(1 + cap * 100));
        }
    }

    #[test]
    fn sustained_forks_shorten_one_tree_once_including_later_descendants() {
        let mut b = TargetBudget::new();
        b.start(1, 100, 12);
        b.fork(1, 2, 0);
        b.fork(1, 3, 1);
        for n in 0..150 {
            b.fork(2, 4, n * 4);
            b.exit(4);
        }
        assert_eq!(b.next(), Some(1200));
        b.fork(2, 4, 600);
        b.fork(4, 5, 655);
        b.account_idle(5, 656, 680);
        b.fork(2, 6, 690);
        assert_eq!(b.next(), Some(800));
        assert_eq!(b.take_expired(799), None);
        let mut children = [
            b.take_expired(800),
            b.take_expired(800),
            b.take_expired(800),
        ];
        children.sort();
        assert_eq!(children, [Some(4), Some(5), Some(6)]);
        assert_eq!(b.take_expired(800), Some(2));
        assert_eq!(b.next(), Some(1201));
    }

    #[test]
    fn pauses_and_long_lived_workers_protect_finite_fork_bursts() {
        let mut b = TargetBudget::new();
        b.start(1, 100, 12);
        b.fork(1, 2, 0);
        b.fork(2, 3, 1);
        for n in 0..165 {
            b.fork(2, 4, 2 + n * 4);
            b.exit(4);
        }
        assert_eq!(b.next(), Some(1200));
        b.exit(3);
        for n in 0..130 {
            b.fork(2, 4, 750 + n * 2);
            b.exit(4);
        }
        assert_eq!(b.next(), Some(1200));
    }

    #[test]
    fn bounded_fork_series_retains_the_base_and_the_final_grace() {
        let mut b = TargetBudget::new();
        b.start(1, 100, 12);
        b.fork(1, 2, 0);
        // Spending six seconds cycling through a finite worker list
        // must not by itself consume the process-creation allowance.
        for n in 0..127 {
            b.fork(2, 3, 5 * n);
            b.exit(3);
        }
        assert_eq!(b.next(), Some(1200));
        b.fork(2, 3, 635);
        b.exit(3);
        assert_eq!(b.next(), Some(835));
        b.exit(2);
        assert_eq!(b.take_expired(835), None);
    }

    #[test]
    fn worker_turnover_budget_only_expires_on_another_fork_and_keeps_job_identity() {
        let mut b = TargetBudget::new();
        b.start(1, 100, 12);
        b.fork(1, 2, 0);
        b.fork(1, 9, 1);
        for t in 0..300 {
            b.fork(2, 3, t);
            b.exit(3);
        }
        assert_eq!(b.next(), Some(1200));
        assert_eq!(b.take_expired(300), None);
        b.fork(2, 4, 300);
        b.account_idle(4, 300, 400);
        assert_eq!(b.take_expired(300), Some(4));
        assert_eq!(b.take_expired(300), Some(2));
        assert_eq!(b.next(), Some(1201));
    }

    #[test]
    fn retiring_a_long_running_child_protects_cleanup_forks() {
        let mut b = TargetBudget::new();
        b.start(1, 100, 12);
        b.fork(1, 2, 0);
        b.fork(2, 4, 0);
        for t in 1..325 {
            b.fork(2, 3, t);
            b.exit(3);
        }
        b.exit(4);
        // A shell can reap its monitor before spawning cleanup commands.
        b.fork(2, 5, 326);
        assert_eq!(b.next(), Some(1200));
        b.exit(5);
        assert_eq!(b.take_expired(327), None);
    }

    #[test]
    fn gaps_persistent_workers_and_a_slow_interval_protect_ordinary_work() {
        for scenario in 0..3 {
            let mut b = TargetBudget::new();
            b.start(1, 100, 12);
            b.fork(1, 2, 0);
            for t in 0..490 {
                if scenario == 0 && (200..250).contains(&t)
                    || scenario == 1 && (200..300).contains(&t) && t % 4 != 0
                {
                    continue;
                }
                if scenario == 2 && t == 200 {
                    b.fork(2, 4, t);
                }
                b.fork(2, 3, t);
                b.exit(3);
                // The background worker stays alive through the last fork.
            }
            assert_eq!(b.next(), Some(1200));
        }
    }

    #[test]
    fn large_pool_without_retirements_and_grandchildren_do_not_spend_credit() {
        let mut b = TargetBudget::new();
        b.start(1, 100, 12);
        b.fork(1, 2, 0);
        for t in 0..=350 {
            b.fork(2, 3 + t as usize, t);
            b.fork(3 + t as usize, 900, t);
            b.exit(900);
        }
        assert_eq!(b.next(), Some(1200));
        assert_eq!(b.members[0].forks.completed, 0);
    }

    #[test]
    fn batches_share_a_budget_but_retired_children_do_not_follow_recycled_pids() {
        let mut b = TargetBudget::new();
        b.start(1, 100, 12);
        b.fork(1, 2, 0);
        b.fork(2, 3, 1);
        b.exit(2);
        b.fork(1, 2, 2);
        b.exit(3);
        assert_eq!(b.members[0].forks.completed, 0);
        for t in (3..303).step_by(10) {
            for pid in 10..18 {
                b.fork(2, pid, t);
            }
            for pid in 10..18 {
                b.exit(pid);
            }
        }
        b.fork(2, 10, 303);
        assert_eq!(b.take_expired(303), Some(10));
        assert_eq!(b.take_expired(303), Some(2));
    }

    #[test]
    fn idle_wait_grace_is_isolated_and_never_restarts() {
        let mut b = TargetBudget::new();
        b.start(1, 100, 12);
        b.fork(1, 2, 0);
        b.fork(2, 3, 3);
        b.unarmed_wait(2, 5);
        assert_eq!(b.next(), Some(1200));
        b.exit(3);
        b.unarmed_wait(99, 7);
        assert_eq!(b.next(), Some(1200));
        b.unarmed_wait(2, 10);
        b.unarmed_wait(2, 99);
        b.account_idle(2, 100, 201);
        assert_eq!(b.take_expired(309), None);
        assert_eq!(b.take_expired(310), Some(2));
    }

    #[test]
    fn completed_process_is_removed_and_deadlines_do_not_wrap() {
        let mut b = TargetBudget::new();
        b.start(2, u64::MAX, 2);
        b.fork(2, 7, 10);
        assert_eq!(b.next(), Some(u64::MAX));
        b.exit(7);
        assert_eq!(b.next(), None);
    }
}
