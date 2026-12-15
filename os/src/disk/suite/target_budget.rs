// SPDX-License-Identifier: GPL-3.0-only
//! One bounded deadline per supervised shell child. Track TGIDs across exec,
//! setsid and reparenting. Threads share their process's signal and lifetime.
use alloc::vec::Vec;

struct Member {
    pid: usize,
    root: bool,
    job: u64,
    deadline: u64,
    hard_stop: u64,
    signalled: bool,
}

pub(crate) struct TargetBudget {
    shell: usize,
    limit: u64,
    idle_limit: u64,
    sequence: u64,
    members: Vec<Member>,
}

impl TargetBudget {
    pub(crate) const fn new() -> Self {
        Self {
            shell: 0,
            limit: 0,
            idle_limit: 0,
            sequence: 0,
            members: Vec::new(),
        }
    }

    pub(crate) fn start(&mut self, shell: usize, hz: u64, seconds: u64) {
        self.shell = shell;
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

    pub(crate) fn fork(&mut self, parent: usize, child: usize, now: u64) {
        if self.limit == 0 {
            return;
        }
        let root = parent == self.shell;
        let (job, deadline, hard_stop) = if root {
            // PID reuse must not link a new command to surviving descendants.
            self.sequence = self.sequence.wrapping_add(1);
            let deadline = now.saturating_add(self.limit);
            (
                self.sequence,
                deadline,
                deadline.saturating_add(self.idle_limit),
            )
        } else if let Some(m) = self.members.iter().find(|m| m.pid == parent) {
            (m.job, m.deadline, m.hard_stop)
        } else {
            return;
        };
        self.members.push(Member {
            pid: child,
            root,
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
            self.members.swap_remove(i);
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
    fn completed_process_is_removed_and_deadlines_do_not_wrap() {
        let mut b = TargetBudget::new();
        b.start(2, u64::MAX, 2);
        b.fork(2, 7, 10);
        assert_eq!(b.next(), Some(u64::MAX));
        b.exit(7);
        assert_eq!(b.next(), None);
    }
}
