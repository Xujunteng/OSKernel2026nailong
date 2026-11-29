// SPDX-License-Identifier: GPL-3.0-only
//! Cooperative processes for the single-hart disk suite. A switch saves the
//! entire private image and stack into kernel-only backing and restores the next
//! process before re-entering PLV3. CPU::resume invalidates the TLB and issues
//! an instruction barrier. No user task can address another task's backing.
use super::*;
use crate::la::{constant_clock, timer};
use crate::la_signals::{Actions, Signals, validate_kill};
use crate::la_user_elf::{IMAGE_BYTES, ImageMapping};
use crate::linux_times::{CpuTimes, clock_ticks};
use crate::vfs::User;

pub(super) const LIMIT: usize = 8;
const SIGCHLD: usize = 17;
const CLONE_CHILD_CLEARTID: usize = 0x0020_0000;
const CLONE_CHILD_SETTID: usize = 0x0100_0000;
const PGID: i32 = 1; // Suite descendants inherit the supervisor's process group.
struct Backing {
    flags: [u8; PRIVATE_PAGES],
    image: [u8; IMAGE_BYTES],
    stack: [u8; USER_REGION_BYTES],
}

static mut SAVED: [Backing; LIMIT] = [const {
    Backing {
        flags: [0; PRIVATE_PAGES],
        image: [0; IMAGE_BYTES],
        stack: [0; USER_REGION_BYTES],
    }
}; LIMIT];

#[derive(Clone, Copy, Debug, PartialEq)]
enum State {
    Free,
    Ready,
    Waiting,
    Sleeping(u64),
    PipeWait(u64),
    Zombie(i32),
}

impl State {
    fn is_live(self) -> bool {
        !matches!(self, Self::Free | Self::Zombie(_))
    }
}

#[derive(Clone, Copy)]
struct Task {
    id: ProcessIdentity,
    context: Context,
    mapping: ImageMapping,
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
        id: ProcessIdentity {
            pid: 0,
            parent_pid: 0,
        },
        context: Context::new(0, 0),
        mapping: ImageMapping::EMPTY,
        state: State::Free,
        signals: Signals::EMPTY,
        started_at: 0,
        cpu: CpuTimes::ZERO,
    };

    fn complete_syscall(&mut self, value: isize) {
        self.context.pc += 4;
        self.context.regs[4] = value as usize;
    }

    fn exec(
        &mut self,
        slot: usize,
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
                fs.descriptors.read_exec(fs.disk, name, output)
            })?;
            exe.with_argv(argv, |argv| {
                // SAFETY: path/argv/envp now reside in kernel RAM. prepare_exec
                // validates everything before touching the stopped task's pages.
                let user = unsafe {
                    la_user_elf::prepare_exec(
                        &fs.elf_buffer[..exe.size],
                        path,
                        argv,
                        envp,
                        &mut *addr_of_mut!(IMAGE.0),
                        &mut *addr_of_mut!(STACK.0),
                    )
                }
                .map_err(|_| -8isize)?;
                // Commit to the new image only after the path, ELF and initial
                // stack are valid. The current slot and parent/child IDs survive.
                suite_vm::exit(space, fs.descriptors);
                self.mapping = user.mapping;
                activate_image(space, self.mapping, true);
                fs.descriptors.close_on_exec();
                fs.descriptors.proc_exec(slot, path, argv.iter().copied());
                self.context = Context::new(user.entry, user.sp);
                Ok(())
            })
        })
    }
}

// Keep the per-signal ABI data out of the kernel stack. run() borrows this
// table exclusively for the duration of each single-hart suite case.
static mut SIGNAL_ACTIONS: [Actions; LIMIT] = [Actions::EMPTY; LIMIT];

struct Tasks<'a> {
    slots: [Task; LIMIT],
    actions: &'a mut [Actions; LIMIT],
    active: usize,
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
        let mut slots = [Task::EMPTY; LIMIT];
        slots[0] = Task {
            id,
            context,
            mapping,
            state: State::Ready,
            signals: Signals::EMPTY,
            started_at: constant_clock::ticks(),
            cpu: CpuTimes::ZERO,
        };
        actions[0] = Actions::EMPTY;
        Self {
            slots,
            active: 0,
            kernel_slice: None,
            actions,
        }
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
        for (slot, task) in self.slots.iter().enumerate() {
            let state = match task.state {
                State::Free => {
                    files.proc_task(slot, 0, 0, 0, 0, 0);
                    continue;
                }
                State::Ready => b'R',
                State::Waiting | State::Sleeping(_) | State::PipeWait(_) => b'S',
                State::Zombie(_) => b'Z',
            };
            files.proc_task(
                slot,
                task.id.pid,
                task.id.parent_pid,
                state,
                clock_ticks(task.cpu.user, hz),
                clock_ticks(task.started_at, hz),
            );
        }
    }

    fn save(&self, slot: usize) {
        let bytes = self.slots[self.active].mapping.used_bytes();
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
        if self.active != slot {
            if self.slots[self.active].state.is_live() {
                self.save(self.active);
            }
            let mapping = self.slots[slot].mapping;
            let bytes = mapping.used_bytes();
            // SAFETY: the destination task previously saved its pages or
            // received a full private snapshot at fork, and PLV3 is stopped.
            unsafe {
                (&mut *addr_of_mut!(IMAGE.0))[..bytes]
                    .copy_from_slice(&(&*addr_of!(SAVED[slot].image))[..bytes]);
                (*addr_of_mut!(STACK.0)).copy_from_slice(&*addr_of!(SAVED[slot].stack));
                (*addr_of_mut!(PAGE_FLAGS)).copy_from_slice(&*addr_of!(SAVED[slot].flags));
            }
            self.active = slot;
            activate_image(space, mapping, false);
            suite_vm::select(slot, space);
        }
        let pid = self.slots[slot].id.pid;
        // Only slots whose descriptor state was created successfully are runnable.
        fs.select_process(pid)
            .expect("runnable task has descriptors");
    }

    fn next_ready(&self) -> Option<usize> {
        (1..=LIMIT)
            .map(|step| (self.active + step) % LIMIT)
            .find(|&slot| self.slots[slot].state == State::Ready)
    }

    fn next_deadline(&self) -> Option<u64> {
        self.slots
            .iter()
            .filter_map(|task| match task.state {
                State::Sleeping(deadline) => Some(deadline),
                _ => None,
            })
            .min()
    }

    fn wake_waiters(&mut self, now: u64, pipe_generation: u64) -> bool {
        let mut woke = false;
        for task in &mut self.slots {
            let ready = match task.state {
                State::Sleeping(end) => end <= now,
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
        // No supported clone shares an mm. Linux clears and wakes a
        // CHILD_CLEARTID address at mm_release only if mm_users > 1.
        if args[0] & !(CLONE_CHILD_SETTID | CLONE_CHILD_CLEARTID) != SIGCHLD {
            return Err(-22); // no thread, shared-VM or namespace clones
        }
        let sp = args[1];
        if sp != 0 && (!sp.is_multiple_of(16) || !UserMemory::check(sp - 1, 1, true)) {
            return Err(-14);
        }
        let child = self
            .slots
            .iter()
            .position(|task| task.state == State::Free)
            .ok_or(-11isize)?;
        let pid = *next_pid;
        if pid > crate::vfs::PROC_PID_MAX {
            return Err(-11);
        }
        let parent = self.slots[self.active].id.pid;
        suite_vm::fork(child, fs)?;
        if let Err(error) = fs.fork_process(parent, pid) {
            suite_vm::discard(child, fs);
            return Err(error);
        }
        *next_pid += 1;
        self.save(child);
        let mut task = self.slots[self.active];
        task.signals = task.signals.fork();
        self.actions[child] = self.actions[self.active];
        fs.proc_fork(self.active, child);
        task.started_at = constant_clock::ticks();
        task.cpu = CpuTimes::ZERO;
        task.id = ProcessIdentity {
            pid,
            parent_pid: parent,
        };
        task.complete_syscall(0);
        if sp != 0 {
            task.context.regs[3] = sp;
        }
        self.slots[child] = task;
        self.slots[self.active].complete_syscall(pid as isize);
        Ok(child)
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
        let parent = self.slots[self.active].id.pid;
        let mut matched = false;
        for task in &mut self.slots {
            if task.state == State::Free || task.id.parent_pid != parent {
                continue;
            }
            let selected = match id {
                -1 | 0 => true,
                n if n > 0 => n as usize == task.id.pid,
                n => -n == PGID,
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
            (true, false) => None,
        }
    }

    fn kill(&mut self, selector: i32, signal: usize) -> Result<(), isize> {
        validate_kill(signal)?;
        if selector == 1 {
            // The suite supervisor exists but has no userspace signal handler.
            return if signal == 0 { Ok(()) } else { Err(-1) };
        }
        let sender = self.slots[self.active].id.pid;
        let mut found = false;
        for task in &mut self.slots {
            let selected = match selector {
                0 => true, // all tasks inherit the same process group
                -1 => task.id.pid != sender,
                n if n > 0 => task.id.pid == n as usize,
                n => n.checked_neg() == Some(PGID),
            };
            if task.state == State::Free || !selected {
                continue;
            }
            found = true; // unreaped zombies also exist for kill(pid, 0)
            if task.state.is_live() {
                task.signals.send(signal)?;
            }
        }
        if found { Ok(()) } else { Err(-3) } // ESRCH
    }

    /// Default-fatal signals require no user frame. Release exactly the
    /// recipient's mappings and descriptors, including when it is asleep.
    fn deliver_fatal(
        &mut self,
        space: &mut AddressSpace<'_>,
        fs: &mut crate::vfs::FileState,
        root: usize,
        root_stop: &mut Option<Stop>,
    ) -> bool {
        let mut terminated = false;
        for slot in 0..LIMIT {
            let task = &self.slots[slot];
            if !task.state.is_live() {
                continue;
            }
            let Some(signal) = task.signals.fatal() else {
                continue;
            };
            crate::suite::reportln!(
                "[la-signal] terminate pid={} parent={} signal={} state={:?}",
                task.id.pid,
                task.id.parent_pid,
                signal,
                task.state
            );
            if task.id.pid == root {
                *root_stop = Some(Stop::Fault);
            }
            if slot == self.active {
                suite_vm::exit(space, fs);
            } else {
                suite_vm::discard(slot, fs);
            }
            self.finish(slot, signal, fs);
            terminated = true;
        }
        terminated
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
        for task in &mut self.slots {
            if task.state == State::Free {
                continue;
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
            if task.id.pid == id.parent_pid && task.state == State::Waiting {
                task.state = State::Ready; // retry the original wait selector
            }
        }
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
        if tasks.wake_waiters(now, fs.descriptors.pipe_generation()) {
            let next = tasks.next_ready().expect("a waiter became runnable");
            tasks.switch(next, space, fs.descriptors);
            continue;
        }
        let deadline = tasks.next_deadline().unwrap_or(case_limit).min(case_limit);
        let interval = Some((deadline - now) as usize);
        let active = tasks.active;
        let task = &mut tasks.slots[active];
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
                    8 | 9 => 7,   // address/alignment error: SIGBUS
                    12 => 5,      // breakpoint: SIGTRAP
                    13 | 14 => 4, // illegal or privileged instruction: SIGILL
                    18 => 8,      // floating-point exception: SIGFPE
                    _ => 11,      // page or permission fault: SIGSEGV
                };
                (Stop::Fault, signal)
            };
            if task.id.pid == root.pid {
                root_stop = Some(stop);
            }
            suite_vm::exit(space, fs.descriptors);
            tasks.finish(active, status, fs.descriptors);
        } else {
            match id {
                96 => {
                    // set_tid_address returns the caller's TID without touching
                    // userspace. Private-mm exit has no clear/wake observer.
                    task.complete_syscall(task.id.pid as isize);
                    continue;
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
                129 | 134 | 135 => {
                    let result = match id {
                        129 => tasks
                            .kill(args[0] as i32, args[1] as u32 as usize)
                            .map_or_else(|errno| errno, |()| 0),
                        134 => task.signals.sigaction(
                            &mut tasks.actions[active],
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
                    // A mask update can make an earlier delivery actionable.
                    // After cleanup, switch() reselects the runnable task's fds.
                    if !tasks.deliver_fatal(space, fs.descriptors, root.pid, &mut root_stop) {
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
                    match task.exec(active, args, space, fs) {
                        Ok(()) => tasks.actions[active] = Actions::EMPTY,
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
    for task in &tasks.slots {
        if task.state.is_live() {
            fs.descriptors.exit_process(task.id.pid);
            // With no runnable task and no timed wake, the remaining pipe/wait
            // dependencies cannot progress. An earlier root exit is insufficient.
            root_stop = Some(if reached_limit {
                Stop::Timeout
            } else {
                Stop::Fault
            });
        }
    }
    suite_vm::finish(space, fs.descriptors);
    missing.report();
    if forked > 0 {
        crate::suite::reportln!("[c-suite] forks={} waits_reaped={}", forked, reaped);
    }
    root_stop.unwrap_or(Stop::Fault) // no runnable task before root exit
}
