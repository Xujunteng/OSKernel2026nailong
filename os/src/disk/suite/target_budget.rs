// SPDX-License-Identifier: GPL-3.0-only
//! One absolute deadline per supervised shell child. Track TGIDs across exec,
//! setsid and reparenting. Threads share their process's signal and lifetime.
use alloc::vec::Vec;

struct Member {
    pid: usize,
    root: bool,
    deadline: u64,
    signalled: bool,
}

pub(crate) struct TargetBudget {
    shell: usize,
    limit: u64,
    members: Vec<Member>,
}

impl TargetBudget {
    pub(crate) const fn new() -> Self {
        Self {
            shell: 0,
            limit: 0,
            members: Vec::new(),
        }
    }

    pub(crate) fn start(&mut self, shell: usize, hz: u64, seconds: u64) {
        self.shell = shell;
        self.limit = hz.saturating_mul(seconds);
        self.members.clear();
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
        let deadline = if root {
            now.saturating_add(self.limit)
        } else if let Some(m) = self.members.iter().find(|m| m.pid == parent) {
            m.deadline
        } else {
            return;
        };
        self.members.push(Member {
            pid: child,
            root,
            deadline,
            signalled: false,
        });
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
    fn completed_process_is_removed_and_deadlines_do_not_wrap() {
        let mut b = TargetBudget::new();
        b.start(2, u64::MAX, 2);
        b.fork(2, 7, 10);
        assert_eq!(b.next(), Some(u64::MAX));
        b.exit(7);
        assert_eq!(b.next(), None);
    }
}
