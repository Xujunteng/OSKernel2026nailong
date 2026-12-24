//! Source: rCore-Tutorial-v3/ch5@a55bd5598a19cd5878af9bd8211540cff48dd4d1, GPL-3.0.
//! Imported/adapted 2026-11-17; modification details in THIRD_PARTY.md.
//!Implementation of [`TaskManager`]
use super::{TaskControlBlock, TaskStatus};
#[cfg(feature = "disk-suite")]
use crate::mm::FutexKey;
use crate::sync::UPSafeCell;
use crate::timer;
use alloc::collections::VecDeque;
use alloc::sync::Arc;
use lazy_static::*;

#[cfg(feature = "disk-suite")]
pub(super) use crate::rt_window::RtPhase;

#[cfg(feature = "disk-suite")]
pub(super) fn rt_phase(now: usize, running: bool) -> (RtPhase, usize) {
    let mut manager = TASK_MANAGER.exclusive_access();
    manager.window.running(now as u64, running);
    let (phase, until) = manager.window.phase(now as u64);
    (phase, until as usize)
}

/// A relative or monotonic wait is fully represented by its counter tick.
/// For an absolute realtime wait that tick only tells us when to resample.
#[derive(Clone, Copy)]
pub(super) struct SleepDeadline {
    pub(super) ticks: usize,
    #[cfg(feature = "disk-suite")]
    pub(super) relative_start: usize,
    #[cfg(feature = "disk-suite")]
    wall_ns: Option<crate::linux_sleep::WallTarget>,
}

impl SleepDeadline {
    pub(super) fn counter(ticks: usize) -> Self {
        Self {
            ticks,
            #[cfg(feature = "disk-suite")]
            relative_start: 0,
            #[cfg(feature = "disk-suite")]
            wall_ns: None,
        }
    }

    #[cfg(feature = "disk-suite")]
    pub(super) fn wall(ns: crate::linux_sleep::WallTarget) -> Self {
        let mut d = Self {
            ticks: 0,
            relative_start: 0,
            wall_ns: Some(ns),
        };
        d.refresh(timer::get_time());
        d
    }

    /// A clock step can move an existing wait in either direction.
    #[cfg(feature = "disk-suite")]
    pub(super) fn refresh(&mut self, now: usize) {
        // 保留原始墙钟目标，以本次计数器读数为起点重新换算剩余时间。
        // 直接给旧截止值累加偏移会让重复校时产生累积误差。
        if let Some(target) = self.wall_ns {
            let left = target.remaining(timer::realtime_ns(), crate::linux_realtime::tai);
            let ns = crate::linux_realtime::counter_delay(left);
            let delta = (u128::from(ns) * timer::frequency() as u128).div_ceil(1_000_000_000);
            self.ticks = now.saturating_add(usize::try_from(delta).unwrap_or(usize::MAX));
        }
    }

    #[cfg(feature = "disk-suite")]
    pub(super) fn expired(&self) -> bool {
        match self.wall_ns {
            Some(target) => target.remaining(timer::realtime_ns(), crate::linux_realtime::tai) == 0,
            None => timer::get_time() >= self.ticks,
        }
    }
}

// Keep the two ordinary rotation hints in queue order. Scanning hundreds
// of siblings must not touch hundreds of unrelated kernel stacks/TCBs just
// to find a sleeping FIFO worker's peer. Only the global turn uses queue
// order unconditionally. A parent change can affect one alternate turn,
// never eligibility, priority or the decision to honour a stop signal.
struct Ready {
    task: Arc<TaskControlBlock>,
    #[cfg(feature = "disk-suite")]
    group: usize,
    #[cfg(feature = "disk-suite")]
    parent: usize,
}

impl Ready {
    fn new(task: Arc<TaskControlBlock>) -> Self {
        #[cfg(feature = "disk-suite")]
        let parent = task
            .inner_exclusive_access()
            .parent
            .as_ref()
            .map_or(0, |p| p.as_ptr() as usize);
        Self {
            #[cfg(feature = "disk-suite")]
            group: task.tgid(),
            #[cfg(feature = "disk-suite")]
            parent,
            task,
        }
    }
}

impl core::ops::Deref for Ready {
    type Target = Arc<TaskControlBlock>;
    fn deref(&self) -> &Self::Target {
        &self.task
    }
}

/// A ready queue and a sorted sleep queue.
pub struct TaskManager {
    ready_queue: VecDeque<Ready>,
    #[cfg(feature = "disk-suite")]
    alternate: bool,
    #[cfg(feature = "disk-suite")]
    window: crate::rt_window::RtWindow,
    sleeping: VecDeque<(SleepDeadline, Arc<TaskControlBlock>)>,
}

/// A simple FIFO scheduler.
impl TaskManager {
    ///Creat an empty TaskManager
    pub fn new() -> Self {
        Self {
            ready_queue: VecDeque::new(),
            #[cfg(feature = "disk-suite")]
            alternate: false,
            #[cfg(feature = "disk-suite")]
            window: crate::rt_window::RtWindow::new(
                timer::get_time() as u64,
                timer::frequency() as u64,
                7,
            ),
            sleeping: VecDeque::new(),
        }
    }
    ///Add a task to `TaskManager`
    pub fn add(&mut self, task: Arc<TaskControlBlock>) {
        #[cfg(feature = "disk-suite")]
        if task.inner_exclusive_access().scheduling.priority != 0 {
            self.enqueue_rt(task, false);
            return;
        }
        self.ready_queue.push_back(Ready::new(task));
    }
    fn park(&mut self, deadline: SleepDeadline, task: Arc<TaskControlBlock>) {
        let index = self
            .sleeping
            .partition_point(|(other, _)| other.ticks <= deadline.ticks);
        self.sleeping.insert(index, (deadline, task));
    }

    pub(super) fn wake_due(&mut self, now: usize) {
        while self
            .sleeping
            .front()
            .is_some_and(|(deadline, _)| deadline.ticks <= now)
        {
            let (deadline, task) = self.sleeping.pop_front().unwrap();
            #[cfg(feature = "disk-suite")]
            if deadline.wall_ns.is_some() {
                let mut actual = deadline;
                actual.refresh(now);
                // Keep the original futex key and bitset registered until
                // expiration. Do not expose a speculative wake to userspace.
                if actual.ticks > now {
                    self.park(actual, task);
                    continue;
                }
            }
            #[cfg(not(feature = "disk-suite"))]
            let _ = deadline;
            task.inner_exclusive_access().task_status = TaskStatus::Ready;
            self.add(task);
        }
    }

    // 队列中存在高优先级任务并不保证本轮一定派发它。选择还受到实时预算
    // 阶段约束，保留普通任务的运行机会才能让依赖它们的唤醒条件继续推进。
    ///Remove the first task and return it,or `None` if `TaskManager` is empty
    pub fn fetch(&mut self) -> Option<Arc<TaskControlBlock>> {
        let now = timer::get_time();
        self.wake_due(now);
        #[cfg(feature = "disk-suite")]
        {
            self.window.running(now as u64, false);
            // Look only at the first sorted waiter. A ready FIFO task must
            // never be delayed by a sleeping one, including at equal priority.
            let mut now = now;
            if self
                .ready_queue
                .front()
                .is_some_and(|t| t.inner_exclusive_access().scheduling.priority == 0)
                && let Some((d, t)) = self.sleeping.front()
                && self.window.near(now as u64, d.ticks as u64, u64::MAX)
                && {
                    let i = t.inner_exclusive_access();
                    i.scheduling.priority > 0
                        && i.task_status == TaskStatus::Sleeping
                        && i.signals.can_dispatch()
                }
                && d.ticks < super::disk_suite::case_deadline()
                && super::disk_suite::itimer::next().is_none_or(|a| a > d.ticks)
            {
                self.window.running(now as u64, true);
                while now < d.ticks {
                    core::hint::spin_loop();
                    now = timer::get_time();
                }
                self.window.running(now as u64, false);
                self.wake_due(now);
            }
            // Keep ready-but-stopped threads in order. A pipe, futex or timer
            // can wake a stopped thread without letting it run before SIGCONT.
            let mut ready = self
                .ready_queue
                .iter()
                .enumerate()
                .filter(|(_, task)| task.inner_exclusive_access().signals.can_dispatch());
            let (first, task) = ready.next()?;
            let (phase, _) = self.window.phase(now as u64);
            if task.inner_exclusive_access().scheduling.priority == 0 {
                let slot = self.ordinary_slot(first);
                return self.ready_queue.remove(slot).map(|entry| entry.task);
            }
            if phase == RtPhase::Realtime {
                return self.ready_queue.remove(first).map(|entry| entry.task);
            }
            let group = task.tgid();
            let mut ordinary =
                ready.filter(|(_, task)| task.inner_exclusive_access().scheduling.priority == 0);
            let Some((global, task)) = ordinary.next() else {
                return self.ready_queue.remove(first).map(|entry| entry.task);
            };
            // Give companions of the FIFO group a bounded turn for work such
            // as thread startup. The following phase uses the global queue.
            let next = if phase == RtPhase::LocalOrdinary && task.tgid() != group {
                self.companion(group, global + 1).unwrap_or(global)
            } else {
                global
            };
            self.ready_queue.remove(next).map(|entry| entry.task)
        }
        #[cfg(not(feature = "disk-suite"))]
        self.ready_queue.pop_front().map(|entry| entry.task)
    }
}

lazy_static! {
    pub static ref TASK_MANAGER: UPSafeCell<TaskManager> =
        unsafe { UPSafeCell::new(TaskManager::new()) };
}
///Interface offered to add task
pub fn add_task(task: Arc<TaskControlBlock>) {
    TASK_MANAGER.exclusive_access().add(task);
}

pub(super) fn sleep_task(deadline: usize, task: Arc<TaskControlBlock>) {
    park_until(SleepDeadline::counter(deadline), task);
}

pub(super) fn park_until(deadline: SleepDeadline, task: Arc<TaskControlBlock>) {
    TASK_MANAGER.exclusive_access().park(deadline, task);
}

/// Reorder only after changing wall time. Preserve FIFO order at equal ticks.
#[cfg(feature = "disk-suite")]
pub(super) fn rearm_realtime() {
    let mut manager = TASK_MANAGER.exclusive_access();
    let now = timer::get_time();
    let mut changed = false;
    for (deadline, _) in &mut manager.sleeping {
        if deadline.wall_ns.is_some() {
            deadline.refresh(now);
            changed = true;
        }
    }
    if changed {
        manager
            .sleeping
            .make_contiguous()
            .sort_by_key(|(d, _)| d.ticks);
        if let Some((first, _)) = manager.sleeping.front() {
            crate::sbi::set_timer_earlier(first.ticks);
        }
    }
}
/// Cancel the timer when an event wakes a timed waiter first.
pub(super) fn cancel_sleep(task: &Arc<TaskControlBlock>) {
    let mut manager = TASK_MANAGER.exclusive_access();
    manager
        .sleeping
        .retain(|(_, sleeper)| !Arc::ptr_eq(task, sleeper));
}

/// A signal satisfied a timed wait. Remove this task's timer before enqueueing
/// it, so the old deadline cannot wake it a second time during a later wait.
#[cfg(feature = "disk-suite")]
pub(super) fn wake_before_deadline(task: Arc<TaskControlBlock>) {
    let mut manager = TASK_MANAGER.exclusive_access();
    manager
        .sleeping
        .retain(|(_, sleeper)| !Arc::ptr_eq(sleeper, &task));
    task.inner_exclusive_access().task_status = TaskStatus::Ready;
    manager.add(task);
}

/// Interrupt a blocked syscall after queueing a signal. A runnable task will
/// see pending signals on its existing return path and must not be queued twice.
#[cfg(feature = "disk-suite")]
pub(super) fn interrupt_for_signal(task: Arc<TaskControlBlock>) {
    let parked = matches!(
        task.inner_exclusive_access().task_status,
        TaskStatus::Blocked
            | TaskStatus::Sleeping
            | TaskStatus::WaitingForChild
            | TaskStatus::WaitingForSignal(_)
            | TaskStatus::WaitingForVector(_)
            | TaskStatus::WaitingForFutex { .. }
    );
    if parked {
        wake_before_deadline(task);
    }
}

///Interface offered to pop the first task
pub fn fetch_task() -> Option<Arc<TaskControlBlock>> {
    TASK_MANAGER.exclusive_access().fetch()
}

pub(crate) fn wake_sleepers() {
    #[cfg(feature = "disk-suite")]
    super::disk_suite::itimer::expire();
    TASK_MANAGER.exclusive_access().wake_due(timer::get_time());
}

#[cfg(feature = "ltp-target-timeout")]
pub(super) fn relative_sleep(pid: usize) -> Option<(u64, u64)> {
    let manager = TASK_MANAGER.exclusive_access();
    let (d, task) = manager.sleeping.iter().find(|(_, t)| t.getpid() == pid)?;
    (d.relative_start != 0 && task.inner_exclusive_access().task_status == TaskStatus::Sleeping)
        .then_some((d.relative_start as u64, d.ticks as u64))
}

/// A job timer waking the idle hart on its own earns no sleep credit.
#[cfg(feature = "ltp-target-timeout")]
pub(super) fn timed_sleeper(deadline: usize) -> Option<(usize, bool)> {
    let manager = TASK_MANAGER.exclusive_access();
    let (end, task) = manager.sleeping.front()?;
    if end.ticks != deadline {
        return None;
    }
    let inner = task.inner_exclusive_access();
    (inner.task_status == TaskStatus::Sleeping
        || (deadline == usize::MAX && matches!(inner.task_status, TaskStatus::WaitingForSignal(_))))
    .then(|| (task.tgid(), inner.signals.catches_user_signal()))
}

/// Finish a sole FIFO wait on its own stack instead of switching to
/// idle and straight back. Refuse ties, active timers and any ready peer.
/// The counter keeps advancing normally, but idle is not task CPU time.
#[cfg(feature = "disk-suite")]
pub(super) fn idle_on_stack(deadline: usize) -> bool {
    let now = timer::get_time();
    if deadline.saturating_sub(now) > timer::frequency() / 1000 {
        return false;
    }
    let task = super::current_task().unwrap();
    let mut inner = task.inner_exclusive_access();
    if inner.scheduling.priority == 0
        || !inner.signals.can_batch_queries()
        || !inner.signals.can_dispatch()
        || deadline >= super::disk_suite::case_deadline()
        || !super::disk_suite::itimer::can_batch_queries()
        || super::disk_suite::itimer::next().is_some_and(|t| t <= deadline)
    {
        return false;
    }
    let mut manager = TASK_MANAGER.exclusive_access();
    if !manager.ready_queue.is_empty()
        || manager
            .sleeping
            .front()
            .is_some_and(|(next, _)| next.ticks <= deadline)
    {
        return false;
    }
    let start = timer::get_time();
    inner.charge_kernel_until(start as u64);
    manager.window.running(start as u64, false);
    let mut end = start;
    while end < deadline {
        core::hint::spin_loop();
        end = timer::get_time();
    }
    inner.cpu_interval_start = end as u64;
    manager.window.running(end as u64, true);
    true
}

/// On the idle hart a short FIFO sleep can finish without another SBI
/// transition. Still use the sorted wake queue for ties and wall clocks.
#[cfg(feature = "disk-suite")]
pub(super) fn idle_fifo(deadline: usize, horizon: usize) -> bool {
    let manager = TASK_MANAGER.exclusive_access();
    // An ordinary sleep may expire just before a FIFO sleep. Do not incur
    // an idle transition that could make both late. Stop at the first event.
    manager.ready_queue.is_empty()
        && manager
            .sleeping
            .front()
            .is_some_and(|(d, _)| d.ticks == deadline)
        && manager
            .sleeping
            .iter()
            .take_while(|(d, _)| d.ticks <= horizon)
            .any(|(_, task)| {
                let inner = task.inner_exclusive_access();
                inner.scheduling.priority > 0
                    && inner.task_status == TaskStatus::Sleeping
                    && inner.signals.can_dispatch()
            })
}

/// A sole ordinary relative sleeper can have its next SBI timer prepared
/// during the idle tail. Keep it parked until the real deadline. No other
/// hart can enqueue work here, and local interrupts remain masked.
#[cfg(feature = "disk-suite")]
pub(super) fn idle_sleeper(deadline: usize, case_end: usize) -> Option<Arc<TaskControlBlock>> {
    let alarm = super::disk_suite::itimer::next().unwrap_or(usize::MAX);
    let mut manager = TASK_MANAGER.exclusive_access();
    let (end, task) = manager.sleeping.front()?;
    if !manager.ready_queue.is_empty() || end.ticks != deadline || end.relative_start == 0 {
        return None;
    }
    {
        let inner = task.inner_exclusive_access();
        if inner.task_status != TaskStatus::Sleeping
            || inner.scheduling.priority != 0
            || !inner.signals.can_dispatch()
        {
            return None;
        }
    }
    let other = manager
        .sleeping
        .get(1)
        .map_or(usize::MAX, |(next, _)| next.ticks);
    let next = alarm.min(other).min(case_end);
    if next <= deadline {
        return None;
    }
    crate::sbi::set_timer(next);
    let mut now = timer::get_time();
    while now < deadline {
        core::hint::spin_loop();
        now = timer::get_time();
    }
    // A late wake may have made other tasks runnable. Preserve queue order
    // and let the normal timer path handle all ties and expired alarms.
    if now >= next {
        return None;
    }
    manager.sleeping.pop_front().map(|(_, task)| task)
}

pub(super) fn next_deadline() -> Option<usize> {
    let sleep = TASK_MANAGER
        .exclusive_access()
        .sleeping
        .front()
        .map(|(deadline, _)| deadline.ticks);
    #[cfg(feature = "disk-suite")]
    let sleep = sleep
        .into_iter()
        .chain(super::disk_suite::itimer::next())
        .min();
    sleep
}

/// On one hart a sleeping FIFO peer at the same priority cannot preempt
/// the running task. It enters the ready queue at the next kernel boundary,
/// in deadline order. Always arm other timers (including futex/signal
/// waits), the bandwidth boundary and the supervisor limit.
#[cfg(feature = "disk-suite")]
pub(super) fn dispatch_wake(priority: i32) -> Option<usize> {
    if priority == 0 {
        return next_deadline();
    }
    let manager = TASK_MANAGER.exclusive_access();
    let sleep = manager.sleeping.iter().find_map(|(d, task)| {
        let inner = task.inner_exclusive_access();
        (inner.scheduling.priority != priority || inner.task_status != TaskStatus::Sleeping)
            .then_some(d.ticks)
    });
    drop(manager);
    sleep
        .into_iter()
        .chain(super::disk_suite::itimer::next())
        .min()
}

/// Discard the previous process family before the suite reuses its PIDs.
#[cfg(feature = "disk-suite")]
pub(super) fn discard_case_tasks() {
    let mut manager = TASK_MANAGER.exclusive_access();
    manager.ready_queue.clear();
    manager.alternate = false;
    manager.sleeping.clear();
}

#[cfg(feature = "disk-suite")]
impl TaskManager {
    // From the first ordinary task onwards the queue is all ordinary.
    // Check group identity before opening signal state on a long queue.
    fn companion(&self, group: usize, start: usize) -> Option<usize> {
        self.ready_queue
            .iter()
            .enumerate()
            .skip(start)
            .find_map(|(i, task)| {
                (task.group == group && task.inner_exclusive_access().signals.can_dispatch())
                    .then_some(i)
            })
    }

    fn ordinary_slot(&mut self, first: usize) -> usize {
        // Under a fork burst keep at least every second ordinary turn in
        // global queue order. Short queues need no additional scanning.
        if self.ready_queue.len() <= 8 {
            return first;
        }
        self.alternate = !self.alternate;
        if !self.alternate {
            return first;
        }
        // FIFO workers may sleep while their ordinary peers start or join.
        if let Some(group) = self.sleeping.iter().find_map(|(_, t)| {
            let inner = t.inner_exclusive_access();
            (inner.scheduling.priority > 0 && inner.signals.can_dispatch()).then(|| t.tgid())
        }) && let Some(slot) = self.companion(group, first)
        {
            return slot;
        }
        // Give another family a turn before dispatching hundreds of siblings.
        let head = &self.ready_queue[first];
        self.ready_queue
            .iter()
            .enumerate()
            .skip(first + 1)
            .find_map(|(i, t)| {
                // A worker need not have its leader's waitable parent.
                // Never let the leader jump ahead of its own workers.
                (t.group != head.group
                    && t.parent != head.parent
                    && t.inner_exclusive_access().signals.can_dispatch())
                .then_some(i)
            })
            .unwrap_or(first)
    }

    // Keep runnable tasks in descending priority order. A FIFO task preempted
    // by a higher priority retains its place ahead of equal-priority peers.
    fn enqueue_rt(&mut self, task: Arc<TaskControlBlock>, front_of_priority: bool) {
        let priority = task.inner_exclusive_access().scheduling.priority;
        let index = self.ready_queue.partition_point(|other| {
            let other = other.inner_exclusive_access().scheduling.priority;
            other > priority || (other == priority && !front_of_priority)
        });
        self.ready_queue.insert(index, Ready::new(task));
    }

    fn wake_futex(
        &mut self,
        key: &FutexKey,
        maximum: usize,
        mask: u32,
        local_group: Option<usize>,
    ) -> (usize, bool) {
        let mut local = false;
        let mut count = 0;
        let mut i = 0;
        while i < self.sleeping.len() && count < maximum {
            let index = match &self.sleeping[i].1.inner_exclusive_access().task_status {
                TaskStatus::WaitingForFutex {
                    key: parked,
                    mask: interest,
                } if parked == key && interest & mask != 0 => Some(0),
                TaskStatus::WaitingForVector(keys) => keys.iter().position(|k| k == key),
                _ => None,
            };
            let Some(index) = index else {
                i += 1;
                continue;
            };
            let (_, waiter) = self.sleeping.remove(i).unwrap();
            let mut inner = waiter.inner_exclusive_access();
            inner.task_status = TaskStatus::Ready;
            inner.futex_woken = Some(index as u8);
            local |= local_group == Some(waiter.tgid())
                && inner.scheduling.priority == 0
                && inner.signals.can_dispatch();
            drop(inner);
            self.add(waiter);
            count += 1;
        }
        (count, local)
    }
}

// 仅显式唤醒时考虑同线程组的普通等待者。内核清理、重排和 FIFO 不主动轮转。
#[cfg(feature = "disk-suite")]
pub(super) fn user_wake_futex(key: &FutexKey, maximum: usize, mask: u32) -> (usize, bool) {
    let group = super::with_current_task_ref(|task| {
        (task.inner_exclusive_access().scheduling.priority == 0).then(|| task.tgid())
    })
    .flatten();
    TASK_MANAGER
        .exclusive_access()
        .wake_futex(key, maximum, mask, group)
}

#[cfg(feature = "disk-suite")]
pub(super) fn wake_futex(key: &FutexKey, maximum: usize, mask: u32) -> usize {
    TASK_MANAGER
        .exclusive_access()
        .wake_futex(key, maximum, mask, None)
        .0
}

/// Change the wait key under the same scheduler borrow as the wake. A moved
/// task keeps its original deadline and only becomes runnable on a later wake.
#[cfg(feature = "disk-suite")]
pub(super) fn requeue_futex(
    source: &FutexKey,
    destination: &FutexKey,
    wake: usize,
    requeue: usize,
) -> usize {
    let mut manager = TASK_MANAGER.exclusive_access();
    let woken = manager.wake_futex(source, wake, u32::MAX, None).0;
    let mut moved = 0;
    for (_, waiter) in &manager.sleeping {
        if moved == requeue {
            break;
        }
        let mut inner = waiter.inner_exclusive_access();
        let key = match &mut inner.task_status {
            TaskStatus::WaitingForFutex { key, .. } if key == source => Some(key),
            TaskStatus::WaitingForVector(keys) => keys.iter_mut().find(|k| *k == source),
            _ => None,
        };
        if let Some(key) = key {
            *key = destination.clone();
            moved += 1;
        }
    }
    woken + moved
}

/// A terminated thread must never be dispatched by an old timer or ready entry.
#[cfg(feature = "disk-suite")]
pub(super) fn remove_group(tgid: usize) {
    let mut manager = TASK_MANAGER.exclusive_access();
    manager.ready_queue.retain(|p| p.tgid() != tgid);
    manager.sleeping.retain(|(_, p)| p.tgid() != tgid);
}

#[cfg(feature = "disk-suite")]
pub(super) fn has_higher_priority_ready(priority: i32) -> bool {
    TASK_MANAGER
        .exclusive_access()
        .ready_queue
        .iter()
        .take_while(|next| next.inner_exclusive_access().scheduling.priority > priority)
        .any(|next| next.inner_exclusive_access().signals.can_dispatch())
}

#[cfg(feature = "disk-suite")]
pub(super) fn ordinary_slice_end() -> usize {
    // Long queues still aim for a 40 ms rotation with a 2 ms lower
    // bound. In a small group a worker can finish a short burst before
    // another process even starts. Cap only those competing turns.
    let manager = TASK_MANAGER.exclusive_access();
    let count = manager.ready_queue.len() + 1;
    let siblings = count <= 8
        && manager.ready_queue.front().is_some_and(|peer| {
            let Some(task) = super::processor::current_task() else {
                return false;
            };
            if task.tgid() == peer.group || peer.parent == 0 {
                return false;
            }
            let inner = peer.inner_exclusive_access();
            inner.scheduling.priority == 0
                && inner.signals.can_dispatch()
                && task
                    .inner_exclusive_access()
                    .parent
                    .as_ref()
                    .is_some_and(|parent| parent.as_ptr() as usize == peer.parent)
        });
    let rate = if siblings {
        1_000
    } else {
        (25 * count).clamp(timer::TICKS_PER_SEC, 500)
    };
    let duration = timer::frequency() / rate;
    timer::get_time().saturating_add(duration.max(1))
}

#[cfg(feature = "disk-suite")]
pub(super) fn has_ready_normal_task() -> bool {
    TASK_MANAGER
        .exclusive_access()
        .ready_queue
        .iter()
        .rev()
        .any(|task| {
            let inner = task.inner_exclusive_access();
            inner.scheduling.priority == 0 && inner.signals.can_dispatch()
        })
}

#[cfg(feature = "disk-suite")]
pub(super) fn enqueue_preempted(task: Arc<TaskControlBlock>) {
    let mut manager = TASK_MANAGER.exclusive_access();
    if task.inner_exclusive_access().scheduling.priority != 0 {
        manager.enqueue_rt(task, true);
    } else {
        manager.add(task);
    }
}

/// Linux places a task whose real-time priority is lowered at the front of
/// its new priority, and one whose priority is raised at the back.
#[cfg(feature = "disk-suite")]
pub(super) fn reprioritize(task: &Arc<TaskControlBlock>, old: i32, new: i32) {
    let mut manager = TASK_MANAGER.exclusive_access();
    if let Some(i) = manager
        .ready_queue
        .iter()
        .position(|t| Arc::ptr_eq(t, task))
    {
        let task = manager.ready_queue.remove(i).unwrap().task;
        if new == 0 {
            manager.add(task);
        } else {
            manager.enqueue_rt(task, new < old);
        }
    }
}
