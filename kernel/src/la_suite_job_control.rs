// SPDX-License-Identifier: GPL-3.0-only
//! Process-wide job control. A stop preserves each member's syscall and
//! sleep state. Only the group leader holds the parent's waitable event.
use super::*;

impl Tasks<'_> {
    pub(super) fn unblocked(&self, slot: usize) -> bool {
        let t = &self.slots[slot];
        matches!(t.state, State::Ready) && !t.vfork_wait && !self.slots[t.group].stopped
    }

    pub(super) fn runnable(&self, slot: usize) -> bool {
        if self.unblocked(slot) {
            return true;
        }
        let task = &self.slots[slot];
        if task.vfork_wait || !task.state.is_live() || matches!(task.state, State::Exited(_)) {
            return false;
        }
        let group = &self.slots[task.group];
        let shared = group.shared_pending.mask;
        if group.stopped {
            return task.signals.kill_pending(shared);
        }
        if task.signals.pending.mask | shared == 0 {
            return false;
        }
        task.signals.default_stop(shared).is_some()
            || task.signals.caught_ready(shared).is_some()
            || task.signals.fatal(shared).is_some()
            || matches!(task.state, State::SignalWait { mask, .. }
                if task.signals.waited(mask, shared).is_some())
    }

    pub(super) fn pending_queue(&mut self, slot: usize, signal: usize) -> &mut Pending {
        let task = &self.slots[slot];
        if task.signals.pending.mask & (1u64 << (signal - 1)) != 0 {
            &mut self.slots[slot].signals.pending
        } else {
            let group = task.group;
            &mut self.slots[group].shared_pending
        }
    }

    fn prepare_job_signal(&mut self, group: usize, signal: u32) {
        // Both process and thread signals can interrupt an indefinite poll.
        self.quiet.clear();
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
        self.slots[group]
            .shared_pending
            .discard(crate::la_signals::job_opposite_mask(signal));
        if signal == SIGCONT && self.slots[group].stopped {
            self.job_transition(group, false, 0xffff);
        }
    }

    // Count records belonging to the receiver's real UID, but
    // compare with the receiving thread group's limit. An exited leader can
    // still own the shared queue on behalf of its surviving workers.
    fn sigqueue_room(&self, group: usize, number: u32, info: SignalInfo) -> bool {
        if info.bypasses_queue_limit(number) {
            return true;
        }
        let limit = self.slots[group].limits.sigpending.soft;
        let uid = self.slots[group].credentials.uid.real;
        let used: usize = self
            .slots
            .iter()
            .filter(|t| t.state.is_live() && t.credentials.uid.real == uid)
            .map(|t| t.signals.pending.records() + t.shared_pending.records())
            .sum();
        used < limit
    }

    pub(super) fn send_signal(
        &mut self,
        slot: usize,
        number: usize,
        info: SignalInfo,
    ) -> Result<(), isize> {
        let group = self.slots[slot].group;
        self.prepare_job_signal(group, number as u32);
        let room = self.sigqueue_room(group, number as u32, info);
        self.slots[slot].signals.send(number, info, room)?;
        // The recipient is already known for tkill/tgkill. A later disposition
        // change can discard its pending handler after interrupting a blocked wait.
        let task = &self.slots[slot];
        if !self.slots[group].stopped
            && let Some(sig) = task.signals.caught_ready(0)
            && !matches!(task.state, State::SignalWait { mask, .. }
                if task.signals.waited(mask, self.slots[group].shared_pending.mask).is_some())
        {
            self.wake_signal(slot, sig);
        }
        Ok(())
    }

    pub(super) fn send_process_signal(
        &mut self,
        group: usize,
        number: usize,
        info: SignalInfo,
    ) -> Result<(), isize> {
        let signal = number as u32;
        self.prepare_job_signal(group, signal);
        // The leader remains the owner even after its own thread has exited.
        // Another member can dequeue a group signal until the last thread exits.
        // Apply the ignore disposition using the addressed thread's mask.
        // Prefer the live leader even when a worker occupies a lower slot.
        let target = core::iter::once(&self.slots[group])
            .chain(self.slots.iter())
            .find(|t| {
                t.group == group && t.state.is_live() && !matches!(t.state, State::Exited(_))
            });
        if target.is_some_and(|t| t.signals.accepts(signal)) {
            let room = self.sigqueue_room(group, signal, info);
            self.slots[group].shared_pending.queue(signal, info, room)?;
        }
        Ok(())
    }

    // A group is orphaned when no live member has a parent outside the group
    // in the same session. The implicit suite supervisor (PID 1) is init.
    pub(super) fn orphaned_pgroup(&self, group: usize) -> bool {
        let leader = &self.slots[group];
        !self.processes().any(|member| {
            member.state.is_live()
                && member.pgid == leader.pgid
                && self.processes().any(|parent| {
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
        if self.slots[group].stopped
            || self.slots[slot]
                .signals
                .kill_pending(self.slots[group].shared_pending.mask)
        {
            return;
        }
        while let Some(signal) = self.slots[slot]
            .signals
            .default_stop(self.slots[group].shared_pending.mask)
        {
            self.pending_queue(slot, signal).consume(signal);
            if signal == SIGSTOP as usize || !self.orphaned_pgroup(group) {
                self.job_transition(group, true, (signal as i32) << 8 | 0x7f);
                break;
            }
        }
    }

    fn job_transition(&mut self, group: usize, stopped: bool, status: i32) {
        self.quiet.forget_ordinary(group);
        self.slots[group].stopped = stopped;
        self.slots[group].job_event = Some(status);
        self.notify_parent(group, status, true);
    }

    pub(super) fn notify_parent(&mut self, child: usize, status: i32, job_control: bool) {
        let id = self.slots[child].id;
        let Some(parent) = self
            .processes()
            .find(|task| task.state.is_live() && task.id.pid == id.parent_pid)
            .map(|task| task.group)
        else {
            return;
        };
        // Include waiting workers (even those borrowing a process slot),
        // but avoid touching the unused middle of the task table on each exit.
        for index in self.used_slots() {
            let task = &mut self.slots[index];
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
        let mut linked = [false; LIMIT];
        for (slot, entry) in linked[..self.process_end].iter_mut().enumerate() {
            *entry = self.slots[slot].stopped && !self.orphaned_pgroup(slot);
        }
        linked
    }

    pub(super) fn resume_new_orphans(&mut self, before: [bool; LIMIT]) {
        for (member, was_linked) in before[..self.process_end].iter().copied().enumerate() {
            // An earlier SIGCONT in this loop already cleared stopped for its whole group.
            if was_linked && self.slots[member].stopped && self.orphaned_pgroup(member) {
                let pgid = self.slots[member].pgid;
                for signal in [1, SIGCONT as usize] {
                    for slot in 0..self.process_end {
                        let process = &self.slots[slot];
                        if process.is_process(slot)
                            && process.pgid == pgid
                            && process.state.is_live()
                        {
                            let _ = self.send_process_signal(slot, signal, SignalInfo::KERNEL);
                        }
                    }
                }
            }
        }
    }
}
