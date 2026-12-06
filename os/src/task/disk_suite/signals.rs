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
use alloc::collections::VecDeque;
use alloc::sync::Arc;

pub(crate) const ERESTARTSYS: isize = -512;
pub(super) const UNMASKABLE: u64 = bit(9) | bit(19);
const SIGALRM: usize = 14;
const SA_NOCLDWAIT: usize = 2;
const SA_RESTORER: usize = 0x04000000;
const SA_ONSTACK: usize = 0x08000000;
const SA_RESTART: usize = 0x10000000;
const SA_NODEFER: usize = 0x40000000;
const SA_RESETHAND: usize = 0x80000000;
const SIG_IGN: usize = 1;
// The remaining bits are SA_NOCLDSTOP and SA_SIGINFO.
const SUPPORTED_FLAGS: usize =
    1 | SA_NOCLDWAIT | 4 | SA_RESTORER | SA_ONSTACK | SA_RESTART | SA_NODEFER | SA_RESETHAND;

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
    alarm_pending: bool,
}

#[derive(Clone, Copy, Default)]
struct Event {
    signo: usize,
    sender: usize,
    code: i32,
    status: i32,
    user: u64,
    system: u64,
}

impl Event {
    fn child(pid: usize, status: i32) -> Self {
        let (code, status) = if status < 0 {
            let signal_status = -status;
            let code = if signal_status & 0x80 != 0 { 3 } else { 2 }; // CLD_DUMPED or CLD_KILLED
            (code, signal_status & 0x7f)
        } else {
            (1, status) // CLD_EXITED
        };
        Self {
            signo: SIGCHLD,
            sender: pid,
            code,
            status,
            ..Self::default()
        }
    }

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

enum PendingSource {
    Record(usize),
    Bare(usize),
    Alarm,
}

enum SavedMask {
    Poll(u64),
    Suspend(u64),
}

pub(crate) struct ThreadSignals {
    pub(super) blocked: u64,
    actions: Arc<UPSafeCell<Dispositions>>,
    restore_mask: Option<SavedMask>,
    events: VecDeque<Event>,
    bare: u64, // Signals pending without a siginfo allocation.
}

impl Default for ThreadSignals {
    fn default() -> Self {
        Self::new(
            0,
            Dispositions {
                actions: [Action::default(); 64],
                extended: false,
                alarm_pending: false,
            },
        )
    }
}

impl ThreadSignals {
    fn new(blocked: u64, table: Dispositions) -> Self {
        // SAFETY: only the active hart reads/writes this table, without scheduling.
        Self {
            blocked,
            actions: Arc::new(unsafe { UPSafeCell::new(table) }),
            restore_mask: None,
            events: VecDeque::new(),
            bare: 0,
        }
    }

    pub(crate) fn child(&self, thread: bool) -> Self {
        if thread {
            Self {
                blocked: self.blocked,
                actions: self.actions.clone(),
                restore_mask: None,
                events: VecDeque::new(),
                bare: 0,
            }
        } else {
            let mut dispositions = self.actions.exclusive_access().clone();
            dispositions.alarm_pending = false;
            Self::new(self.blocked, dispositions)
        }
    }

    pub(crate) fn exec(&mut self) {
        let mut table = self.actions.exclusive_access();
        for a in &mut table.actions {
            if a.handler != SIG_IGN {
                *a = Action::default();
            }
        }
        table.extended = false;
    }

    fn action(&self, signo: usize) -> Action {
        self.actions.exclusive_access().actions[signo - 1]
    }

    fn pending(&self) -> impl Iterator<Item = (PendingSource, Event)> + '_ {
        // A process-directed timer signal is shared, including while every
        // thread blocks it. A later unmask or sigtimedwait can claim it.
        let alarm = self.actions.exclusive_access().alarm_pending.then_some((
            PendingSource::Alarm,
            Event {
                signo: SIGALRM,
                sender: 0,
                code: 128,
                status: 0,
                user: 0,
                system: 0,
            },
        ));
        let mut bits = self.bare;
        let bare = core::iter::from_fn(move || {
            if bits == 0 {
                return None;
            }
            let signo = bits.trailing_zeros() as usize + 1;
            bits &= bits - 1;
            // A bit without siginfo yields SI_USER with pid zero.
            Some((
                PendingSource::Bare(signo),
                Event {
                    signo,
                    ..Event::default()
                },
            ))
        });
        self.events
            .iter()
            .copied()
            .enumerate()
            .map(|(i, e)| (PendingSource::Record(i), e))
            .chain(bare)
            .chain(alarm)
    }

    fn next(&self, mask: u64) -> Option<(PendingSource, Event)> {
        self.pending()
            .filter(|(_, ev)| mask & bit(ev.signo) != 0)
            .min_by_key(|(_, ev)| ev.signo)
    }

    fn consume(&mut self, source: PendingSource) {
        match source {
            PendingSource::Record(index) => {
                self.events.remove(index);
            }
            PendingSource::Bare(signo) => self.bare &= !bit(signo),
            PendingSource::Alarm => {
                self.actions.exclusive_access().alarm_pending = false;
                super::itimer::consumed(current_task().unwrap().tgid());
            }
        }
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
        let inner = task.inner_exclusive_access();
        let mut table = inner.signals.actions.exclusive_access();
        let extended = change.map_or(table.extended, |a| a.flags & SA_RESTORER != 0);
        if old != 0
            && let Err(e) = table.actions[signo - 1].store(inner.get_user_token(), old, extended)
        {
            return e;
        }
        let Some(action) = change else { return 0 };
        table.actions[signo - 1] = action;
        if signo == SIGALRM && action.ignored(signo) && table.alarm_pending {
            table.alarm_pending = false;
            super::itimer::consumed(task.tgid());
        }
        table.extended = extended;
        action.ignored(signo)
    };
    if ignored {
        for member in RUN
            .exclusive_access()
            .tasks()
            .filter(|p| p.tgid() == task.tgid())
        {
            let mut inner = member.inner_exclusive_access();
            inner.signals.events.retain(|e| e.signo != signo);
            inner.signals.bare &= !bit(signo);
        }
    }
    0
}

pub(crate) fn auto_reap(parent: &TaskControlBlockInner) -> bool {
    let a = parent.signals.action(SIGCHLD);
    a.handler == SIG_IGN || a.flags & SA_NOCLDWAIT != 0
}

fn queue(inner: &mut TaskControlBlockInner, event: Event, room: bool) -> Result<bool, isize> {
    let signo = event.signo;
    let action = inner.signals.action(signo);
    let blocked = inner.signals.blocked & bit(signo) != 0;
    let waited =
        matches!(inner.task_status, TaskStatus::WaitingForSignal(set) if set & bit(signo) != 0);
    // A blocked thread-directed signal is still available to sigtimedwait.
    if action.ignored(signo) && !blocked && !waited {
        return Ok(false);
    }
    let signals = &mut inner.signals;
    let already_recorded = signals.events.iter().any(|e| e.signo == signo);
    if signo >= 32 || (!already_recorded && signals.bare & bit(signo) == 0) {
        if signo != 9 && room && signals.events.try_reserve(1).is_ok() {
            signals.events.push_back(event);
            signals.bare &= !bit(signo);
        } else if signo >= 32 && event.code < 0 {
            return Err(-11); // Each directed real-time signal needs a record.
        } else if !already_recorded {
            // Standard signals coalesce. kill(2) can also leave a real-time
            // signal pending without a record when the allowance is exhausted.
            signals.bare |= bit(signo);
        }
    }
    Ok(waited || (!blocked && !action.ignored(signo)))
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
        let mut table = inner.signals.actions.exclusive_access();
        if table.actions[SIGALRM - 1].ignored(SIGALRM) {
            return false;
        }
        table.alarm_pending = true;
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
            .map(|(pid, code)| Event::child(pid, code))
            .unwrap_or_default()
            .info();
        copy_to_user(token, address as *mut u8, &wire[..12]).ok_or(-14isize)?;
        copy_to_user(token, data as *mut u8, &wire[16..28]).ok_or(-14isize)?;
    }
    Ok(())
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
            user: clock_ticks(times.user, hz),
            system: clock_ticks(times.system, hz),
            ..Event::child(pid, status)
        },
        true, // Kernel child notifications can exceed the soft limit.
    )
    .unwrap_or(false)
}

/// A write to a closed pipe or stream raises SIGPIPE in the caller.
pub(crate) fn broken_pipe() {
    let task = current_task().expect("broken pipe in a disk task");
    let sender = task.tgid();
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
        true,
    );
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
    send_to(&run, target, signo as usize, -6)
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
    let mut found = false;
    for leader in run.visible_tasks().filter(|t| t.getpid() == t.tgid()) {
        let tgid = leader.tgid();
        if !(match pid {
            1.. => tgid == pid as usize,
            -1 => tgid != sender,
            0 => leader.membership.pgid() == group,
            _ => pid.unsigned_abs() as usize == leader.membership.pgid(),
        }) {
            continue;
        }
        let mut live = run.tasks().filter(|t| {
            t.tgid() == tgid
                && !matches!(
                    t.inner_exclusive_access().task_status,
                    TaskStatus::ExitedThread | TaskStatus::Zombie
                )
        });
        let Some(first) = live.next() else {
            // An unreaped zombie retains its PID, but has no thread to wake.
            found = true;
            continue;
        };
        let target =
            if signo == 0 || first.inner_exclusive_access().signals.blocked & bit(signo) == 0 {
                first
            } else {
                live.find(|t| t.inner_exclusive_access().signals.blocked & bit(signo) == 0)
                    .unwrap_or(first)
            };
        let result = send_to(&run, target, signo, 0);
        if result != -3 {
            found = true;
            if result != 0 {
                return result;
            }
        }
    }
    if found { 0 } else { -3 }
}

fn send_to(
    run: &Run,
    target: &Arc<crate::task::TaskControlBlock>,
    signo: usize,
    code: i32,
) -> isize {
    // All RV disk tasks have real UID zero. Count its live siginfo records
    // against the recipient's limit, including records held by other groups.
    // The single active hart cannot change the queues between count and send.
    let room = signo == 0 || (signo < 32 && code >= 0) || {
        let used: usize = run
            .tasks()
            .map(|task| {
                let inner = task.inner_exclusive_access();
                if matches!(
                    inner.task_status,
                    TaskStatus::ExitedThread | TaskStatus::Zombie
                ) {
                    0
                } else {
                    inner.signals.events.len()
                }
            })
            .sum();
        used < target.resource_limits.sigpending_soft()
    };
    let sender = current_task().unwrap().tgid();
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
    if matches!(signo, 19..=22) && inner.signals.action(signo).handler == 0 {
        return -95; // job-control stop/continue is outside the disk runner
    }
    match queue(
        &mut inner,
        Event {
            signo,
            sender,
            code,
            status: 0,
            user: 0,
            system: 0,
        },
        room,
    ) {
        Ok(true) => {
            drop(inner);
            manager::interrupt_for_signal(target.clone());
            0
        }
        Ok(false) => 0,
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
    inner.signals.consume(source);
    Ok(Some(event.signo))
}

fn next_action(inner: &TaskControlBlockInner) -> Option<Action> {
    inner
        .signals
        .pending()
        .map(|(_, e)| e)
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
    let mask = inner
        .signals
        .pending()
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
    signo: usize,
    info: &[u8; 128],
    action: Action,
    restore_mask: u64,
) -> Result<(), isize> {
    let restore = (action.flags & SA_RESTORER != 0).then_some(action.restorer);
    signal_frame::install(
        inner,
        signo,
        info,
        action.handler,
        restore,
        restore_mask,
        action.flags & SA_ONSTACK != 0,
    )?;
    if action.flags & SA_RESETHAND != 0 {
        inner.signals.actions.exclusive_access().actions[signo - 1] = Action::default();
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
    install_handler(&mut inner, signo, &info, action, mask).map_err(|_| 11usize)
}

pub(crate) fn deliver_current() {
    let fatal = loop {
        let task = current_task().unwrap();
        let mut inner = task.inner_exclusive_access();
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
        inner.signals.consume(source);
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
        if install_handler(&mut inner, event.signo, &event.info(), action, outer_mask).is_err() {
            break 11; // invalid handler, return trampoline or user stack
        }
        return;
    };
    super::fatal_signal(fatal);
}

pub(crate) fn sigreturn() -> ! {
    let ok = {
        let t = current_task().unwrap();
        let mut inner = t.inner_exclusive_access();
        match signal_frame::restore(&mut inner) {
            Ok(mask) => {
                inner.signals.blocked = mask & !UNMASKABLE;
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
