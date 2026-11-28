// SPDX-License-Identifier: GPL-3.0-only
//! Signal state for the single-threaded disk processes. Fork copies the
//! dispositions and mask, while exec discards caught dispositions.
use super::{RUN, child_signal::SIGCHLD, signal_frame};
use crate::disk::load_user_bytes;
use crate::linux_times::{CpuTimes, clock_ticks};
use crate::mm::copy_to_user;
use crate::task::task::TaskControlBlockInner;
use crate::task::{TaskStatus, current_task, manager};
use alloc::boxed::Box;
use alloc::collections::VecDeque;

pub(crate) const ERESTARTSYS: isize = -512;
pub(super) const UNMASKABLE: u64 = bit(9) | bit(19);
const SA_NOCLDWAIT: usize = 2;
const SA_RESTORER: usize = 0x04000000;
const SA_RESTART: usize = 0x10000000;
const SA_NODEFER: usize = 0x40000000;
const SA_RESETHAND: usize = 0x80000000;
const SIG_IGN: usize = 1;
// These also include SA_NOCLDSTOP (no job control), SA_SIGINFO and SA_ONSTACK
// (the suite currently has no alternate stack to switch to).
const SUPPORTED_FLAGS: usize =
    1 | SA_NOCLDWAIT | 4 | SA_RESTORER | 0x08000000 | SA_RESTART | SA_NODEFER | SA_RESETHAND;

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
    fn read(address: usize) -> Result<Self, isize> {
        let mut wire = [0u8; 24];
        load_user_bytes(address, &mut wire)?;
        let handler = usize::from_ne_bytes(wire[..8].try_into().unwrap());
        let flags = usize::from_ne_bytes(wire[8..16].try_into().unwrap());
        let third = usize::from_ne_bytes(wire[16..].try_into().unwrap());
        let (restorer, mask) = if flags & SA_RESTORER != 0 {
            let mut last = [0; 8];
            load_user_bytes(address.checked_add(24).ok_or(-14isize)?, &mut last)?;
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

    fn store(self, token: usize, address: usize, extended: bool) -> Result<(), isize> {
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
        copy_to_user(token, address as *mut u8, &wire[..length]).ok_or(-14)
    }
}

#[derive(Clone)]
struct Dispositions {
    actions: [Action; 64],
    extended: bool,
}

#[derive(Clone, Copy)]
struct Event {
    signo: usize,
    sender: usize,
    code: i32,
    status: i32,
    user: u64,
    system: u64,
}

impl Event {
    fn info(self) -> [u8; 128] {
        let mut info = [0u8; 128];
        info[0..4].copy_from_slice(&(self.signo as i32).to_ne_bytes());
        info[8..12].copy_from_slice(&self.code.to_ne_bytes());
        info[16..20].copy_from_slice(&(self.sender as i32).to_ne_bytes());
        info[24..28].copy_from_slice(&self.status.to_ne_bytes());
        info[32..40].copy_from_slice(&self.user.to_ne_bytes());
        info[40..48].copy_from_slice(&self.system.to_ne_bytes());
        info
    }
}

pub(crate) struct ProcessSignals {
    pub(super) blocked: u64,
    actions: Box<Dispositions>,
    restore_mask: Option<u64>,
    events: VecDeque<Event>,
}

impl Default for ProcessSignals {
    fn default() -> Self {
        Self::new(
            0,
            Dispositions {
                actions: [Action::default(); 64],
                extended: false,
            },
        )
    }
}

impl ProcessSignals {
    fn new(blocked: u64, table: Dispositions) -> Self {
        Self {
            blocked,
            actions: Box::new(table),
            restore_mask: None,
            events: VecDeque::new(),
        }
    }

    pub(crate) fn child(&self) -> Self {
        Self::new(self.blocked, (*self.actions).clone())
    }

    pub(crate) fn exec(&mut self) {
        let table = &mut self.actions;
        for a in &mut table.actions {
            if a.handler != SIG_IGN {
                *a = Action::default();
            }
        }
        table.extended = false;
    }

    fn action(&self, signo: usize) -> Action {
        self.actions.actions[signo - 1]
    }

    fn next(&self, mask: u64) -> Option<usize> {
        self.events
            .iter()
            .enumerate()
            .filter(|(_, ev)| mask & bit(ev.signo) != 0)
            .min_by_key(|(_, ev)| ev.signo)
            .map(|(index, _)| index)
    }
}

pub(crate) fn sigaction([signo, new, old, size, ..]: [usize; 6]) -> isize {
    if size != 8 || !(1..=64).contains(&signo) || (new != 0 && matches!(signo, 9 | 19)) {
        return -22;
    }
    let change = if new != 0 {
        match Action::read(new) {
            Ok(a) => Some(a),
            Err(e) => return e,
        }
    } else {
        None
    };
    let task = current_task().unwrap();
    let ignored = {
        let mut inner = task.inner_exclusive_access();
        let token = inner.get_user_token();
        let table = &mut inner.signals.actions;
        let extended = change.map_or(table.extended, |a| a.flags & SA_RESTORER != 0);
        if old != 0
            && let Err(e) = table.actions[signo - 1].store(token, old, extended)
        {
            return e;
        }
        let Some(action) = change else { return 0 };
        table.actions[signo - 1] = action;
        table.extended = extended;
        action.ignored(signo)
    };
    if ignored {
        task.inner_exclusive_access()
            .signals
            .events
            .retain(|e| e.signo != signo);
    }
    0
}

pub(crate) fn auto_reap(parent: &TaskControlBlockInner) -> bool {
    let a = parent.signals.action(SIGCHLD);
    a.handler == SIG_IGN || a.flags & SA_NOCLDWAIT != 0
}

fn queue(inner: &mut TaskControlBlockInner, event: Event) -> Result<bool, isize> {
    let signo = event.signo;
    let action = inner.signals.action(signo);
    let blocked = inner.signals.blocked & bit(signo) != 0;
    let waited =
        matches!(inner.task_status, TaskStatus::WaitingForSignal(set) if set & bit(signo) != 0);
    // A blocked thread-directed signal is still available to sigtimedwait.
    if action.ignored(signo) && !blocked && !waited {
        return Ok(false);
    }
    // A thread-directed standard signal coalesces; real-time signals keep FIFO
    // order within each signal number. Bound pending allocations on this kernel.
    if signo >= 32 || !inner.signals.events.iter().any(|e| e.signo == signo) {
        if signo >= 32 && inner.signals.events.len() >= 256 {
            return Err(-11);
        }
        inner.signals.events.try_reserve(1).map_err(|_| -11isize)?;
        inner.signals.events.push_back(event);
    }
    Ok(waited || (!blocked && !action.ignored(signo)))
}

pub(crate) fn queue_child(
    inner: &mut TaskControlBlockInner,
    pid: usize,
    status: i32,
    times: CpuTimes,
) -> bool {
    if inner.signals.action(SIGCHLD).handler == SIG_IGN {
        return false;
    }
    let hz = crate::timer::frequency() as u64;
    queue(
        inner,
        Event {
            signo: SIGCHLD,
            sender: pid,
            code: if status < 0 { 2 } else { 1 },
            status: status.abs(),
            user: clock_ticks(times.user, hz),
            system: clock_ticks(times.system, hz),
        },
    )
    .unwrap_or(false)
}

/// A stream write on a closed connection raises SIGPIPE in the caller.
pub(crate) fn broken_pipe() {
    let task = current_task().expect("broken pipe in a disk process");
    let sender = task.getpid();
    let _ = queue(
        &mut task.inner_exclusive_access(),
        Event {
            signo: 13,
            sender,
            code: 0,
            status: 0,
            user: 0,
            system: 0,
        },
    );
}

/// Disk processes have one thread, and all of them belong to the supervisor's
/// process group. A broadcast never targets the supervisor itself.
pub(crate) fn send(target: usize, signo: usize, thread: bool) -> isize {
    let id = target as i32;
    let n = signo as i32;
    if !(0..=64).contains(&n) || (thread && id <= 0) {
        return -22;
    }
    let sender = current_task().unwrap().getpid();
    let run = RUN.exclusive_access();
    let group = run.pid.0 as i32;
    let targets = run.child.iter().chain(run.descendants.iter()).filter(|p| {
        if id > 0 {
            p.getpid() == id as usize
        } else if id == -1 {
            p.getpid() != sender
        } else {
            id == 0 || id.checked_neg() == Some(group)
        }
    });
    let mut found = false;
    for target in targets {
        found = true;
        let mut inner = target.inner_exclusive_access();
        if n == 0 || inner.is_zombie() {
            continue;
        }
        let signo = n as usize;
        if matches!(signo, 19..=22) && inner.signals.action(signo).handler == 0 {
            return -95; // disk runner has no job control
        }
        match queue(
            &mut inner,
            Event {
                signo,
                sender,
                code: if thread { -6 } else { 0 },
                status: 0,
                user: 0,
                system: 0,
            },
        ) {
            Ok(true) => {
                drop(inner);
                manager::interrupt_for_signal(target.clone());
            }
            Ok(false) => {}
            Err(e) => return e,
        }
    }
    if found { 0 } else { -3 }
}

pub(crate) fn dequeue_waited(
    inner: &mut TaskControlBlockInner,
    mask: u64,
    address: usize,
) -> Result<Option<usize>, isize> {
    let Some(index) = inner.signals.next(mask) else {
        return Ok(None);
    };
    let event = inner.signals.events[index];
    if address != 0 {
        copy_to_user(inner.get_user_token(), address as *mut u8, &event.info()).ok_or(-14isize)?;
    }
    inner.signals.events.remove(index);
    Ok(Some(event.signo))
}

fn next_action(inner: &TaskControlBlockInner) -> Option<Action> {
    inner
        .signals
        .events
        .iter()
        .filter(|e| {
            inner.signals.blocked & bit(e.signo) == 0
                && !inner.signals.action(e.signo).ignored(e.signo)
        })
        .min_by_key(|e| e.signo)
        .map(|e| inner.signals.action(e.signo))
}

pub(crate) fn has_deliverable(inner: &TaskControlBlockInner) -> bool {
    next_action(inner).is_some()
}

pub(crate) fn interrupted() -> bool {
    current_task().is_some_and(|task| has_deliverable(&task.inner_exclusive_access()))
}

/// The kernel ppoll ABI validates the sigset size only when a mask was supplied.
pub(crate) fn begin_poll_mask(address: usize, size: usize) -> Result<Option<u64>, isize> {
    if address == 0 {
        return Ok(None);
    }
    if size != size_of::<u64>() {
        return Err(-22);
    }
    let mut bytes = [0; 8];
    load_user_bytes(address, &mut bytes)?;
    let task = current_task().unwrap();
    let mut inner = task.inner_exclusive_access();
    let mask = u64::from_ne_bytes(bytes) & !UNMASKABLE;
    Ok(Some(core::mem::replace(&mut inner.signals.blocked, mask)))
}

pub(crate) fn end_poll_mask(old: Option<u64>, interrupted: bool) {
    let Some(old) = old else { return };
    let task = current_task().unwrap();
    let mut inner = task.inner_exclusive_access();
    if interrupted {
        // Deliver with the temporary mask still installed. rt_sigreturn restores
        // the outer mask, even if that mask would block the delivered signal.
        inner.signals.restore_mask = Some(old);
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
    let mask = inner
        .signals
        .events
        .iter()
        .fold(0, |mask, e| mask | bit(e.signo))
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

pub(crate) fn deliver_current() {
    let fatal = {
        let task = current_task().unwrap();
        let mut inner = task.inner_exclusive_access();
        let old_mask = inner.signals.blocked;
        let outer_mask = inner.signals.restore_mask.take().unwrap_or(old_mask);
        loop {
            let Some(i) = inner.signals.next(!old_mask) else {
                inner.signals.blocked = outer_mask;
                return;
            };
            let event = inner.signals.events.remove(i).unwrap();
            let action = inner.signals.action(event.signo);
            if action.ignored(event.signo) {
                continue;
            }
            if action.handler == 0 {
                break event.signo;
            }
            let token = inner.get_user_token();
            let cx = inner.get_trap_cx();
            let restore = (action.flags & SA_RESTORER != 0).then_some(action.restorer);
            if signal_frame::install(
                cx,
                token,
                event.signo,
                &event.info(),
                action.handler,
                restore,
                outer_mask,
            )
            .is_err()
            {
                break 11; // invalid handler, return trampoline or user stack
            }
            if action.flags & SA_RESETHAND != 0 {
                inner.signals.actions.actions[event.signo - 1] = Action::default();
            }
            inner.signals.blocked = (old_mask
                | action.mask
                | if action.flags & SA_NODEFER == 0 {
                    bit(event.signo)
                } else {
                    0
                })
                & !UNMASKABLE;
            return;
        }
    };
    super::exit(crate::suite::Outcome::Exit(-(fatal as i32)));
}

pub(crate) fn sigreturn() -> ! {
    let ok = {
        let t = current_task().unwrap();
        let mut inner = t.inner_exclusive_access();
        let token = inner.get_user_token();
        match signal_frame::restore(inner.get_trap_cx(), token) {
            Ok(mask) => {
                inner.signals.blocked = mask & !UNMASKABLE;
                true
            }
            Err(_) => false,
        }
    };
    if !ok {
        super::exit(crate::suite::Outcome::Exit(-11));
    }
    crate::trap::trap_return()
}
