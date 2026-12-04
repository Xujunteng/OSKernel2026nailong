// SPDX-License-Identifier: GPL-3.0-only
//! Process-wide job control. A stop preserves each member's syscall and
//! sleep state. Only the group leader holds the parent's waitable event.
use super::*;

// If every thread blocks a process-directed job-control signal, it belongs
// to the process until a member unmasks it or requests it via sigtimedwait.
#[derive(Clone, Copy)]
pub(super) struct SharedJobs {
    mask: u64,
    info: [SignalInfo; 5],
}

impl SharedJobs {
    pub(super) const EMPTY: Self = Self {
        mask: 0,
        info: [SignalInfo::process(0); 5],
    };
    fn queue(&mut self, signal: u32, info: SignalInfo) {
        let bit = 1u64 << (signal - 1);
        if self.mask & bit == 0 {
            self.mask |= bit;
            self.info[(signal - SIGCONT) as usize] = info;
        }
    }
    fn take(&mut self, signal: u32) -> Option<SignalInfo> {
        let bit = 1u64 << (signal - 1);
        if self.mask & bit == 0 {
            return None;
        }
        self.mask &= !bit;
        Some(self.info[(signal - SIGCONT) as usize])
    }
    pub(super) fn drop_signal(&mut self, signal: u32) {
        self.mask &= !(1u64 << (signal - 1));
    }
}

impl Tasks<'_> {
    pub(super) fn runnable(&self, slot: usize) -> bool {
        let task = &self.slots[slot];
        if !task.state.is_live() || matches!(task.state, State::Exited(_)) {
            return false;
        }
        if self.slots[task.group].stopped {
            return task.signals.kill_pending();
        }
        let mask = match task.state {
            State::SignalWait { mask, .. } => mask,
            _ => 0,
        };
        task.state == State::Ready
            || self.slots[task.group].shared_jobs.mask & (!task.signals.blocked | mask) != 0
            || task.signals.default_stop().is_some()
            || (matches!(task.state, State::ClockSleep { .. })
                && (task.signals.caught_ready().is_some() || task.signals.fatal().is_some()))
    }

    fn prepare_job_signal(&mut self, group: usize, signal: u32) {
        if !(SIGCONT..=22).contains(&signal) {
            return;
        }
        for task in self
            .slots
            .iter_mut()
            .filter(|t| t.group == group && t.state.is_live())
        {
            task.signals.cancel_job_opposite(signal);
        }
        let pending = &mut self.slots[group].shared_jobs;
        pending.mask &= !crate::la_signals::job_opposite_mask(signal);
        if signal == SIGCONT && self.slots[group].stopped {
            self.job_transition(group, false, 0xffff);
        }
    }

    pub(super) fn send_signal(
        &mut self,
        slot: usize,
        number: usize,
        info: SignalInfo,
    ) -> Result<(), isize> {
        let group = self.slots[slot].group;
        self.prepare_job_signal(group, number as u32);
        self.slots[slot].signals.send(number, info)
    }

    pub(super) fn send_process_signal(
        &mut self,
        group: usize,
        number: usize,
        info: SignalInfo,
    ) -> Result<(), isize> {
        let signal = number as u32;
        self.prepare_job_signal(group, signal);
        let bit = 1u64 << (signal - 1);
        let mut fallback = None;
        for (slot, member) in self.slots.iter().enumerate() {
            if member.group != group
                || !member.state.is_live()
                || matches!(member.state, State::Exited(_))
            {
                continue;
            }
            fallback.get_or_insert(slot);
            if member.signals.blocked & bit == 0
                || matches!(member.state, State::SignalWait { mask, .. } if mask & bit != 0)
            {
                let info = self.slots[group].shared_jobs.take(signal).unwrap_or(info);
                return self.slots[slot].signals.send(number, info);
            }
        }
        if let Some(slot) = fallback {
            if (SIGCONT..=22).contains(&signal) {
                self.slots[group].shared_jobs.queue(signal, info);
            } else {
                self.slots[slot].signals.send(number, info)?;
            }
        }
        Ok(())
    }

    pub(super) fn claim_shared_jobs(&mut self, wanted: u64) {
        let slot = self.active;
        let task = &self.slots[slot];
        let group = task.group;
        let mut available = self.slots[group].shared_jobs.mask & (!task.signals.blocked | wanted);
        if available == 0 {
            return;
        }
        while available != 0 {
            let signal = available.trailing_zeros() + 1;
            let info = self.slots[group].shared_jobs.take(signal).unwrap();
            // All are standard signals; enqueueing cannot need an allocation.
            self.slots[slot]
                .signals
                .send(signal as usize, info)
                .unwrap();
            available &= available - 1;
        }
        if let State::SignalWait { mask, .. } = self.slots[slot].state
            && self.slots[slot].signals.waited(mask).is_some()
        {
            self.slots[slot].state = State::Ready;
        }
        self.wake_signaled();
    }

    // A group is orphaned when no live member has a parent outside the group
    // in the same session. The implicit suite supervisor (PID 1) is init.
    pub(super) fn orphaned_pgroup(&self, group: usize) -> bool {
        let leader = &self.slots[group];
        !self.slots[..LIMIT].iter().any(|member| {
            member.state.is_live()
                && member.pgid == leader.pgid
                && self.slots[..LIMIT].iter().any(|parent| {
                    parent.state.is_live()
                        && parent.id.pid == member.id.parent_pid
                        && parent.pgid != leader.pgid
                        && parent.sid == leader.sid
                })
        })
    }

    pub(super) fn take_job_stop(&mut self) {
        let slot = self.active;
        let group = self.slots[slot].group;
        if self.slots[group].stopped || self.slots[slot].signals.kill_pending() {
            return;
        }
        while let Some(signal) = self.slots[slot].signals.default_stop() {
            self.slots[slot].signals.consume(signal);
            if signal == SIGSTOP as usize || !self.orphaned_pgroup(group) {
                self.job_transition(group, true, (signal as i32) << 8 | 0x7f);
                self.wake_signaled();
                break;
            }
        }
    }

    fn job_transition(&mut self, group: usize, stopped: bool, status: i32) {
        self.slots[group].stopped = stopped;
        self.slots[group].job_event = Some(status);
        self.notify_parent(group, status, true);
    }

    pub(super) fn notify_parent(&mut self, child: usize, status: i32, job_control: bool) {
        let id = self.slots[child].id;
        let Some(parent) = self.slots[..LIMIT]
            .iter()
            .position(|task| task.state.is_live() && task.id.pid == id.parent_pid)
        else {
            return;
        };
        for task in self.slots.iter_mut() {
            if task.group == parent && task.state == State::Waiting {
                task.state = State::Ready;
            }
        }
        if !job_control
            || self.actions[parent].0[SIGCHLD - 1].flags & crate::la_signals::SA_NOCLDSTOP == 0
        {
            let _ = self.send_process_signal(parent, SIGCHLD, SignalInfo::child(id.pid, status));
        }
    }

    /// Only a stopped group which loses its last external parent in the same
    /// session needs SIGHUP/SIGCONT. Capture candidates before reparenting.
    pub(super) fn stopped_groups_with_parent(&self) -> [bool; LIMIT] {
        core::array::from_fn(|slot| self.slots[slot].stopped && !self.orphaned_pgroup(slot))
    }

    pub(super) fn resume_new_orphans(&mut self, before: [bool; LIMIT]) {
        for (member, was_linked) in before.into_iter().enumerate() {
            // An earlier SIGCONT in this loop already cleared stopped for its whole group.
            if was_linked && self.slots[member].stopped && self.orphaned_pgroup(member) {
                let pgid = self.slots[member].pgid;
                for signal in [1, SIGCONT as usize] {
                    for slot in 0..LIMIT {
                        let process = &self.slots[slot];
                        if process.pgid == pgid && process.state.is_live() {
                            let _ = self.send_process_signal(slot, signal, SignalInfo::KERNEL);
                        }
                    }
                }
            }
        }
    }
}
