// SPDX-License-Identifier: GPL-3.0-only
//! Linux process groups and sessions for the single-hart RISC-V disk suite.
use super::{PidHandle, RUN, Run, TaskControlBlock, current_task};
use crate::sync::UPSafeCell;
use alloc::sync::Arc;

struct Ids {
    // Group and session members keep the number reserved after its leader is reaped.
    pgid: Arc<PidHandle>,
    sid: Arc<PidHandle>,
    execed: bool,
}

pub(crate) struct Membership(Arc<UPSafeCell<Ids>>);

impl Membership {
    fn new(pgid: Arc<PidHandle>, sid: Arc<PidHandle>) -> Self {
        // SAFETY: the suite runs on one hart and never schedules with a borrow held.
        Self(Arc::new(unsafe {
            UPSafeCell::new(Ids {
                pgid,
                sid,
                execed: false,
            })
        }))
    }

    pub(crate) fn initial() -> Self {
        let supervisor = &RUN.exclusive_access().pid;
        Self::new(supervisor.clone(), supervisor.clone())
    }

    pub(crate) fn child(&self, thread: bool) -> Self {
        if thread {
            return Self(self.0.clone());
        }
        let ids = self.0.exclusive_access();
        Self::new(ids.pgid.clone(), ids.sid.clone())
    }

    pub(crate) fn did_exec(&self) {
        self.0.exclusive_access().execed = true;
    }

    #[cfg(feature = "ltp-job-groups")]
    pub(super) fn lead_group(&self, pid: Arc<PidHandle>) {
        self.0.exclusive_access().pgid = pid;
    }

    pub(super) fn group_handle(&self) -> Arc<PidHandle> {
        self.0.exclusive_access().pgid.clone()
    }

    pub(super) fn pgid(&self) -> usize {
        self.0.exclusive_access().pgid.0
    }

    pub(super) fn sid(&self) -> usize {
        self.0.exclusive_access().sid.0
    }
}

impl Run {
    // Auto-reaped tasks may still be retained until the scheduler's idle stack can free them.
    pub(super) fn visible_tasks(&self) -> impl Iterator<Item = &Arc<TaskControlBlock>> {
        self.tasks().filter(|t| {
            let inner = t.inner_exclusive_access();
            !inner.is_zombie() || inner.parent.is_some()
        })
    }

    fn group(&self, pgid: usize, sid: usize) -> Option<Arc<PidHandle>> {
        if pgid == self.pid.0 && sid == self.pid.0 {
            return Some(self.pid.clone());
        }
        self.visible_tasks()
            .filter(|t| t.getpid() == t.tgid())
            .find_map(|t| {
                let ids = t.membership.0.exclusive_access();
                (ids.pgid.0 == pgid && ids.sid.0 == sid).then(|| ids.pgid.clone())
            })
    }
}

pub(crate) fn syscall(id: usize, pid: i32, pgid: i32) -> isize {
    let caller = current_task().expect("running process");
    let run = RUN.exclusive_access();
    let leader = run.leader(caller.tgid());
    let pid = if pid == 0 { leader.tgid() as i32 } else { pid };
    if id == 157 {
        // The caller may have left the group it created while its old members remain.
        let sid = leader.membership.sid();
        if sid == leader.tgid() || run.group(leader.tgid(), sid).is_some() {
            return -1;
        }
        let mut ids = leader.membership.0.exclusive_access();
        ids.pgid = leader.pid.clone();
        ids.sid = leader.pid.clone();
        return leader.tgid() as isize;
    }
    let pgid = if pgid == 0 { pid } else { pgid };
    if id == 154 && pgid < 0 {
        return -22;
    }
    if pid as usize == run.pid.0 && matches!(id, 155 | 156) {
        return run.pid.0 as isize;
    }
    let Some(target) = run.visible_tasks().find(|t| t.getpid() == pid as usize) else {
        return -3;
    };
    match id {
        155 => return target.membership.pgid() as isize,
        156 => return target.membership.sid() as isize,
        _ => {}
    }
    if target.getpid() != target.tgid() {
        return -22;
    }
    let sid = leader.membership.sid();
    if target.tgid() != leader.tgid() {
        let inner = target.inner_exclusive_access();
        let parent = inner.parent.as_ref().and_then(|p| p.upgrade());
        if parent.is_none_or(|p| p.tgid() != leader.tgid()) {
            return -3;
        }
        let ids = target.membership.0.exclusive_access();
        if ids.sid.0 != sid {
            return -1;
        }
        if ids.execed {
            return -13;
        }
    }
    if target.membership.sid() == target.tgid() {
        return -1;
    }
    let group = if pgid == pid {
        target.pid.clone()
    } else if let Some(group) = run.group(pgid as usize, sid) {
        group
    } else {
        return -1;
    };
    target.membership.0.exclusive_access().pgid = group;
    0
}
