// SPDX-License-Identifier: GPL-3.0-only
//! Single-hart disk-suite processes and threads. Switching address spaces saves
//! the resident private image and stack in kernel-only backing. Members of the
//! same thread group retain those mappings and restore their own GPR/FPU context.
use super::*;
use crate::la::{constant_clock, timer};
use crate::la_signals::{Actions, SignalInfo, Signals, validate_kill};
use crate::la_user_elf::{IMAGE_BYTES, ImageMapping};
use crate::linux_times::{CpuTimes, clock_ticks};
use crate::vfs::User;

#[path = "la_suite_clock.rs"]
mod clock;

pub(super) const LIMIT: usize = 8; // Number of independent address spaces.
#[path = "la_suite_select.rs"]
mod select;
#[path = "la_suite_socket.rs"]
mod socket;
const TASKS: usize = 32;
#[path = "la_suite_sigframe.rs"]
mod sigframe;
#[path = "la_suite_threads.rs"]
mod threads;
pub(super) use sigframe::map_sigreturn;
const SIGCHLD: usize = 17;
const CLONE_CHILD_CLEARTID: usize = 0x0020_0000;
const CLONE_CHILD_SETTID: usize = 0x0100_0000;

struct Backing {
    flags: [u8; PRIVATE_PAGES],
    image: [u8; IMAGE_BYTES],
    stack: [u8; STACK_BYTES],
}

static mut SAVED: [Backing; LIMIT] = [const {
    Backing {
        flags: [0; PRIVATE_PAGES],
        image: [0; IMAGE_BYTES],
        stack: [0; STACK_BYTES],
    }
}; LIMIT];

#[derive(Clone, Copy, Debug, PartialEq)]
enum State {
    Free,
    Ready,
    Waiting,
    Sleeping(u64),
    ClockSleep {
        deadline: u64,
        remaining: usize,
    },
    PipeWait(u64),
    SignalWait {
        mask: u64,
        deadline: u64,
    },
    Futex {
        key: threads::FutexKey,
        mask: u32,
        deadline: u64,
    },
    Exited(i32), // A leader that called SYS_exit while workers are still alive.
    Zombie(i32),
}

impl State {
    fn is_live(self) -> bool {
        !matches!(self, Self::Free | Self::Zombie(_))
    }
}

struct Task {
    select_wait: Option<select::Wait>,
    socket_wait: Option<(crate::ipv4::SocketId, u64)>,
    id: ProcessIdentity,
    group: usize,
    sid: i32,
    pgid: i32,
    execed: bool,
    wait_pgid: Option<i32>,
    clear_tid: usize,
    robust: usize,
    context: Context,
    mapping: ImageMapping,
    limits: crate::linux_rlimit::Limits,
    state: State,
    signals: Signals,
    started_at: u64,
    cpu: CpuTimes,
}

// Only one active hart can copy old userspace arguments at a time. Keep the
// bounded argument buffer in kernel BSS rather than on the trap stack.
static mut EXEC_INPUT: crate::linux_exec::ExecInput = crate::linux_exec::ExecInput::EMPTY;

impl Task {
    const EMPTY: Self = Self {
        select_wait: None,
        socket_wait: None,
        group: 0,
        sid: 1, // New suite jobs inherit the supervisor’s session and process group.
        pgid: 1,
        execed: false,
        wait_pgid: None,
        clear_tid: 0,
        robust: 0,
        id: ProcessIdentity {
            pid: 0,
            parent_pid: 0,
        },
        context: Context::new(0, 0),
        mapping: ImageMapping::EMPTY,
        limits: crate::linux_rlimit::Limits::new(STACK_BYTES, crate::vfs::MAX_FDS),
        state: State::Free,
        signals: Signals::EMPTY,
        started_at: 0,
        cpu: CpuTimes::ZERO,
    };

    fn complete_syscall(&mut self, value: isize) {
        self.wait_pgid = None;
        self.context.pc += 4;
        self.context.regs[4] = value as usize;
    }

    fn exec(
        &mut self,
        slot: usize,
        stack_limit: usize,
        args: [usize; 6],
        space: &mut AddressSpace<'_>,
        fs: &mut SuiteFiles<'_, '_>,
    ) -> Result<(), isize> {
        // SAFETY: PLV3 is stopped, there are no concurrent users of the
        // active task or EXEC_INPUT, and no input slice survives this call.
        let input = unsafe { &mut *addr_of_mut!(EXEC_INPUT) };
        input.capture([args[0], args[1], args[2]], UserMemory::load)?;
        input.with_vectors(|path, argv, envp| {
            let mut headers = crate::linux_exec::shebang::ScriptHeaders::EMPTY;
            let exe = headers.resolve(path, fs.elf_buffer, |name, output| {
                fs.descriptors
                    .read_exec_cached(fs.disk, name, output, &mut fs.cached_exec)
            })?;
            let identity = fs.descriptors.exec_identity(fs.disk, exe.path)?;
            exe.with_argv(argv, |argv| {
                // SAFETY: path/argv/envp now reside in kernel RAM. prepare_exec
                // validates everything before touching the stopped task's pages.
                let program = fs.load_program(exe.size)?;
                let user = unsafe {
                    program.exec(
                        path,
                        argv,
                        envp,
                        stack_limit,
                        &mut *addr_of_mut!(IMAGE.0),
                        &mut *addr_of_mut!(STACK.0),
                    )
                }?;
                // Commit to the new image only after the path, ELF and initial
                // stack are valid. The current slot and parent/child IDs survive.
                suite_vm::exit(space, fs.descriptors);
                self.mapping = user.mapping;
                activate_image(space, self.mapping, true);
                fs.descriptors.set_exec_identity(identity);
                fs.descriptors.close_on_exec();
                fs.descriptors.proc_exec(slot, path, argv.iter().copied());
                self.context = Context::new(user.entry, user.sp);
                self.execed = true;
                Ok(())
            })
        })
    }
}

// Keep the per-signal ABI data out of the kernel stack. run() borrows this
// table exclusively for the duration of each single-hart suite case.
static mut SIGNAL_ACTIONS: [Actions; LIMIT] = [Actions::EMPTY; LIMIT];

struct Tasks<'a> {
    slots: &'a mut [Task; TASKS],
    actions: &'a mut [Actions; LIMIT],
    active: usize,
    // Start of the current CPU turn, shared by all syscalls in this turn.
    scheduled_at: u64,
    // The slot whose trap is being serviced. Paused before any scheduler idle.
    kernel_slice: Option<(usize, u64)>,
}

impl<'a> Tasks<'a> {
    fn new(
        id: ProcessIdentity,
        context: Context,
        mapping: ImageMapping,
        actions: &'a mut [Actions; LIMIT],
    ) -> Self {
        // Only the boot hart enters a case. Keep the saved GPR/FPU contexts out of the trap stack.
        static mut SLOTS: [Task; TASKS] = [const { Task::EMPTY }; TASKS];
        let slots = unsafe { &mut *addr_of_mut!(SLOTS) };
        slots.fill_with(|| Task::EMPTY);
        slots[0] = Task {
            id,
            context,
            mapping,
            limits: Task::EMPTY.limits,
            state: State::Ready,
            signals: Signals::EMPTY,
            started_at: constant_clock::ticks(),
            ..Task::EMPTY
        };
        actions[0] = Actions::EMPTY;
        Self {
            slots,
            active: 0,
            scheduled_at: constant_clock::ticks(),
            kernel_slice: None,
            actions,
        }
    }

    /// Snapshot the running thread group's limits before entering the shared VFS.
    fn current_limits(&self) -> crate::linux_rlimit::Limits {
        self.slots[self.slots[self.active].group].limits
    }

    fn finish_kernel_slice(&mut self) {
        if let Some((slot, start)) = self.kernel_slice.take() {
            self.slots[slot]
                .cpu
                .add_system(constant_clock::ticks().wrapping_sub(start));
        }
    }

    /// The single hart has stopped user execution, so every VFS operation
    /// sees one coherent task table, including adopted children and zombies.
    fn publish_tasks(&self, files: &mut crate::vfs::FileState, hz: u64) {
        for (slot, task) in self.slots[..LIMIT].iter().enumerate() {
            let state = match task.state {
                State::Free => {
                    files.proc_task(slot, (0, 0), (0, 0), 0, 0, 0);
                    continue;
                }
                State::Ready => b'R',
                State::Waiting
                | State::Sleeping(_)
                | State::ClockSleep { .. }
                | State::PipeWait(_)
                | State::SignalWait { .. }
                | State::Futex { .. } => b'S',
                State::Exited(_) => b'Z',
                State::Zombie(_) => b'Z',
            };
            files.proc_task(
                slot,
                (task.id.pid, task.id.parent_pid),
                (task.pgid, task.sid),
                state,
                clock_ticks(task.cpu.user, hz),
                clock_ticks(task.started_at, hz),
            );
        }
    }

    fn save(&self, slot: usize) {
        let bytes = self.slots[self.slots[self.active].group]
            .mapping
            .used_bytes();
        // SAFETY: all users are stopped; SAVED is disjoint from PLV3 mappings,
        // and only this synchronous suite loop can access these static arrays.
        unsafe {
            (&mut *addr_of_mut!(SAVED[slot].image))[..bytes]
                .copy_from_slice(&(&*addr_of!(IMAGE.0))[..bytes]);
            (*addr_of_mut!(SAVED[slot].stack)).copy_from_slice(&*addr_of!(STACK.0));
            (*addr_of_mut!(SAVED[slot].flags)).copy_from_slice(&*addr_of!(PAGE_FLAGS));
        }
    }

    fn switch(
        &mut self,
        slot: usize,
        space: &mut AddressSpace<'_>,
        fs: &mut crate::vfs::FileState,
    ) {
        let previous = self.slots[self.active].group;
        let owner = self.slots[slot].group;
        if previous != owner {
            if self.slots[previous].state.is_live() {
                self.save(previous);
            }
            let slot = owner;
            let mapping = self.slots[owner].mapping;
            let bytes = mapping.used_bytes();
            // SAFETY: the destination task previously saved its pages or
            // received a full private snapshot at fork, and PLV3 is stopped.
            unsafe {
                (&mut *addr_of_mut!(IMAGE.0))[..bytes]
                    .copy_from_slice(&(&*addr_of!(SAVED[slot].image))[..bytes]);
                (*addr_of_mut!(STACK.0)).copy_from_slice(&*addr_of!(SAVED[slot].stack));
                (*addr_of_mut!(PAGE_FLAGS)).copy_from_slice(&*addr_of!(SAVED[slot].flags));
            }
            activate_image(space, mapping, false);
            suite_vm::select(slot, space);
        }
        self.active = slot;
        let pid = self.slots[owner].id.pid;
        // Only slots whose descriptor state was created successfully are runnable.
        fs.select_process(pid)
            .expect("runnable task has descriptors");
        self.scheduled_at = constant_clock::ticks();
    }

    fn next_ready(&self) -> Option<usize> {
        (1..=TASKS)
            .map(|step| (self.active + step) % TASKS)
            .find(|&slot| {
                let task = &self.slots[slot];
                task.state == State::Ready
                    || (matches!(task.state, State::ClockSleep { .. })
                        && (task.signals.caught_ready().is_some()
                            || task.signals.fatal().is_some()))
            })
    }

    fn next_deadline(&self) -> Option<u64> {
        self.slots
            .iter()
            .filter_map(|task| match task.state {
                State::Sleeping(deadline)
                | State::ClockSleep { deadline, .. }
                | State::SignalWait { deadline, .. }
                | State::Futex { deadline, .. } => Some(deadline),
                _ => None,
            })
            .min()
    }

    fn wake_waiters(&mut self, now: u64, pipe_generation: u64) -> bool {
        let mut woke = false;
        for task in self.slots.iter_mut() {
            let ready = match task.state {
                State::Sleeping(end) | State::ClockSleep { deadline: end, .. } => end <= now,
                State::Futex { deadline, .. } if deadline <= now => {
                    task.context.regs[4] = -110isize as usize;
                    true
                }
                State::SignalWait { deadline, mask } => {
                    if task.signals.waited(mask).is_some() {
                        true // retry the syscall to copy into this process's active mapping
                    } else if deadline <= now {
                        task.complete_syscall(-11);
                        true
                    } else {
                        false
                    }
                }
                State::PipeWait(seen) => seen != pipe_generation,
                _ => false,
            };
            if ready {
                task.state = State::Ready;
                woke = true;
            }
        }
        woke
    }

    fn next_runnable(&mut self, case_limit: u64, pipe_generation: u64) -> Option<usize> {
        loop {
            let now = constant_clock::ticks();
            if now >= case_limit {
                return None;
            }
            self.wake_waiters(now, pipe_generation);
            if let Some(next) = self.next_ready() {
                return Some(next);
            }
            timer::idle_until(self.next_deadline()?.min(case_limit));
        }
    }

    fn fork(
        &mut self,
        args: [usize; 6],
        next_pid: &mut usize,
        fs: &mut crate::vfs::FileState,
    ) -> Result<usize, isize> {
        const THREAD: usize = 0x100 | 0x200 | 0x400 | 0x800 | 0x10000;
        const SETTLS: usize = 0x80000;
        const PARENT_SETTID: usize = 0x100000;
        let extra = CLONE_CHILD_SETTID | CLONE_CHILD_CLEARTID | SETTLS | PARENT_SETTID;
        let thread =
            args[0] & THREAD == THREAD && args[0] & !(THREAD | extra | 0x40000 | 0x400000) == 0;
        if !thread && args[0] & !extra != SIGCHLD {
            return Err(-22);
        }
        let sp = args[1];
        if (thread && sp == 0)
            || (sp != 0 && (!sp.is_multiple_of(16) || !UserMemory::check(sp - 1, 1, true)))
        {
            return Err(-14);
        }
        if args[0] & PARENT_SETTID != 0 && !UserMemory::check(args[2], 4, true) {
            return Err(-14);
        }
        // LoongArch raw clone takes child_tid before TLS (a3 then a4).
        let (child_tid, tls) = (args[3], args[4]);
        if args[0] & CLONE_CHILD_SETTID != 0 && !UserMemory::check(child_tid, 4, true) {
            return Err(-14);
        }
        let child = (if thread { LIMIT..TASKS } else { 0..LIMIT })
            .find(|&slot| self.slots[slot].state == State::Free)
            .ok_or(-11isize)?;
        let pid = *next_pid;
        if pid > crate::vfs::PROC_PID_MAX {
            return Err(-11);
        }
        let group = self.slots[self.active].group;
        let parent = self.slots[group].id.pid;
        if !thread {
            let tids = suite_vm::fork_tid_pages(
                (args[0] & PARENT_SETTID != 0).then_some(args[2]),
                (args[0] & CLONE_CHILD_SETTID != 0).then_some(child_tid),
            )?;
            fs.fork_process(parent, pid)?;
            suite_vm::fork(child, pid, tids, fs);
            self.save(child);
            self.actions[child] = self.actions[group];
            fs.proc_fork(group, child);
        }
        if args[0] & PARENT_SETTID != 0 {
            UserMemory::store(args[2], &(pid as i32).to_le_bytes())?;
        }
        *next_pid += 1;
        let mut task = Task {
            signals: self.slots[self.active].signals.fork(),
            ..self.slots[self.active]
        };
        task.limits = self.slots[group].limits;
        task.sid = self.slots[group].sid;
        task.pgid = self.slots[group].pgid;
        task.execed = false;
        task.robust = 0;
        task.group = if thread { group } else { child };
        task.clear_tid = if args[0] & CLONE_CHILD_CLEARTID != 0 {
            child_tid
        } else {
            0
        };
        if args[0] & SETTLS != 0 {
            task.context.regs[2] = tls;
        }
        task.started_at = constant_clock::ticks();
        task.cpu = CpuTimes::ZERO;
        task.id = ProcessIdentity {
            pid,
            parent_pid: if thread {
                self.slots[group].id.parent_pid
            } else {
                parent
            },
        };
        task.complete_syscall(0);
        if sp != 0 {
            task.context.regs[3] = sp;
        }
        self.slots[child] = task;
        self.slots[self.active].complete_syscall(pid as isize);
        Ok(child)
    }

    // LA assigns monotonically increasing PIDs within a suite job. A group
    // survives its original leader as long as another member still exists.
    fn has_group(&self, pgid: i32, sid: i32) -> bool {
        (pgid == 1 && sid == 1)
            || self.slots[..LIMIT]
                .iter()
                .any(|t| t.state != State::Free && t.pgid == pgid && t.sid == sid)
    }

    fn setpgid(&mut self, pid: i32, pgid: i32) -> isize {
        let caller = &self.slots[self.slots[self.active].group];
        let pid = if pid == 0 { caller.id.pid as i32 } else { pid };
        let pgid = if pgid == 0 { pid } else { pgid };
        if pgid < 0 {
            return -22;
        }
        let Some(slot) = self
            .slots
            .iter()
            .position(|t| t.state != State::Free && t.id.pid as i32 == pid)
        else {
            return -3;
        };
        let target = &self.slots[slot];
        if target.group != slot {
            return -22; // setpgid takes a process leader, even when called by a worker.
        }
        if caller.id.pid != target.id.pid {
            if target.id.parent_pid != caller.id.pid {
                return -3;
            }
            if target.sid != caller.sid {
                return -1;
            }
            if target.execed {
                return -13;
            }
        }
        if target.sid == pid || (pgid != pid && !self.has_group(pgid, caller.sid)) {
            return -1;
        }
        self.slots[slot].pgid = pgid;
        0
    }

    fn session(&mut self, id: usize, pid: i32) -> isize {
        let owner = self.slots[self.active].group;
        if id == 157 {
            let leader = &self.slots[owner];
            let pid = leader.id.pid as i32;
            if leader.sid == pid || self.has_group(pid, leader.sid) {
                return -1;
            }
            let leader = &mut self.slots[owner];
            leader.sid = pid;
            leader.pgid = pid;
            return pid as isize;
        }
        if pid == 1 {
            return 1; // the suite supervisor
        }
        let slot = if pid == 0 {
            Some(owner)
        } else {
            self.slots
                .iter()
                .find(|t| t.state != State::Free && t.id.pid as i32 == pid)
                .map(|t| t.group)
        };
        slot.map_or(-3, |s| {
            (if id == 155 {
                self.slots[s].pgid
            } else {
                self.slots[s].sid
            }) as isize
        })
    }

    fn wait(&mut self, args: [usize; 6]) -> Option<isize> {
        let [selector, status, options, usage, ..] = args;
        // The shared check validates selector and option bits first.
        if let Err(error) = crate::linux_process_abi::validate_wait4(selector, options) {
            return Some(error);
        }
        let id = selector as i32;
        let flags = options as u32;
        // All supported children are SIGCHLD processes.
        if flags & (1 << 31) != 0 && flags & (1 << 30) == 0 {
            return Some(crate::linux_process_abi::wait4_without_children(
                selector, options,
            ));
        }
        let parent = self.slots[self.slots[self.active].group].id.pid;
        // Linux resolves wait4(0) at entry. A thread or the caller's parent
        // can move this process to another group while the syscall sleeps.
        let parent_pgid = self.slots[self.active]
            .wait_pgid
            .take()
            .unwrap_or(self.slots[self.slots[self.active].group].pgid);
        let mut matched = false;
        for task in self.slots[..LIMIT].iter_mut() {
            if task.state == State::Free || task.id.parent_pid != parent {
                continue;
            }
            let selected = match id {
                -1 => true,
                0 => task.pgid == parent_pgid,
                n if n > 0 => n as usize == task.id.pid,
                n => n.checked_neg() == Some(task.pgid),
            };
            if !selected {
                continue;
            }
            matched = true;
            if let State::Zombie(code) = task.state {
                if usage != 0 {
                    // wait4 rusage also contains fields beyond the times(2) counters.
                    return Some(-95);
                }
                if status != 0
                    && let Err(error) = UserMemory::store(status, &code.to_ne_bytes())
                {
                    return Some(error); // preserve the zombie for a later retry
                }
                if code & 0x7f != 0 {
                    crate::suite::reportln!(
                        "[la-signal] wait4 parent={} reaped={} status={:#x}",
                        parent,
                        task.id.pid,
                        code
                    );
                }
                // Only a successful reap transfers the child and its waited descendants.
                let pid = task.id.pid;
                let child_cpu = task.cpu;
                task.state = State::Free;
                self.slots[self.active].cpu.reap(child_cpu);
                return Some(pid as isize);
            }
        }
        match (matched, flags & 1 != 0) {
            (false, _) => Some(crate::linux_process_abi::wait4_without_children(
                selector, options,
            )),
            (true, true) => Some(0),
            (true, false) => {
                if id == 0 {
                    self.slots[self.active].wait_pgid = Some(parent_pgid);
                }
                None
            }
        }
    }

    fn kill(&mut self, selector: i32, signal: usize) -> Result<(), isize> {
        validate_kill(signal)?;
        if selector == 1 {
            // The suite supervisor exists but has no userspace signal handler.
            return if signal == 0 { Ok(()) } else { Err(-1) };
        }
        let sender = self.slots[self.active].group;
        let info = SignalInfo::process(self.slots[sender].id.pid);
        let mut found = false;
        for group in 0..LIMIT {
            let leader = &self.slots[group];
            if leader.state == State::Free {
                continue;
            }
            let selected = match selector {
                0 => leader.pgid == self.slots[sender].pgid,
                -1 => group != sender,
                n if n > 0 => leader.id.pid == n as usize,
                n => n.checked_neg() == Some(leader.pgid),
            };
            if !selected {
                continue;
            }
            found = true; // kill(pid, 0) also observes unreaped zombies.
            if signal == 0 || !leader.state.is_live() {
                continue;
            }
            let bit = 1u64 << (signal as u32 - 1);
            let mut fallback = None;
            let mut target = None;
            for (slot, member) in self.slots.iter().enumerate() {
                if member.group != group
                    || !member.state.is_live()
                    || matches!(member.state, State::Exited(_))
                {
                    continue;
                }
                fallback.get_or_insert(slot);
                if member.signals.blocked & bit == 0
                    || matches!(member.state,State::SignalWait{mask,..} if mask & bit != 0)
                {
                    target = Some(slot);
                    break;
                }
            }
            if let Some(slot) = target.or(fallback) {
                self.slots[slot].signals.send(signal, info)?;
            }
        }
        if found { Ok(()) } else { Err(-3) } // ESRCH
    }

    fn finish(&mut self, slot: usize, wait_status: i32, fs: &mut crate::vfs::FileState) {
        let id = self.slots[slot].id;
        fs.exit_process(id.pid);
        self.slots[slot].state = if id.parent_pid == 1 {
            crate::suite::reportln!(
                "[la-process] supervisor reaped={} status={:#x}",
                id.pid,
                wait_status
            );
            State::Free
        } else {
            State::Zombie(wait_status)
        };
        let parent_group = self.slots[..LIMIT]
            .iter()
            .position(|t| t.state.is_live() && t.id.pid == id.parent_pid);
        for task in self.slots.iter_mut() {
            if task.state == State::Free {
                continue;
            }
            if Some(task.group) == parent_group && task.state == State::Waiting {
                task.state = State::Ready;
            }
            if task.id.parent_pid == id.pid {
                task.id.parent_pid = 1; // suite supervisor adopts orphans
                crate::suite::reportln!("[la-process] adopted={} from={}", task.id.pid, id.pid);
                if let State::Zombie(status) = task.state {
                    crate::suite::reportln!(
                        "[la-process] supervisor reaped={} status={:#x}",
                        task.id.pid,
                        status
                    );
                    task.state = State::Free;
                }
            }
            if task.id.pid == id.parent_pid {
                let _ = task
                    .signals
                    .send(SIGCHLD, SignalInfo::child(id.pid, wait_status));
            }
        }
        self.wake_signaled();
    }
}

pub(super) fn run(
    space: &mut AddressSpace<'_>,
    context: Context,
    mapping: ImageMapping,
    root: ProcessIdentity,
    next_pid: &mut usize,
    fs: &mut SuiteFiles<'_, '_>,
) -> Stop {
    if fs.descriptors.select_process(root.pid).is_err() {
        return Stop::Fault;
    }
    let Some(hz) = constant_clock::frequency() else {
        fs.descriptors.exit_process(root.pid);
        return Stop::Fault;
    };
    let budget = (u128::from(hz) * fs.user_timeout_ms as u128).div_ceil(1000);
    let case_limit = constant_clock::ticks().saturating_add(budget.min(u64::MAX.into()) as u64);
    // SAFETY: only one case can own the boot hart and run PLV3 at a time.
    let actions = unsafe { &mut *addr_of_mut!(SIGNAL_ACTIONS) };
    let mut tasks = Tasks::new(root, context, mapping, actions);
    let mut root_stop = None;
    let mut root_session = tasks.slots[0].sid;
    let mut release_detached = false;
    let mut missing = crate::suite::MissingSyscalls::default();
    let mut forked = 0;
    let mut reaped = 0;
    loop {
        tasks.finish_kernel_slice();
        // A busy peer can run until a sleeper is due, but no user process
        // or idle wait is allowed to outlive this case's hardware deadline.
        let now = constant_clock::ticks();
        if now >= case_limit {
            break;
        }
        // Pipe endpoints can also close during exec, dup replacement or exit.
        // Observe all such transitions before running another user instruction.
        let woke = tasks.wake_waiters(now, fs.descriptors.pipe_generation());
        let peer = tasks.next_ready().filter(|&next| next != tasks.active);
        let slice_end = tasks.scheduled_at.saturating_add((hz / 100).max(4));
        if let Some(next) = peer
            && (woke || now >= slice_end)
        {
            tasks.switch(next, space, fs.descriptors);
            continue;
        }
        let mut deadline = tasks.next_deadline().unwrap_or(case_limit).min(case_limit);
        if peer.is_some() {
            // Frequent syscalls do not grant a fresh quantum. A runnable peer
            // must receive CPU even if user code never stays in PLV3 for 10 ms.
            deadline = deadline.min(slice_end);
        }
        let interval = Some(deadline.saturating_sub(now).max(1) as usize);
        let active = tasks.active;
        let limits = tasks.current_limits();
        UserMemory::set_nofile_limit(limits.nofile.soft);
        let stack_limit = limits.stack.soft;
        if let Err(sig) = tasks.deliver_active(hz) {
            if tasks.slots[tasks.slots[active].group].id.pid == root.pid {
                root_stop = Some(Stop::Fault);
            }
            tasks.exit_task(active, sig, true, space, fs.descriptors);
            if let Some(next) = tasks.next_runnable(case_limit, fs.descriptors.pipe_generation()) {
                tasks.switch(next, space, fs.descriptors);
                continue;
            }
            break;
        }
        let tgid = tasks.slots[tasks.slots[active].group].id.pid;
        let task = &mut tasks.slots[active];
        suite_vm::refresh(space);
        let entered_at = constant_clock::ticks();
        // SAFETY: the sole hart owns the active slot, its pages and the timer.
        let event = unsafe { trap::resume_for(space, &mut task.context, interval) };
        let trapped_at = constant_clock::ticks();
        let user = task.context.last_user_ticks();
        task.cpu.add_user(user);
        // Setting up and restoring the trap context used the same hart in PLV0.
        task.cpu
            .add_system(trapped_at.wrapping_sub(entered_at).saturating_sub(user));
        tasks.kernel_slice = Some((active, trapped_at));
        assert_eq!(event.plv, 3);
        let id = task.context.regs[11];
        let args: [usize; 6] = task.context.regs[4..10].try_into().unwrap();
        if event.is_timer() {
            // PC already identifies the interrupted instruction. The common
            // dispatch path wakes due sleepers without advancing that PC.
        } else if suite_vm::resolve_fault(event.badv, event.code, space) {
            continue; // Retry the instruction using the newly installed leaf.
        } else if event.code != 11 || matches!(id, 93 | 94) {
            let (stop, status) = if event.code == 11 {
                let code = (args[0] & 0xff) as i32;
                (Stop::Exit(code), code << 8)
            } else {
                crate::println!(
                    "\n[la-firstcase] user fault ecode={} pc={:#x} badv={:#x}",
                    event.code,
                    task.context.pc,
                    event.badv
                );
                let signal = match event.code {
                    ecode if suite_vm::past_eof_fault(event.badv, ecode) => 7,
                    8 | 9 => 7,   // address/alignment error: SIGBUS
                    12 => 5,      // breakpoint: SIGTRAP
                    13 | 14 => 4, // illegal or privileged instruction: SIGILL
                    18 => 8,      // floating-point exception: SIGFPE
                    _ => 11,      // page or permission fault: SIGSEGV
                };
                (Stop::Fault, signal)
            };
            if task.id.pid == root.pid {
                root_session = task.sid;
                root_stop = Some(stop);
            }
            tasks.exit_task(
                active,
                status,
                event.code != 11 || id == 94,
                space,
                fs.descriptors,
            );
        } else if let Some(runnable) = task.try_socket(fs.descriptors, id, args, hz, tgid) {
            if runnable {
                continue;
            }
        } else {
            match id {
                72 | 73 => {
                    if task.wait_fds(fs.descriptors, id, args, limits.nofile.soft, hz) {
                        continue;
                    }
                }
                96 | 178 => {
                    if id == 96 {
                        task.clear_tid = args[0];
                    }
                    task.complete_syscall(task.id.pid as isize);
                    continue;
                }
                98..=100 | 113 | 137 => {
                    if let Some(value) = tasks.thread_syscall(id, args, hz) {
                        tasks.slots[active].complete_syscall(value);
                        continue;
                    }
                }
                101 => {
                    let now = constant_clock::ticks();
                    let deadline = crate::linux_sleep::deadline(args[0], now, hz, UserMemory::load);
                    match deadline {
                        Ok(end) => {
                            // Ordinary completion leaves rem untouched.
                            task.complete_syscall(0);
                            if end > now {
                                task.state = State::Sleeping(end);
                            } else {
                                continue;
                            }
                        }
                        Err(error) => {
                            task.complete_syscall(error);
                            continue;
                        }
                    }
                }
                115 => {
                    if !task.clock_nanosleep(args, hz) {
                        continue;
                    }
                }
                129..=131 | 134 | 135 => {
                    let result = match id {
                        129 => tasks
                            .kill(args[0] as i32, args[1] as u32 as usize)
                            .map_or_else(|errno| errno, |()| 0),
                        130 | 131 => {
                            let (tid, sig) = if id == 130 {
                                (args[0], args[1])
                            } else {
                                (args[1], args[2])
                            };
                            let found = tasks
                                .slots
                                .iter()
                                .position(|t| t.state.is_live() && t.id.pid == tid);
                            match found {
                                Some(i)
                                    if id == 130
                                        || tasks.slots[tasks.slots[i].group].id.pid == args[0] =>
                                {
                                    tasks.slots[i]
                                        .signals
                                        .send(sig, SignalInfo::thread(tgid))
                                        .map_or_else(|e| e, |()| 0)
                                }
                                _ => -3,
                            }
                        }
                        134 => task.signals.sigaction(
                            &mut tasks.actions[task.group],
                            args,
                            UserMemory::load,
                            UserMemory::store,
                        ),
                        _ => task
                            .signals
                            .sigprocmask(args, UserMemory::load, UserMemory::store),
                    };
                    tasks.slots[active].complete_syscall(result);
                    if result != 0 {
                        continue;
                    }
                    if id == 134 && args[1] != 0 {
                        let group = tasks.slots[active].group;
                        for (slot, t) in tasks.slots.iter_mut().enumerate() {
                            if slot != active && t.state.is_live() && t.group == group {
                                t.signals
                                    .apply(&tasks.actions[group], args[0] as u32 as usize);
                            }
                        }
                    }
                    tasks.wake_signaled();
                    continue;
                }
                139 => {
                    if task.restore_frame().is_err() {
                        let signal = 11;
                        if tasks.slots[tasks.slots[active].group].id.pid == root.pid {
                            root_stop = Some(Stop::Fault);
                        }
                        tasks.exit_task(active, signal, true, space, fs.descriptors);
                    } else {
                        continue;
                    }
                }
                153 => {
                    let now = constant_clock::ticks();
                    let mut usage = task.cpu;
                    usage.add_system(now.wrapping_sub(trapped_at));
                    let value =
                        crate::linux_times::times(args[0], usage, now, hz, UserMemory::store);
                    task.complete_syscall(value);
                    continue;
                }
                154 => {
                    let value = tasks.setpgid(args[0] as i32, args[1] as i32);
                    tasks.slots[active].complete_syscall(value);
                    continue;
                }
                155..=157 => {
                    let value = tasks.session(id, args[0] as i32);
                    tasks.slots[active].complete_syscall(value);
                    continue;
                }
                163 | 164 | 261 => {
                    let result = crate::linux_rlimit::syscall(
                        id,
                        args,
                        UserMemory::load,
                        UserMemory::store,
                        |pid, resource, change| {
                            let slot = if pid == 0 {
                                active
                            } else {
                                tasks
                                    .slots
                                    .iter()
                                    .position(|t| {
                                        t.state != State::Free && t.id.pid == pid as usize
                                    })
                                    .ok_or(-3isize)?
                            };
                            let group = tasks.slots[slot].group;
                            tasks.slots[group].limits.apply(resource, change)
                        },
                    );
                    if result == Err(-38) {
                        missing.record(id);
                    }
                    tasks.slots[active].complete_syscall(result.map_or_else(|e| e, |()| 0));
                    continue;
                }
                179 => {
                    // QEMU virt's constant clock advances from machine startup.
                    // Linux sysinfo counts the supervisor and unreaped tasks.
                    let uptime = constant_clock::ticks().div_ceil(hz);
                    let procs = 1 + tasks
                        .slots
                        .iter()
                        .filter(|t| t.state != State::Free)
                        .count();
                    let info = fs.descriptors.memory().sysinfo(uptime, procs as u16);
                    let result = UserMemory::store(args[0], &info).map_or_else(|e| e, |()| 0);
                    tasks.slots[active].complete_syscall(result);
                    continue;
                }
                194..=197 => {
                    task.complete_syscall(suite_vm::shm::syscall(id, args, tgid, space, fs));
                    continue;
                }
                214 | 215 | 222 | 226 => {
                    task.complete_syscall(suite_vm::syscall(id, args, space, fs));
                    continue;
                }
                220 => match tasks.fork(args, next_pid, fs.descriptors) {
                    Ok(child) => {
                        forked += 1;
                        tasks.switch(child, space, fs.descriptors);
                        if args[0] & CLONE_CHILD_SETTID != 0 {
                            // LoongArch's raw clone takes child_tid in a3. Write
                            // in the child's active mappings before its first
                            // user instruction, as in Linux schedule_tail.
                            let tid = tasks.slots[child].id.pid as i32;
                            let _ = UserMemory::store(args[3], &tid.to_le_bytes());
                        }
                        continue;
                    }
                    Err(error) => {
                        tasks.slots[tasks.active].complete_syscall(error);
                        continue;
                    }
                },
                221 => {
                    if active >= LIMIT {
                        task.complete_syscall(-95); // de-threading a nonleader is not yet supported
                        continue;
                    }
                    match task.exec(active, stack_limit, args, space, fs) {
                        Ok(()) => {
                            tasks.actions[active].reset_caught();
                            task.signals.after_exec();
                            task.robust = 0;
                            task.clear_tid = 0;
                            for worker in &mut tasks.slots[LIMIT..] {
                                if worker.group == active {
                                    worker.state = State::Free;
                                }
                            }
                        }
                        Err(error) => task.complete_syscall(error),
                    }
                    // Success resumes at the new ELF entry, never at syscall+4.
                    continue;
                }
                260 => {
                    if let Some(result) = tasks.wait(args) {
                        if result > 0 {
                            reaped += 1;
                        }
                        tasks.slots[tasks.active].complete_syscall(result);
                        continue;
                    }
                    tasks.slots[tasks.active].state = State::Waiting;
                }
                172 => {
                    let owner = task.group;
                    let pid = tasks.slots[owner].id.pid;
                    tasks.slots[active].complete_syscall(pid as isize);
                    continue;
                }
                124 => task.complete_syscall(0), // sched_yield
                _ => {
                    let value = if crate::vfs::FileState::handles(id) {
                        tasks.publish_tasks(fs.descriptors, hz);
                        fs.descriptors
                            .syscall_may_block::<UserMemory, _>(fs.disk, id, args)
                    } else {
                        let outcome = la_user_dispatch(&task.context, &event, task.id, &mut None);
                        debug_assert!(!outcome.exited);
                        Some(outcome.value)
                    };
                    if let Some(value) = value {
                        if value == -38 {
                            missing.record(id);
                        }
                        tasks.slots[active].complete_syscall(value);
                        continue;
                    }
                    // No bytes transferred. Preserve both the syscall PC and
                    // arguments so PLV3 retries after the pipe state changes.
                    tasks.slots[active].state = State::PipeWait(fs.descriptors.pipe_generation());
                }
            }
        }
        // The suite owns the lifetime of all tasks in this case. Finish
        // foreground and same-session background children normally. When the
        // root job has exited and only detached services remain, reclaim
        // those services before launching the next case.
        if matches!(root_stop, Some(Stop::Exit(_)))
            && !tasks
                .slots
                .iter()
                .any(|t| t.state.is_live() && tasks.slots[t.group].sid == root_session)
        {
            release_detached = true;
            break;
        }
        // next_runnable may idle to a sleeping task's deadline.
        tasks.finish_kernel_slice();
        match tasks.next_runnable(case_limit, fs.descriptors.pipe_generation()) {
            Some(next) => tasks.switch(next, space, fs.descriptors),
            None => break,
        }
    }
    // Includes sleeping orphans and live siblings of a timed-out process.
    // Release every remaining descriptor and mapping before the next case
    // can reuse this batch's shared RAM workspace.
    let reached_limit = constant_clock::ticks() >= case_limit;
    for task in tasks.slots.iter() {
        if task.state.is_live() {
            if task.id.pid == tasks.slots[task.group].id.pid {
                fs.descriptors.exit_process(task.id.pid);
            }
            // With no runnable task and no timed wake, the remaining pipe/wait
            // dependencies cannot progress. An earlier root exit is insufficient.
            if !release_detached {
                root_stop = Some(if reached_limit {
                    Stop::Timeout
                } else {
                    Stop::Fault
                });
            }
        }
    }
    suite_vm::finish(space, fs.descriptors);
    missing.report();
    if forked > 0 {
        crate::suite::reportln!("[c-suite] forks={} waits_reaped={}", forked, reaped);
    }
    root_stop.unwrap_or(Stop::Fault) // no runnable task before root exit
}
