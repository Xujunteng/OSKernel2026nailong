// SPDX-License-Identifier: GPL-3.0-only
//! One bounded deadline per supervised shell child. Track TGIDs across exec,
//! setsid and reparenting. Threads share their process's signal and lifetime.
use alloc::vec::Vec;

// Frequency, CPU time alone and repeated sleeps do not prove that a job
// is unbounded. Keep those heuristics in diagnostic builds only.
const EARLY_STOP: bool = cfg!(feature = "ltp-early-stop");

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

/// Count repeated guest idle intervals, never the duration requested by a
/// sleeper whose wait may have been interrupted or overlapped runnable work.
#[derive(Default)]
struct IdleSeries {
    last: u64,
    period: u64,
    count: u8,
    child: bool,
}

impl IdleSeries {
    fn observe(&mut self, start: u64, end: u64, hz: u64, child: bool) -> bool {
        let elapsed = end.saturating_sub(start);
        if elapsed < hz / 100 {
            return false; // tail of an early timer wake
        }
        if elapsed < hz / 2 || elapsed > hz.saturating_mul(2) {
            *self = Self::default();
            return false;
        }
        let tolerance = hz / 16;
        if self.child != child
            || self.period.abs_diff(elapsed) > tolerance
            || start < self.last
            || start - self.last > tolerance
        {
            self.count = 0;
            self.period = elapsed;
        }
        self.last = end;
        self.child = child;
        self.count = self.count.saturating_add(1);
        self.count >= 6
    }
}

// Resource limits apply only to a serial chain of direct children. A
// concurrent pool, a waiting supervisor or a break in the chain permanently
// disqualifies the command. Count actual retirements, never wall clock rate.
const SIGNAL_SHELL_CHILDREN: u32 = 256;

struct Member {
    serial: Option<u32>,
    signal_chain: bool,
    phases: u8,
    born: u64,
    forks: ForkWindow,
    interpreter: Option<u64>,
    spawned: bool,
    idle: IdleSeries,
    pid: usize,
    root: bool,
    direct: bool,
    job: u64,
    deadline: u64,
    hard_stop: u64,
    signalled: bool,
}

impl Member {
    fn effective_deadline(&self, hz: u64) -> u64 {
        // Bound a spinning interpreter with no children and no sleep.
        // Creating a child or sleeping disarms this separate window.
        if EARLY_STOP && self.interpreter.is_some() && !self.spawned {
            self.deadline
                .min(self.born.saturating_add(hz.saturating_mul(5)))
        } else {
            self.deadline
        }
    }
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

    /// Interpreter re-exec may use the same file. Reset when exec replaces
    /// it with a different program. Never restart the budget across exec.
    pub(crate) fn exec(&mut self, pid: usize, image: u64, script: bool) -> Option<u64> {
        let m = self.members.iter_mut().find(|m| m.pid == pid)?;
        if m.root && !m.signalled && !m.spawned {
            m.interpreter = (script || m.interpreter == Some(image)).then_some(image);
            return m.interpreter.map(|_| m.effective_deadline(self.hz));
        }
        None
    }

    /// Disarm the CPU-only limit before programming the wake timer,
    /// including a first sleep longer than the shorter limit.
    pub(crate) fn idle(&mut self) {
        // A stale adopted sleeper must not keep a new interpreter armed.
        // This hook only runs when the guest has no runnable tasks.
        for m in self.members.iter_mut().filter(|m| m.root && !m.spawned) {
            m.interpreter = None;
            m.serial = None;
        }
    }

    /// Restrict repeated idle waits to a lone user-signal worker or a
    /// supervising shell running a single delay worker at a time.
    pub(crate) fn observe_idle(&mut self, pid: usize, start: u64, end: u64, user_handler: bool) {
        if !EARLY_STOP {
            return;
        }
        // A reparented timer helper can outlive the old job leader.
        // Count only members of the sleeping task's original job.
        let Some(owner) = self.members.iter().find(|m| m.pid == pid) else {
            return;
        };
        let job = owner.job;
        let child = !owner.root;
        if child && (!owner.direct || start.saturating_sub(owner.born) > self.hz / 8) {
            return;
        }
        if !child && (!user_handler || owner.spawned) {
            return;
        }
        if child
            && self
                .members
                .iter()
                .any(|m| m.job == job && !m.root && m.pid != pid)
        {
            return;
        }
        let Some(root) = self.members.iter_mut().find(|m| m.job == job && m.root) else {
            return;
        };
        if (child && root.interpreter.is_none())
            || root.signalled
            || start >= root.deadline
            || !root.idle.observe(start, end, self.hz, child)
        {
            return;
        }
        // Allow the last worker to exit and the parent to reap it.
        let stop = end.saturating_add(self.hz);
        for m in self.members.iter_mut().filter(|m| m.job == job) {
            m.deadline = m.deadline.min(stop);
            m.hard_stop = m.hard_stop.min(stop);
        }
    }

    // A single task parked indefinitely cannot wake itself in an otherwise
    // idle guest. The scheduler must exclude all finite sleeps and alarms.
    pub(crate) fn unarmed_wait(&mut self, pid: usize, now: u64) {
        if let Some(i) = self
            .members
            .iter()
            .position(|m| m.root && m.pid == pid && !m.signalled)
            && !self
                .members
                .iter()
                .any(|m| m.job == self.members[i].job && !m.root)
        {
            let m = &mut self.members[i];
            let grace = now.saturating_add(self.hz.saturating_mul(3));
            m.deadline = m.deadline.min(grace);
            m.hard_stop = m.hard_stop.min(grace);
        }
    }

    fn limit_forks(&mut self, leader: usize, now: u64, signal_worker: bool) {
        let root = &self.members[leader];
        if !root.root || root.signalled || now >= root.deadline {
            return;
        }
        let job = root.job;
        let root = &mut self.members[leader];
        // Evaluate only when another direct child is created. A finite burst
        // followed by computation or a wait keeps its original deadline.
        let rapid = root.forks.record(now, self.hz);
        // A lone interpreter catching an external stop signal can spend
        // an entire run replacing one short-lived worker at a time. Only
        // count actual retirements in an uninterrupted busy window. A pool,
        // an alarm child or any overlapping worker keeps the ordinary rule.
        let serial = signal_worker
            && root.interpreter.is_some()
            && root.forks.busy_windows >= 1
            && root.forks.completed >= 128;
        let stop = if rapid {
            Some(now)
        } else if root.forks.count >= 128 && now - root.forks.first >= self.hz.saturating_mul(6) {
            Some(now.saturating_add(self.hz.saturating_mul(2)))
        } else {
            None
        };
        let deadline = root.deadline;
        let stop = if serial && !self.members.iter().any(|m| m.job == job && !m.root) {
            now
        } else if let Some(stop) = stop {
            stop
        } else {
            return;
        };
        if stop >= deadline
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

    #[cfg(test)]
    fn fork(&mut self, parent: usize, child: usize, now: u64) {
        self.fork_with_signals(parent, child, now, false)
    }
    pub(crate) fn fork_with_signals(
        &mut self,
        parent: usize,
        child: usize,
        now: u64,
        signal_worker: bool,
    ) {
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
            let job = self.members[index].job;
            let root = self.members[index].root;
            let overlap = root
                && self.members[index].serial.is_some()
                && self.members.iter().any(|m| m.job == job && !m.root);
            let leader = &mut self.members[index];
            leader.spawned = true;
            leader.signal_chain &= signal_worker;
            if overlap || !leader.signal_chain || leader.interpreter.is_none() {
                leader.serial = None;
            }
            if EARLY_STOP {
                self.limit_forks(index, now, signal_worker);
            } else if root && let Some(completed) = leader.serial {
                // An interpreter handling an external stop signal has a
                // separate subprocess allowance. Launching the next child
                // after exhausting it expires both sides of the fork.
                if completed >= SIGNAL_SHELL_CHILDREN && now < leader.deadline {
                    #[cfg(not(test))]
                    crate::suite::reportln!(
                        "[ltp-budget] serial child limit pid={} retired={}",
                        parent,
                        completed
                    );
                    leader.deadline = now;
                    leader.hard_stop = now;
                }
            }
            let m = &self.members[index];
            (m.job, m.deadline, m.hard_stop, m.root)
        } else {
            return;
        };
        self.members.push(Member {
            serial: root.then_some(0),
            signal_chain: true,
            phases: 0,
            born: now,
            forks: ForkWindow::default(),
            interpreter: None,
            spawned: false,
            idle: IdleSeries::default(),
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
                m.serial = None;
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
                if EARLY_STOP {
                    root.forks.retire(child.born, self.hz);
                } else if let Some(n) = &mut root.serial {
                    *n = n.saturating_add(1);
                }
            }
        }
    }

    pub(crate) fn next(&self) -> Option<u64> {
        self.members
            .iter()
            .filter(|m| !m.signalled)
            .map(|m| m.effective_deadline(self.hz))
            .min()
    }

    #[cfg(test)]
    fn take_expired(&mut self, now: u64) -> Option<usize> {
        self.expire_with_sleep(now, |_| None)
    }

    /// A shell may delegate its finite run window to a child while its
    /// workers fork under signal control. Inspect live relative timers only
    /// at expiry. Never extend a lone loop or a background watchdog.
    fn supervised_phase(
        &self,
        job: u64,
        now: u64,
        sleeping: &mut impl FnMut(usize) -> Option<(u64, u64)>,
    ) -> Option<u64> {
        let root = self.members.iter().find(|m| m.job == job && m.root)?;
        if root.phases >= 2
            || root.signalled
            || root.interpreter.is_none()
            || root.serial.is_some()
            || (root.phases == 0 && root.deadline >= root.hard_stop)
        {
            return None;
        }
        let direct = || {
            self.members
                .iter()
                .filter(|m| m.job == job && m.direct && !m.signalled)
        };
        let mut window = None;
        for child in direct() {
            let Some((start, end)) = sleeping(child.pid) else {
                continue;
            };
            let span = end.saturating_sub(start);
            if start < child.born
                || start > now
                || end <= now
                || span <= self.limit
                || span > self.limit.saturating_mul(3)
            {
                continue;
            }
            // Reject ambiguous windows and unrelated sleeps. Both workers
            // must already exist when the supervisor starts the delay.
            if window.is_some()
                || direct()
                    .filter(|m| {
                        m.spawned && m.signal_chain && m.born <= start && m.pid != child.pid
                    })
                    .take(2)
                    .count()
                    < 2
            {
                return None;
            }
            window = Some(end);
        }
        let end = window?;
        let maximum = root.born.saturating_add(self.limit.saturating_mul(7));
        let stop = end.saturating_add(self.limit).min(maximum);
        (stop > end && stop > now).then_some(stop)
    }

    /// A leader supervising active children can use one long relative sleep
    /// as a finite run window. At expiry, check the actual sleep queue rather
    /// than crediting requested time. Never grant an interrupted sleep, a
    /// sequence of short sleeps, or a second deadline beyond the hard stop.
    pub(crate) fn expire_with_sleep(
        &mut self,
        now: u64,
        mut sleeping: impl FnMut(usize) -> Option<(u64, u64)>,
    ) -> Option<usize> {
        let m = loop {
            let (index, m) = self
                .members
                .iter()
                .enumerate()
                .filter(|(_, m)| !m.signalled && now >= m.effective_deadline(self.hz))
                .min_by_key(|(_, m)| (m.deadline, m.root))?;
            let job = m.job;
            if m.deadline < m.hard_stop
                && let Some(root) = self
                    .members
                    .iter()
                    .find(|t| t.job == job && t.root && t.spawned && !t.signalled)
                && let Some((start, end)) = sleeping(root.pid)
                && start >= root.born
                && start <= now
                && end.saturating_sub(start) > self.limit
                && end > now
                && end < root.hard_stop
                && self
                    .members
                    .iter()
                    .any(|t| t.job == job && t.direct && !t.signalled && t.born <= start)
            {
                // Leave at most one second for signalling and reaping.
                let stop = root.hard_stop.min(end.saturating_add(self.hz));
                for child in self.members.iter_mut().filter(|t| t.job == job) {
                    child.deadline = stop;
                    child.hard_stop = stop;
                }
                continue;
            }
            if !EARLY_STOP && let Some(stop) = self.supervised_phase(job, now, &mut sleeping) {
                #[cfg(not(test))]
                crate::suite::reportln!("[ltp-budget] supervised phase job={}", job);
                for t in self.members.iter_mut().filter(|t| t.job == job) {
                    t.phases += 1;
                    t.deadline = stop;
                    // No idle credit on a phase, but allow a second actual
                    // phase if new workers and a fresh timer are present.
                    t.hard_stop = stop;
                }
                continue;
            }
            // Queue descendants before their leader can wake the shell.
            // Signal dispatch stays outside this borrow.
            break &mut self.members[index];
        };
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
    #[cfg(not(feature = "ltp-early-stop"))]
    #[test]
    fn serial_work_limit_needs_a_new_fork_and_is_isolated_by_job() {
        for (script, handler) in [(false, true), (true, false), (true, true)] {
            let cap = if script && handler {
                SIGNAL_SHELL_CHILDREN
            } else {
                4096
            };
            let mut b = TargetBudget::new();
            b.start(1, 1000, 12);
            b.fork(1, 2, 0);
            b.exec(2, 4, script);
            b.fork(1, 9, 1);
            for i in 0..u64::from(cap) {
                b.fork_with_signals(2, 3, i, handler);
                b.exit(3);
            }
            // A command using the whole allowance can still finish normally.
            assert_eq!(b.next(), Some(12000));
            b.fork_with_signals(2, 3, 5000, handler);
            if !script || !handler {
                assert_eq!(b.next(), Some(12000));
                continue;
            }
            b.fork(3, 4, 5001);
            b.account_idle(2, 5001, 6000);
            let mut first = [b.take_expired(6000), b.take_expired(6000)];
            first.sort();
            assert_eq!(first, [Some(3), Some(4)]);
            assert_eq!(b.take_expired(6000), Some(2));
            assert_eq!(b.next(), Some(12001));
            b.exit(2);
            b.fork(1, 2, 6001);
            b.fork(2, 5, 6002);
            assert_eq!(b.take_expired(6003), None);
        }
    }

    #[cfg(not(feature = "ltp-early-stop"))]
    #[test]
    fn overlap_idle_or_a_missing_handler_protects_serial_shells() {
        for kind in 0..3 {
            let mut b = TargetBudget::new();
            b.start(1, 1000, 12);
            b.fork(1, 2, 0);
            b.exec(2, 9, true);
            for i in 0..600 {
                b.fork_with_signals(2, 3, i, kind != 0 || i != 100);
                if i == 100 && kind == 1 {
                    b.fork_with_signals(2, 4, i, true);
                    b.exit(4);
                }
                if i == 100 && kind == 2 {
                    b.account_idle(3, i, i + 1);
                }
                b.exit(3);
            }
            assert_eq!(b.take_expired(11999), None);
        }
    }

    #[cfg(not(feature = "ltp-early-stop"))]
    #[test]
    fn bounded_supervision_requires_live_workers_and_a_unique_delay() {
        for kind in 0..7 {
            let mut b = TargetBudget::new();
            b.start(1, 100, 12);
            b.fork(1, 2, 10);
            b.exec(2, 77, true);
            for (worker, child) in [(3, 8), (4, 9)] {
                b.fork(2, worker, 20);
                b.fork_with_signals(worker, child, 25, kind != 2 || worker == 3);
                b.exit(child);
            }
            b.fork(2, 5, 30);
            b.fork(2, 6, 31);
            if kind == 1 {
                b.exit(3);
            }
            let result = b.expire_with_sleep(1210, |pid| match (pid, kind) {
                (5, 3) => Some((35, 40_000)),
                (5, 4) => Some((35, 1200)),
                (5, 5) => None,
                (5, _) | (6, 6) => Some((35, 3035)),
                _ => None,
            });
            if kind != 0 {
                assert!(result.is_some());
                continue;
            }
            assert_eq!(result, None);
            assert_eq!(b.next(), Some(4235));
            b.exit(5);
            b.fork(2, 5, 3100);
            assert_eq!(
                b.expire_with_sleep(4235, |pid| (pid == 5).then_some((3150, 6150))),
                None
            );
            assert_eq!(b.next(), Some(7350));
            b.exit(5);
            b.fork(2, 5, 6200);
            assert!(
                b.expire_with_sleep(7350, |pid| (pid == 5).then_some((6250, 8000)))
                    .is_some()
            );
        }
    }

    #[cfg(not(feature = "ltp-early-stop"))]
    #[test]
    fn finite_workers_keep_the_budget_and_a_loop_expires_in_child_first_order() {
        let mut b = TargetBudget::new();
        b.start(1, 1000, 12);
        b.fork(1, 2, 0);
        for i in 0..600 {
            let now = i * 20;
            b.fork(2, 3, now);
            assert_eq!(b.take_expired(now), None);
            if i < 599 {
                b.exit(3);
            }
        }
        assert_eq!(b.next(), Some(12000));
        assert_eq!(b.take_expired(12000), Some(3));
        assert_eq!(b.take_expired(12000), Some(2));
        assert_eq!(b.take_expired(12000), None);
    }

    #[cfg(not(feature = "ltp-early-stop"))]
    #[test]
    fn periodic_waits_keep_bounded_idle_credit() {
        for child in [false, true] {
            let mut b = TargetBudget::new();
            b.start(1, 1000, 12);
            b.fork(1, 2, 0);
            if child {
                b.exec(2, 9, true);
            }
            for i in 0..20 {
                let start = i * 1000;
                let pid = if child {
                    b.fork(2, 3, start);
                    3
                } else {
                    2
                };
                b.idle();
                b.observe_idle(pid, start, start + 1000, !child);
                b.account_idle(pid, start, start + 1000);
                if child {
                    b.exit(3);
                }
                assert_eq!(b.take_expired(start + 999), None);
            }
            assert_eq!(b.take_expired(20000), Some(2));
        }
    }

    #[cfg(feature = "ltp-early-stop")]
    #[test]
    fn serial_turnover_requires_the_handler_interpreter_and_no_siblings() {
        for scenario in 0..5 {
            let mut b = TargetBudget::new();
            b.start(1, 100, 12);
            b.fork(1, 2, 0);
            if scenario != 1 {
                b.exec(2, 7, true);
            }
            if scenario == 2 {
                b.fork(2, 5, 0);
            }
            for i in 0..128 {
                let now = if scenario == 3 && i >= 80 { i + 40 } else { i };
                b.fork_with_signals(2, 3, now, scenario != 0);
                b.exit(3);
            }
            assert_eq!(b.next(), Some(1200));
            b.fork_with_signals(2, 3, if scenario == 3 { 168 } else { 128 }, scenario != 0);
            assert_eq!(b.next(), Some(if scenario == 4 { 128 } else { 1200 }));
        }
    }

    #[cfg(feature = "ltp-early-stop")]
    #[test]
    fn idle_windows_do_not_leak_across_adopted_sleepers_or_reused_pids() {
        let mut b = TargetBudget::new();
        b.start(1, 100, 12);
        b.fork(1, 2, 0);
        b.fork(2, 3, 5);
        b.exit(2);
        b.fork(1, 2, 10);
        assert_eq!(b.exec(2, 9, true), Some(510));
        b.idle();
        for i in 0..6 {
            let start = 10 + 102 * i;
            b.observe_idle(2, start, start + 100, true);
            b.account_idle(2, start, start + 100);
        }
        assert_eq!(b.next(), Some(720));
        assert_eq!(b.take_expired(720), Some(2));
        b.exit(2);
        assert_eq!(b.next(), Some(1200));
        b.fork(1, 2, 730);
        b.unarmed_wait(2, 735);
        assert_eq!(b.take_expired(1035), Some(2));
        assert_eq!(b.next(), Some(1200));
    }

    #[test]
    fn finite_supervision_keeps_a_single_shared_hard_stop() {
        let mut b = TargetBudget::new();
        b.start(1, 100, 12);
        b.fork(1, 2, 10);
        b.fork(2, 3, 20);
        b.fork(1, 4, 30);
        assert_eq!(
            b.expire_with_sleep(1230, |pid| (pid == 2).then_some((40, 1540))),
            Some(4)
        );
        assert_eq!(b.next(), Some(1640));
        b.fork(2, 5, 1541);
        b.account_idle(2, 1542, 1780);
        assert_eq!(b.next(), Some(1640));
        for pid in [3, 5, 2] {
            assert_eq!(b.expire_with_sleep(1640, |_| Some((100, 1900))), Some(pid));
        }
    }

    #[test]
    fn supervision_rejects_short_cancelled_or_unbounded_sleeps() {
        for timer in [
            None,
            Some((1000, 1250)),
            Some((10, 2020)),
            Some((10, 1200)),
            Some((10, 1510)),
        ] {
            let mut b = TargetBudget::new();
            b.start(1, 100, 12);
            b.fork(1, 2, 10);
            b.fork(2, 3, 20);
            assert_eq!(b.expire_with_sleep(1210, |_| timer), Some(3));
        }
        let mut b = TargetBudget::new();
        b.start(1, 100, 12);
        b.fork(1, 2, 10);
        b.fork(2, 3, 20);
        b.exit(3);
        assert_eq!(b.expire_with_sleep(1210, |_| Some((40, 1540))), Some(2));
    }

    #[cfg(feature = "ltp-early-stop")]
    #[test]
    fn interpreter_window_never_rearms_on_worker_retirement() {
        let mut b = TargetBudget::new();
        b.start(1, 100, 12);
        b.fork(1, 2, 0);
        assert_eq!(b.exec(2, 9, false), None);
        assert_eq!(b.exec(2, 9, true), Some(500));
        assert_eq!(b.exec(2, 9, false), Some(500));
        b.idle();
        assert_eq!(b.next(), Some(1200));
        b.exec(2, 9, true);
        b.exec(2, 10, false);
        assert_eq!(b.next(), Some(1200));
        b.exec(2, 9, true);
        b.fork(2, 3, 10);
        b.fork(2, 4, 160);
        b.exit(3);
        b.exit(4);
        assert_eq!(b.exec(2, 9, true), None);
        assert_eq!(b.take_expired(510), None);
        assert_eq!(b.next(), Some(1200));
    }

    #[cfg(feature = "ltp-early-stop")]
    #[test]
    fn periodic_idle_requires_consecutive_intervals_and_a_waiting_role() {
        for role in 0..4 {
            let mut b = TargetBudget::new();
            b.start(1, 100, 12);
            b.fork(1, 2, 0);
            if role == 2 {
                b.exec(2, 9, true);
            }
            for i in 0..6 {
                let start = i * 102;
                let pid = if role == 2 {
                    b.fork(2, 3, start);
                    3
                } else {
                    2
                };
                let end = start + if role == 3 && i == 3 { 80 } else { 100 };
                b.idle();
                b.observe_idle(pid, start, end, role != 0);
                b.account_idle(pid, start, end);
                if role == 2 {
                    b.exit(3);
                }
                if i < 5 {
                    assert!(b.next().unwrap() >= 1200);
                }
            }
            if role == 1 || role == 2 {
                assert_eq!(b.next(), Some(710));
                assert_eq!(b.take_expired(710), Some(2));
            } else {
                assert!(b.next().unwrap() >= 1700);
            }
        }
    }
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

    #[cfg(feature = "ltp-early-stop")]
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

    #[cfg(feature = "ltp-early-stop")]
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

    #[cfg(feature = "ltp-early-stop")]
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

    #[cfg(feature = "ltp-early-stop")]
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
