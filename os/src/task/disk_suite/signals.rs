// SPDX-License-Identifier: GPL-3.0-only
//! Linux signal dispositions are shared by a thread group. A tkill event and
//! its blocked mask belong to the target TID, including across context switches.
use super::{RUN, Run, child_signal::SIGCHLD, signal_frame};
use crate::disk::load_user_bytes;
use crate::linux_times::{CpuTimes, clock_ticks};
use crate::mm::{copy_from_user, copy_to_user};
use crate::sync::UPSafeCell;
use crate::task::task::TaskControlBlockInner;
use crate::task::{TaskStatus, current_task, manager};
use crate::trap::TrapContext;
mod pending;
use alloc::sync::Arc;
use pending::{Event, Pending, Slot};

pub(crate) const ERESTARTSYS: isize = -512;
pub(super) const UNMASKABLE: u64 = bit(9) | bit(19);
const SIGALRM: usize = 14;
const SIGCONT: usize = 18;
const SIGSTOP: usize = 19;
const SIGKILL: usize = 9;
const SA_NOCLDSTOP: usize = 1;
const SA_NOCLDWAIT: usize = 2;
const SA_RESTORER: usize = 0x04000000;
const SA_ONSTACK: usize = 0x08000000;
const SA_RESTART: usize = 0x10000000;
const SA_NODEFER: usize = 0x40000000;
const SA_RESETHAND: usize = 0x80000000;
const SIG_IGN: usize = 1;
// The value 4 is SA_SIGINFO.
const SUPPORTED_FLAGS: usize = SA_NOCLDSTOP
    | SA_NOCLDWAIT
    | 4
    | SA_RESTORER
    | SA_ONSTACK
    | SA_RESTART
    | SA_NODEFER
    | SA_RESETHAND;

const fn bit(n: usize) -> u64 {
    1u64 << (n - 1)
}

#[derive(Copy, Clone, Default)]
struct Action {
    handler: usize,
    flags: usize,
    restorer: usize,
    mask: u64,
}

impl Action {
    fn ignored(self, signo: usize) -> bool {
        self.handler == SIG_IGN || (self.handler == 0 && matches!(signo, 17 | 18 | 23 | 28))
    }

    // Native RV has three words. The historical musl identifies its four-word
    // form with SA_RESTORER and places its trampoline before the mask.
    fn read(
        address: usize,
        mut load: impl FnMut(usize, &mut [u8]) -> Result<(), isize>,
    ) -> Result<Self, isize> {
        let mut wire = [0u8; 24];
        load(address, &mut wire)?;
        let handler = usize::from_ne_bytes(wire[..8].try_into().unwrap());
        let flags = usize::from_ne_bytes(wire[8..16].try_into().unwrap());
        let third = usize::from_ne_bytes(wire[16..].try_into().unwrap());
        let (restorer, mask) = if flags & SA_RESTORER != 0 {
            let mut last = [0; 8];
            load(address.checked_add(24).ok_or(-14isize)?, &mut last)?;
            (third, u64::from_ne_bytes(last))
        } else {
            (0, third as u64)
        };
        Ok(Self {
            handler,
            flags: flags & SUPPORTED_FLAGS,
            restorer,
            mask: mask & !UNMASKABLE,
        })
    }

    fn encode(self, extended: bool) -> ([u8; 32], usize) {
        let mut wire = [0u8; 32];
        let words = if extended {
            [self.handler, self.flags, self.restorer, self.mask as usize]
        } else {
            [self.handler, self.flags, self.mask as usize, 0]
        };
        for (dst, value) in wire.as_chunks_mut::<8>().0.iter_mut().zip(words) {
            dst.copy_from_slice(&value.to_ne_bytes());
        }
        let length = if extended { 32 } else { 24 };
        (wire, length)
    }
}

#[derive(Clone, Copy)]
struct Handlers {
    actions: [Action; 64],
    extended: bool,
}

// CLONE_SIGHAND shares dispositions, not pending signals or job control.
struct ProcessSignals {
    pending: Pending,
    stopped: bool,
}

enum PendingSource {
    Thread(Slot),
    Process(Slot),
}

enum Destination {
    Thread,
    Process,
}

enum SavedMask {
    Poll(u64),
    Suspend(u64),
}

#[derive(Default)]
enum SignalTurn {
    #[default]
    None,
    Resume,
    Yield,
}

pub(crate) struct ThreadSignals {
    turn: SignalTurn,
    handoff_frame: Option<usize>,
    pub(super) blocked: u64,
    shared: Arc<UPSafeCell<ProcessSignals>>,
    handlers: Arc<UPSafeCell<Handlers>>,
    restore_mask: Option<SavedMask>,
    private: Pending,
}

impl Default for ThreadSignals {
    fn default() -> Self {
        Self::new(
            0,
            Handlers {
                actions: [Action::default(); 64],
                extended: false,
            },
        )
    }
}

impl ThreadSignals {
    fn new(blocked: u64, table: Handlers) -> Self {
        // SAFETY: only the active hart reads/writes this table, without scheduling.
        Self {
            turn: SignalTurn::None,
            handoff_frame: None,
            blocked,
            handlers: Arc::new(unsafe { UPSafeCell::new(table) }),
            // SAFETY: process state is accessed on the same single hart.
            shared: Arc::new(unsafe {
                UPSafeCell::new(ProcessSignals {
                    pending: Pending::default(),
                    stopped: false,
                })
            }),
            restore_mask: None,
            private: Pending::default(),
        }
    }

    pub(crate) fn child(&self, thread: bool) -> Self {
        if thread {
            Self {
                turn: SignalTurn::None,
                handoff_frame: None,
                blocked: self.blocked,
                shared: self.shared.clone(),
                handlers: self.handlers.clone(),
                restore_mask: None,
                private: Pending::default(),
            }
        } else {
            Self::new(self.blocked, *self.handlers.exclusive_access())
        }
    }

    pub(super) fn share_handlers(&mut self, parent: &Self) {
        self.handlers = Arc::clone(&parent.handlers);
    }

    /// Called once per return to user mode. After sigreturn let the restored
    /// context run until its next trap before offering another ordinary turn.
    pub(crate) fn take_yield(&mut self) -> bool {
        match core::mem::take(&mut self.turn) {
            SignalTurn::None => false,
            SignalTurn::Yield => true,
            SignalTurn::Resume => {
                self.turn = SignalTurn::Yield;
                false
            }
        }
    }

    pub(super) fn on_group_exit(&mut self) {
        self.private = Pending::default();
        self.shared.exclusive_access().pending = Pending::default();
    }

    pub(crate) fn exec(&mut self) {
        self.turn = SignalTurn::None;
        self.handoff_frame = None;
        if Arc::strong_count(&self.handlers) > 1 {
            let snapshot = *self.handlers.exclusive_access();
            // SAFETY: the new image is not running yet on this single hart.
            self.handlers = Arc::new(unsafe { UPSafeCell::new(snapshot) });
        }
        let mut table = self.handlers.exclusive_access();
        for a in &mut table.actions {
            if a.handler != SIG_IGN {
                *a = Action::default();
            }
        }
        table.extended = false;
    }

    pub(crate) fn stopped(&self) -> bool {
        self.shared.exclusive_access().stopped
    }

    pub(crate) fn can_batch_queries(&self) -> bool {
        matches!(self.turn, SignalTurn::None)
            && self.restore_mask.is_none()
            && self.private.is_empty()
            && self.shared.exclusive_access().pending.is_empty()
    }

    pub(crate) fn can_dispatch(&self) -> bool {
        !self.stopped() || self.next(bit(SIGKILL)).is_some()
    }

    #[cfg(feature = "ltp-target-timeout")]
    pub(crate) fn catches_user_signal(&self) -> bool {
        [10, 12]
            .into_iter()
            .any(|sig| self.action(sig).handler > SIG_IGN)
    }

    fn action(&self, signo: usize) -> Action {
        self.handlers.exclusive_access().actions[signo - 1]
    }

    fn pending<'a>(
        &'a self,
        table: &'a ProcessSignals,
    ) -> impl Iterator<Item = (PendingSource, Event)> + 'a {
        self.private
            .iter()
            .map(|(slot, event)| (PendingSource::Thread(slot), event))
            .chain(
                table
                    .pending
                    .iter()
                    .map(|(slot, event)| (PendingSource::Process(slot), event)),
            )
    }

    fn next(&self, mask: u64) -> Option<(PendingSource, Event)> {
        let table = self.shared.exclusive_access();
        if self.private.is_empty() && table.pending.is_empty() {
            return None;
        }
        self.pending(&table)
            .filter(|(_, ev)| mask & bit(ev.signo) != 0)
            .min_by_key(|(source, ev)| (!matches!(source, PendingSource::Thread(_)), ev.signo))
    }

    fn consume(&mut self, source: PendingSource, signo: usize) {
        match source {
            PendingSource::Thread(slot) => self.private.consume(slot),
            PendingSource::Process(slot) => {
                self.shared.exclusive_access().pending.consume(slot);
                super::itimer::posix_consumed(current_task().unwrap().tgid(), signo);
                if signo == SIGALRM {
                    super::itimer::consumed(current_task().unwrap().tgid());
                }
            }
        }
    }
}

pub(crate) fn sigaction(args: [usize; 6]) -> isize {
    sigaction_with(args, load_user_bytes, |token, addr, bytes| {
        copy_to_user(token, addr as *mut u8, bytes).ok_or(-14)
    })
}

// 两条入口共享信号校验、ABI、未决信号和忽略动作。新动作必须在写回旧值前完整读完。
pub(crate) fn sigaction_with(
    [signo, new, old, size, ..]: [usize; 6],
    load: impl FnMut(usize, &mut [u8]) -> Result<(), isize>,
    store: impl FnOnce(usize, usize, &[u8]) -> Result<(), isize>,
) -> isize {
    if size != 8 || !(1..=64).contains(&signo) || (new != 0 && matches!(signo, 9 | 19)) {
        return -22;
    }
    let change = if new != 0 {
        match Action::read(new, load) {
            Ok(a) => Some(a),
            Err(e) => return e,
        }
    } else {
        None
    };
    let task = current_task().unwrap();
    let ignored = {
        let inner = task.inner_exclusive_access();
        let mut table = inner.signals.handlers.exclusive_access();
        let extended = change.map_or(table.extended, |a| a.flags & SA_RESTORER != 0);
        if old != 0 {
            let (wire, len) = table.actions[signo - 1].encode(extended);
            if let Err(e) = store(inner.get_user_token(), old, &wire[..len]) {
                return e;
            }
        }
        let Some(action) = change else { return 0 };
        table.actions[signo - 1] = action;
        if signo == SIGALRM && action.ignored(signo) {
            super::itimer::consumed(task.tgid());
        }
        table.extended = extended;
        action.ignored(signo)
    };
    if ignored {
        let handlers = task.inner_exclusive_access().signals.handlers.clone();
        for member in RUN.exclusive_access().tasks() {
            let mut inner = member.inner_exclusive_access();
            if Arc::ptr_eq(&inner.signals.handlers, &handlers) {
                inner
                    .signals
                    .shared
                    .exclusive_access()
                    .pending
                    .discard(signo);
                inner.signals.private.discard(signo);
            }
        }
    }
    0
}

pub(super) fn notify_job_signal(parent: &TaskControlBlockInner) -> bool {
    parent.signals.action(SIGCHLD).flags & SA_NOCLDSTOP == 0
}

pub(crate) fn auto_reap(parent: &TaskControlBlockInner) -> bool {
    let a = parent.signals.action(SIGCHLD);
    a.handler == SIG_IGN || a.flags & SA_NOCLDWAIT != 0
}

fn queue(
    inner: &mut TaskControlBlockInner,
    mut event: Event,
    room: bool,
    destination: Destination,
) -> Result<(bool, bool), isize> {
    let signo = event.signo;
    let action = inner.signals.action(signo);
    let blocked = inner.signals.blocked & bit(signo) != 0;
    let waited =
        matches!(inner.task_status, TaskStatus::WaitingForSignal(set) if set & bit(signo) != 0);
    // A blocked signal is still available to sigtimedwait.
    if action.ignored(signo) && !blocked && !waited {
        return Ok((false, false));
    }
    event.handoff = event.handoff
        && action.handler > SIG_IGN
        && !blocked
        && !waited
        && inner.scheduling.priority == 0
        && !matches!(inner.task_status, TaskStatus::WaitingForVfork(_))
        && !inner.signals.stopped();
    let fresh = match destination {
        Destination::Process => inner
            .signals
            .shared
            .exclusive_access()
            .pending
            .push(event, room)?,
        Destination::Thread => inner.signals.private.push(event, room)?,
    };
    Ok((
        waited || (!blocked && !action.ignored(signo)),
        fresh && event.handoff,
    ))
}

#[cfg(feature = "ltp-target-timeout")]
pub(super) fn kill_target(pid: usize) {
    send_group(&RUN.exclusive_access(), pid, Event::new(SIGKILL, 128, 0));
}

pub(super) fn raise_posix(n: crate::linux_posix_timers::Notice) -> bool {
    let run = RUN.exclusive_access();
    if send_group(&run, n.group, Event::timer(n)) != 0 {
        return false;
    }
    run.tasks()
        .find(|t| t.tgid() == n.group)
        .is_some_and(|task| {
            let inner = task.inner_exclusive_access();
            let table = inner.signals.shared.exclusive_access();
            table.pending.iter().any(|(_, ev)| ev.signo == n.signal)
        })
}

pub(super) fn raise_cpu(tgid: usize, signal: usize) {
    // Process-directed SI_KERNEL, not a POSIX timer ID or thread signal.
    send_group(&RUN.exclusive_access(), tgid, Event::new(signal, 128, 0));
}

pub(super) fn raise_alarm(tgid: usize) -> bool {
    let run = RUN.exclusive_access();
    let live = || {
        run.tasks().filter(|t| {
            t.tgid() == tgid
                && !matches!(
                    t.inner_exclusive_access().task_status,
                    TaskStatus::Zombie | TaskStatus::ExitedThread
                )
        })
    };
    let Some(member) = live().next() else {
        return false;
    };
    let wake = live().find(|t| {
        let inner = t.inner_exclusive_access();
        inner.signals.blocked & bit(SIGALRM) == 0
            || matches!(inner.task_status,TaskStatus::WaitingForSignal(mask) if mask & bit(SIGALRM) != 0)
    }).cloned();
    {
        let inner = member.inner_exclusive_access();
        let mut table = inner.signals.shared.exclusive_access();
        if inner.signals.action(SIGALRM).ignored(SIGALRM) {
            return false;
        }
        // Interval timers share the standard SIGALRM pending bit with kill
        // and sigqueue; the first sender supplies the retained siginfo.
        if table
            .pending
            .push(Event::new(SIGALRM, 128, 0), true)
            .is_err()
        {
            return false;
        }
    }
    drop(run);
    if let Some(task) = wake {
        manager::interrupt_for_signal(task);
    }
    true
}

/// The raw waitid ABI only writes signo/errno/code and pid/uid/status.
pub(super) fn write_waitid_info(
    token: usize,
    address: usize,
    child: Option<(usize, i32)>,
) -> Result<(), isize> {
    if address != 0 {
        let data = address.checked_add(16).ok_or(-14isize)?;
        let wire = child
            .map(|(pid, code)| Event::child(pid, code, 0, 0))
            .unwrap_or_default()
            .info();
        copy_to_user(token, address as *mut u8, &wire[..12]).ok_or(-14isize)?;
        copy_to_user(token, data as *mut u8, &wire[16..28]).ok_or(-14isize)?;
    }
    Ok(())
}

pub(super) fn queue_child(run: &Run, parent_tgid: usize, pid: usize, status: i32, times: CpuTimes) {
    if run
        .leader(parent_tgid)
        .inner_exclusive_access()
        .signals
        .action(SIGCHLD)
        .handler
        == SIG_IGN
    {
        return;
    }
    let hz = crate::timer::frequency() as u64;
    let event = Event::child(
        pid,
        status,
        clock_ticks(times.user, hz),
        clock_ticks(times.system, hz),
    );
    send_group(run, parent_tgid, event);
}

/// A write to a closed pipe or stream raises SIGPIPE in the caller.
pub(crate) fn broken_pipe() {
    let task = current_task().expect("broken pipe in a disk task");
    let sender = task.tgid();
    let _ = queue(
        &mut task.inner_exclusive_access(),
        Event::new(13, 0, sender),
        true,
        Destination::Thread,
    );
}

pub(crate) fn send_sigpoll_pid(pid: usize, signo: usize, fd: i32) -> isize {
    if !(1..=64).contains(&signo) {
        return -22;
    }
    let run = RUN.exclusive_access();
    send_group(&run, pid, Event::sigpoll(signo, 5, 0x441, fd))
}

pub(crate) fn send_sigpoll_tid(tid: usize, signo: usize, fd: i32) -> isize {
    if !(1..=64).contains(&signo) {
        return -22;
    }
    let run = RUN.exclusive_access();
    let Some(target) = run.tasks().find(|t| t.getpid() == tid) else {
        return -3;
    };
    send_to(
        &run,
        target,
        Event::sigpoll(signo, 5, 0x441, fd),
        Destination::Thread,
    )
}

pub(crate) fn send_sigpoll_pgrp(pgid: usize, signo: usize, fd: i32) -> isize {
    if !(1..=64).contains(&signo) {
        return -22;
    }
    let run = RUN.exclusive_access();
    let ev = Event::sigpoll(signo, 5, 0x441, fd);
    for leader in run.visible_tasks().filter(|t| t.getpid() == t.tgid()) {
        if leader.membership.pgid() == pgid {
            let _ = send_group(&run, leader.tgid(), ev);
        }
    }
    0
}

// Only directed, standard signals between ordinary tasks request a turn.
// A broadcast must finish visiting its targets before any dispatch.
fn directed_event(
    caller: &crate::task::TaskControlBlock,
    signo: usize,
    code: i32,
    peer: bool,
) -> Event {
    let mut event = Event::new(signo, code, caller.tgid());
    event.handoff = peer
        && (1..32).contains(&signo)
        && caller.inner_exclusive_access().scheduling.priority == 0;
    event
}

pub(crate) fn tkill(tgid: Option<i32>, tid: usize, signo: usize) -> isize {
    let tid = tid as i32;
    let signo = signo as i32;
    if tid <= 0 || tgid.is_some_and(|tgid| tgid <= 0) || !(0..=64).contains(&signo) {
        return -22;
    }
    let run = RUN.exclusive_access();
    let target = run
        .tasks()
        .find(|t| t.getpid() == tid as usize && tgid.is_none_or(|id| t.tgid() == id as usize));
    let Some(target) = target else {
        return -3;
    };
    let caller = current_task().unwrap();
    send_to(
        &run,
        target,
        directed_event(
            &caller,
            signo as usize,
            -6,
            target.getpid() != caller.getpid(),
        ),
        Destination::Thread,
    )
}

pub(crate) fn kill(pid: usize, signo: usize) -> isize {
    let pid = pid as i32;
    let signo = signo as i32;
    if !(0..=64).contains(&signo) {
        return -22;
    }
    let signo = signo as usize;
    let caller = current_task().unwrap();
    let sender = caller.tgid();
    let group = caller.membership.pgid();
    let run = RUN.exclusive_access();
    // A positive PID names one group. Check visibility only for the candidate.
    if pid > 0 {
        let Some(leader) = run
            .tasks()
            .find(|t| t.getpid() == pid as usize && t.tgid() == pid as usize)
        else {
            return -3;
        };
        let inner = leader.inner_exclusive_access();
        if inner.is_zombie() && inner.parent.is_none() {
            return -3;
        }
        drop(inner);
        return send_group(
            &run,
            pid as usize,
            directed_event(&caller, signo, 0, pid as usize != sender),
        );
    }
    let mut found = false;
    for leader in run.visible_tasks().filter(|t| t.getpid() == t.tgid()) {
        let tgid = leader.tgid();
        if !(match pid {
            -1 => tgid != sender,
            0 => leader.membership.pgid() == group,
            _ => pid.unsigned_abs() as usize == leader.membership.pgid(),
        }) {
            continue;
        }
        let result = send_group(&run, tgid, Event::new(signo, 0, sender));
        if result != -3 {
            found = true;
            if result != 0 {
                return result;
            }
        }
    }
    if found { 0 } else { -3 }
}

pub(crate) fn rt_sigqueueinfo([pid, signo, address, ..]: [usize; 6]) -> isize {
    let pid = pid as i32;
    let signo = signo as i32;
    let event = match Event::from_user(signo as usize, address) {
        Ok(event) => event,
        Err(error) => return error,
    };
    // SI_USER, SI_TKILL and kernel codes are reserved when addressing another task.
    if (event.code >= 0 || event.code == -6) && pid != current_task().unwrap().getpid() as i32 {
        return -1;
    }
    let run = RUN.exclusive_access();
    let Some(target) = run.visible_tasks().find(|t| t.getpid() == pid as usize) else {
        return -3;
    };
    if !(0..=64).contains(&signo) {
        return -22;
    }
    // A TID names its thread group. Any member may claim the shared record.
    send_group(&run, target.tgid(), event)
}

fn send_group(run: &Run, tgid: usize, event: Event) -> isize {
    let mut live = run.tasks().filter(|t| {
        t.tgid() == tgid
            && !matches!(
                t.inner_exclusive_access().task_status,
                TaskStatus::ExitedThread | TaskStatus::Zombie
            )
    });
    let Some(first) = live.next() else {
        return 0; // An unreaped zombie still has a PID.
    };
    if event.signo == 0 {
        return 0;
    }
    let mask = bit(event.signo);
    let ignored = first
        .inner_exclusive_access()
        .signals
        .action(event.signo)
        .ignored(event.signo);
    let mut target = first;
    for member in core::iter::once(first).chain(live) {
        let inner = member.inner_exclusive_access();
        let blocked = inner.signals.blocked & mask != 0;
        let waited =
            matches!(inner.task_status, TaskStatus::WaitingForSignal(set) if set & mask != 0);
        if waited || (!blocked && !ignored) {
            target = member;
            break;
        }
        // With the default SIGCHLD disposition a blocked signal is still
        // available to sigtimedwait, including in a different parent thread.
        if ignored && blocked {
            target = member;
        }
    }
    send_to(run, target, event, Destination::Process)
}

/// SIGSTOP and SIGCONT change the whole group on the boot hart. Keep
/// scheduling eligibility separate from each thread's existing wait reason.
fn job_signal(run: &Run, tgid: usize, signo: usize) {
    let leader = run.leader(tgid);
    let opposite = if signo == SIGCONT {
        SIGSTOP..=22
    } else {
        SIGCONT..=SIGCONT
    };
    for member in run.tasks().filter(|t| t.tgid() == tgid) {
        let mut inner = member.inner_exclusive_access();
        for number in opposite.clone() {
            inner.signals.private.discard(number);
        }
    }
    let mut inner = leader.inner_exclusive_access();
    let mut shared = inner.signals.shared.exclusive_access();
    for number in opposite {
        shared.pending.discard(number);
    }
    let stopped = signo == SIGSTOP;
    if shared.stopped == stopped {
        return;
    }
    shared.stopped = stopped;
    drop(shared);
    let status = if stopped {
        ((SIGSTOP as i32) << 8) | 0x7f
    } else {
        0xffff
    };
    inner.job_event = Some(status);
    drop(inner);
    super::process::notify_parent(run, &leader, status);
}

fn send_to(
    run: &Run,
    target: &Arc<crate::task::TaskControlBlock>,
    event: Event,
    destination: Destination,
) -> isize {
    let signo = event.signo;
    // Account per real UID, counting a shared queue only at its leader
    // even when that leader has exited before its last worker.
    let room = signo == 0 || (signo < 32 && event.code >= 0) || {
        let uid = target.credentials.exclusive_access().uid.real;
        let used: usize = run
            .tasks()
            .filter(|task| task.credentials.exclusive_access().uid.real == uid)
            .map(|task| {
                let inner = task.inner_exclusive_access();
                let private = if matches!(
                    inner.task_status,
                    TaskStatus::ExitedThread | TaskStatus::Zombie
                ) {
                    0
                } else {
                    inner.signals.private.records()
                };
                let shared =
                    if task.getpid() == task.tgid() && inner.task_status != TaskStatus::Zombie {
                        inner.signals.shared.exclusive_access().pending.records()
                    } else {
                        0
                    };
                private + shared
            })
            .sum();
        used < target.resource_limits.sigpending_soft()
    };
    let mut inner = target.inner_exclusive_access();
    if matches!(
        inner.task_status,
        TaskStatus::ExitedThread | TaskStatus::Zombie
    ) {
        return -3;
    }
    if signo == 0 {
        return 0;
    }
    if matches!(signo, SIGSTOP | SIGCONT) {
        drop(inner);
        job_signal(run, target.tgid(), signo);
        if signo == SIGSTOP {
            return 0;
        }
        // CONT resumes the group even if blocked or ignored. Its disposition
        // and mask still govern delivery to a user handler or signal waiter.
        inner = target.inner_exclusive_access();
    }
    if matches!(signo, 20..=22) && inner.signals.action(signo).handler == 0 {
        return -95; // Default terminal stops require orphaned-process-group handling.
    }
    match queue(&mut inner, event, room, destination) {
        Ok((wake, handoff)) => {
            drop(inner);
            if wake {
                manager::interrupt_for_signal(target.clone());
            }
            // RUN and the caller's task references still exist here. Only
            // request a yield. The user-return path performs the switch.
            if handoff {
                current_task()
                    .unwrap()
                    .inner_exclusive_access()
                    .signals
                    .turn = SignalTurn::Yield;
            }
            0
        }
        Err(e) => e,
    }
}

pub(crate) fn dequeue_waited(
    inner: &mut TaskControlBlockInner,
    mask: u64,
    address: usize,
) -> Result<Option<usize>, isize> {
    let Some((source, event)) = inner.signals.next(mask) else {
        return Ok(None);
    };
    if address != 0 {
        copy_to_user(inner.get_user_token(), address as *mut u8, &event.info()).ok_or(-14isize)?;
    }
    inner.signals.consume(source, event.signo);
    Ok(Some(event.signo))
}

fn next_action(inner: &TaskControlBlockInner) -> Option<Action> {
    let table = inner.signals.shared.exclusive_access();
    if inner.signals.private.is_empty() && table.pending.is_empty() {
        return None;
    }
    inner
        .signals
        .pending(&table)
        .filter(|(_, e)| {
            inner.signals.blocked & bit(e.signo) == 0
                && !inner.signals.action(e.signo).ignored(e.signo)
        })
        .min_by_key(|(source, e)| (!matches!(source, PendingSource::Thread(_)), e.signo))
        .map(|(_, e)| inner.signals.action(e.signo))
}

pub(crate) fn has_deliverable(inner: &TaskControlBlockInner) -> bool {
    next_action(inner).is_some()
}

pub(crate) fn current_has_deliverable() -> bool {
    current_task().is_some_and(|task| has_deliverable(&task.inner_exclusive_access()))
}

fn replace_user_mask(address: usize, size: usize) -> Result<u64, isize> {
    if size != size_of::<u64>() {
        return Err(-22);
    }
    let mut bytes = [0; 8];
    load_user_bytes(address, &mut bytes)?;
    let task = current_task().unwrap();
    let mut inner = task.inner_exclusive_access();
    let mask = u64::from_ne_bytes(bytes) & !UNMASKABLE;
    Ok(core::mem::replace(&mut inner.signals.blocked, mask))
}

// 临时掩码只在这次等待期间生效。返回的旧值供正常完成或信号处理时恢复，
// 空地址表示未请求替换，不能把它解释成要求解除所有屏蔽。
/// The kernel ppoll ABI validates the sigset size only when a mask was supplied.
pub(crate) fn begin_poll_mask(address: usize, size: usize) -> Result<Option<u64>, isize> {
    if address == 0 {
        return Ok(None);
    }
    replace_user_mask(address, size).map(Some)
}

pub(crate) fn sigaltstack(new: usize, old: usize) -> isize {
    let task = current_task().unwrap();
    let mut inner = task.inner_exclusive_access();
    let token = inner.get_user_token();
    let sp = inner.get_trap_cx().x[2];
    inner
        .altstack
        .syscall(
            new,
            old,
            sp,
            |addr, bytes| copy_from_user(token, addr as *const u8, bytes).ok_or(-14),
            |addr, bytes| copy_to_user(token, addr as *mut u8, bytes).ok_or(-14),
        )
        .map_or_else(|error| error, |()| 0)
}

pub(crate) fn sigsuspend(address: usize, size: usize) -> isize {
    let old = match replace_user_mask(address, size) {
        Ok(mask) => mask,
        Err(errno) => return errno,
    };
    // The return path waits for delivery before resuming user code. The
    // handler's frame saves EINTR even if its disposition has SA_RESTART.
    current_task()
        .unwrap()
        .inner_exclusive_access()
        .signals
        .restore_mask = Some(SavedMask::Suspend(old));
    -4
}

pub(crate) fn end_poll_mask(old: Option<u64>, interrupted: bool) {
    let Some(old) = old else { return };
    let task = current_task().unwrap();
    let mut inner = task.inner_exclusive_access();
    if interrupted {
        // Deliver with the temporary mask still installed. rt_sigreturn restores
        // the outer mask, even if that mask would block the delivered signal.
        inner.signals.restore_mask = Some(SavedMask::Poll(old));
    } else {
        inner.signals.blocked = old;
    }
}

/// Linux reports pending signals that are currently blocked by this process.
pub(crate) fn sigpending(address: usize, size: usize) -> isize {
    if size > size_of::<u64>() {
        return -22;
    }
    let task = current_task().unwrap();
    let inner = task.inner_exclusive_access();
    let table = inner.signals.shared.exclusive_access();
    let mask = inner
        .signals
        .pending(&table)
        .fold(0, |mask, (_, e)| mask | bit(e.signo))
        & inner.signals.blocked;
    copy_to_user(
        inner.get_user_token(),
        address as *mut u8,
        &mask.to_ne_bytes()[..size],
    )
    .map_or(-14, |_| 0)
}

pub(crate) fn restart_syscall() -> bool {
    let task = current_task().unwrap();
    let inner = task.inner_exclusive_access();
    next_action(&inner).is_none_or(|a| a.flags & SA_RESTART != 0)
}

/// Use the actual interrupted PC for both asynchronous signals and synchronous
/// faults. A handler can repair the mapping, adjust its ucontext or terminate.
fn install_handler(
    inner: &mut TaskControlBlockInner,
    inline: Option<&mut TrapContext>,
    signo: usize,
    info: &[u8; 128],
    action: Action,
    restore_mask: u64,
) -> Result<(), isize> {
    let restore = (action.flags & SA_RESTORER != 0).then_some(action.restorer);
    signal_frame::FrameState::new(inner, inline).install(
        signo,
        info,
        action.handler,
        restore,
        restore_mask,
        action.flags & SA_ONSTACK != 0,
    )?;
    if action.flags & SA_RESETHAND != 0 {
        inner.signals.handlers.exclusive_access().actions[signo - 1] = Action::default();
    }
    inner.signals.blocked = (inner.signals.blocked
        | action.mask
        | if action.flags & SA_NODEFER == 0 {
            bit(signo)
        } else {
            0
        })
        & !UNMASKABLE;
    Ok(())
}

/// A hardware page fault belongs to this thread. Suppressing or blocking its
/// signal cannot make the faulting instruction succeed.
pub(crate) fn page_fault(address: usize, access: u8) -> Result<(), usize> {
    let task = current_task().unwrap();
    let mut inner = task.inner_exclusive_access();
    let (signo, code) = inner.memory_set.page_fault_signal(address, access);
    let action = inner.signals.action(signo);
    let mask = inner.signals.blocked;
    if mask & bit(signo) != 0 || action.handler <= SIG_IGN {
        return Err(signo);
    }
    let mut info = [0; 128];
    info[0..4].copy_from_slice(&(signo as i32).to_ne_bytes());
    info[8..12].copy_from_slice(&code.to_ne_bytes());
    info[16..24].copy_from_slice(&address.to_ne_bytes());
    install_handler(&mut inner, None, signo, &info, action, mask).map_err(|_| 11usize)
}

pub(crate) fn deliver_current() {
    let fatal = loop {
        // A stopped group or sigsuspend may reschedule inside this loop.
        // Refresh the CPU sampling interrupt on each return from a wait.
        super::itimer::before_user_return();
        let task = current_task().unwrap();
        let mut inner = task.inner_exclusive_access();
        if inner.signals.stopped() {
            if inner.signals.next(bit(SIGKILL)).is_some() {
                break SIGKILL;
            }
            // A thread can stop its own group in a syscall. Yield before the
            // first user instruction after that syscall, with no borrows held.
            drop(inner);
            drop(task);
            crate::task::suspend_current_and_run_next();
            continue;
        }
        let blocked = inner.signals.blocked;
        let Some((source, event)) = inner.signals.next(!blocked) else {
            match inner.signals.restore_mask {
                Some(SavedMask::Suspend(_)) => {
                    // On this hart no signal can arrive between the queue
                    // check and parking. Recheck on wake: a sibling can take
                    // a shared signal before this thread is scheduled again.
                    drop(inner);
                    drop(task);
                    crate::task::sleep_until(usize::MAX);
                    continue;
                }
                Some(SavedMask::Poll(old)) => {
                    inner.signals.blocked = old;
                    inner.signals.restore_mask = None;
                }
                None => {}
            }
            return;
        };
        inner.signals.consume(source, event.signo);
        let action = inner.signals.action(event.signo);
        if action.ignored(event.signo) {
            continue;
        }
        if action.handler == 0 {
            break event.signo;
        }
        let outer_mask = match inner.signals.restore_mask.take() {
            Some(SavedMask::Poll(old) | SavedMask::Suspend(old)) => old,
            None => blocked,
        };
        if install_handler(
            &mut inner,
            None,
            event.signo,
            &event.info(),
            action,
            outer_mask,
        )
        .is_err()
        {
            break 11; // invalid handler, return trampoline or user stack
        }
        if event.handoff && inner.scheduling.priority == 0 {
            let frame = inner.get_trap_cx().x[2];
            inner.signals.handoff_frame = Some(frame);
        }
        return;
    };
    super::fatal_signal(fatal);
}

/// A caught standard signal to a sole thread with empty queues has exactly
/// one recipient and is delivered before the sender can execute again.
/// No wakeups, job-control actions, timers or saved masks may be bypassed.
/// On a miss leave the trapped ecall available to the ordinary signal path.
pub(crate) fn resident_signal(cx: &mut TrapContext) -> Option<()> {
    let task = current_task()?;
    let sender = task.tgid();
    let mut inner = task.inner_exclusive_access();
    if !inner.signals.can_batch_queries()
        || inner.signals.handoff_frame.is_some()
        || inner.signals.stopped()
        || Arc::strong_count(&inner.signals.shared) != 1
        || task.getpid() != sender
    {
        return None;
    }
    if cx.x[17] == 139 {
        let mask = signal_frame::FrameState::new(&mut inner, Some(cx))
            .restore()
            .ok()?;
        inner.signals.blocked = mask & !UNMASKABLE;
        return Some(());
    }
    let pid = cx.x[10] as i32;
    let signo = cx.x[11] as u32 as usize;
    if pid <= 0 || pid as usize != sender || signo >= 32 || matches!(signo, 9 | SIGALRM | 18..=22) {
        return None;
    }
    if signo == 0 {
        cx.sepc += 4;
        cx.x[10] = 0;
        return Some(());
    }
    let action = inner.signals.action(signo);
    let mask = inner.signals.blocked;
    if action.handler <= SIG_IGN || action.flags & SA_RESETHAND != 0 || mask & bit(signo) != 0 {
        return None;
    }
    let original = cx.x[10];
    cx.sepc += 4;
    cx.x[10] = 0;
    let info = Event::new(signo, 0, sender).info();
    if install_handler(&mut inner, Some(cx), signo, &info, action, mask).is_err() {
        cx.x[10] = original;
        cx.sepc -= 4;
        return None;
    }
    Some(())
}

// sigreturn 恢复被打断程序的栈、寄存器和下一条指令位置。普通系统调用的
// 返回流程会覆盖刚恢复的返回值寄存器，所以此入口不向分发器返回数值。
pub(crate) fn sigreturn() -> ! {
    let ok = {
        let t = current_task().unwrap();
        let mut inner = t.inner_exclusive_access();
        let frame = inner.get_trap_cx().x[2];
        match signal_frame::FrameState::new(&mut inner, None).restore() {
            Ok(mask) => {
                inner.signals.blocked = mask & !UNMASKABLE;
                if inner.signals.handoff_frame == Some(frame) {
                    inner.signals.handoff_frame = None;
                    inner.signals.turn = SignalTurn::Resume;
                }
                true
            }
            Err(_) => false,
        }
    };
    if !ok {
        super::fatal_signal(11);
    }
    crate::trap::trap_return()
}
