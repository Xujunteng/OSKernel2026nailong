// SPDX-License-Identifier: GPL-3.0-only
//! Run one isolated process family at a time and reap it on the idle stack.
use super::{
    PidHandle, TaskContext, TaskControlBlock, add_task, current_task, pid_alloc, processor,
    schedule, take_current_task,
};
use crate::suite::{self, Case, Outcome};
use crate::sync::UPSafeCell;
use crate::{disk, sbi, timer, trap};
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::ptr::addr_of_mut;
use lazy_static::lazy_static;

mod process;
pub(crate) use process::{clone_process, wait4};

const CASE_TIMEOUT_MS: usize = 3_000;
static mut ELF: [u8; suite::MAX_ELF_BYTES] = [0; suite::MAX_ELF_BYTES];
// SAFETY: exec does not schedule, and the suite activates a single guest hart.
static EXEC_INPUT: UPSafeCell<crate::linux_exec::ExecInput> =
    unsafe { UPSafeCell::new(crate::linux_exec::ExecInput::EMPTY) };

pub(crate) fn execve(args: [usize; 3]) -> Result<(), isize> {
    let mut input = EXEC_INPUT.exclusive_access();
    input.capture(args, disk::load_user_bytes)?;
    input.with_vectors(|path, argv, envp| {
        // SAFETY: run_case finished copying the caller's ELF into user pages
        // before scheduling it. Only one synchronous exec can now use ELF.
        let buffer = unsafe { &mut *addr_of_mut!(ELF) };
        let size = disk::read_exec(path, buffer)?;
        let (image, sp, entry) =
            crate::mm::MemorySet::from_linux_exec(&buffer[..size], path, argv, envp)?;
        let task = current_task().expect("running disk process");
        task.replace_image(image, sp, entry);
        disk::close_on_exec();
        Ok(())
    })
}

struct Run {
    // This boot-stack supervisor creates each disk process and owns it until reap.
    pid: PidHandle,
    child: Option<Arc<TaskControlBlock>>,
    descendants: Vec<Arc<TaskControlBlock>>,
    outcome: Option<Outcome>,
    deadline_ms: usize,
    first_enosys: Option<usize>,
}

lazy_static! {
    // SAFETY: the boot stack and this hart's trap handler take short, disjoint borrows.
    static ref RUN: UPSafeCell<Run> = unsafe { UPSafeCell::new(Run {
        pid: pid_alloc(),
        child: None,
        descendants: Vec::new(),
        outcome: None,
        deadline_ms: 0,
        first_enosys: None,
    }) };
}

pub(crate) fn run() -> ! {
    println!("[rv-suite] supervisor pid={}", RUN.exclusive_access().pid.0);
    trap::init();
    trap::enable_timer_interrupt();
    timer::set_next_trigger();
    crate::loader::list_apps();
    sbi::shutdown(suite::run(run_case))
}

fn run_case(case: &Case) -> Outcome {
    if case.bytes > suite::MAX_ELF_BYTES {
        return Outcome::Load("ELF exceeds suite input limit");
    }
    // SAFETY: only called on the boot stack. The task receives copied user pages.
    let buffer = &mut unsafe { &mut *addr_of_mut!(ELF) }[..case.bytes];
    let length = match disk::read_file(case.path, buffer) {
        Ok(length) => length,
        Err(error) => {
            println!("[c-suite] disk error {}", error);
            return Outcome::Load("disk read");
        }
    };
    let elf = match suite::verify(case, &buffer[..length]) {
        Ok(elf) => elf,
        Err(error) => return error,
    };
    let task = match TaskControlBlock::new_linux_static(elf, case.path, case.args) {
        Ok(task) => task,
        Err(error) => return Outcome::Load(error),
    };
    if disk::set_cwd(case.cwd).is_err() {
        return Outcome::Load("cannot open case cwd");
    }
    let task = Arc::new(task);
    {
        let mut state = RUN.exclusive_access();
        assert!(state.child.replace(Arc::clone(&task)).is_none());
        println!(
            "[rv-suite] spawn pid={} ppid={} path={}",
            task.getpid(),
            state.pid.0,
            case.path
        );
        state.deadline_ms = timer::get_time_ms().saturating_add(CASE_TIMEOUT_MS);
        state.first_enosys = None;
    }
    add_task(task);
    loop {
        let ran = processor::run_next();
        let mut state = RUN.exclusive_access();
        if !ran && state.outcome.is_none() {
            // Only blocked processes remain, and no child can wake its parent.
            state.outcome = Some(Outcome::Fault);
        }
        if let Some(outcome) = state.outcome.take() {
            let task = state.child.take().expect("supervised child");
            let remaining = core::mem::take(&mut state.descendants);
            if let Some(id) = state.first_enosys.take() {
                println!("[c-suite] first enosys {}", id);
            }
            drop(state);
            // This profile owns the queue. Abandon any remaining children from
            // this case here, where none of their kernel stacks are executing.
            while super::fetch_task().is_some() {}
            for process in &remaining {
                if !process.inner_exclusive_access().is_zombie() {
                    disk::exit_files(process.getpid());
                }
            }
            disk::exit_files(task.getpid());
            drop(remaining);
            println!("[rv-suite] reap pid={} {}", task.getpid(), outcome);
            drop(task);
            return outcome;
        }
        // Reap finished orphans on the idle stack; nobody can wait for them.
        state.descendants.retain(|p| {
            let inner = p.inner_exclusive_access();
            !(inner.is_zombie() && inner.parent.is_none())
        });
    }
}

pub(crate) fn parent_pid() -> isize {
    let task = current_task().expect("active suite task");
    if let Some(parent) = &task.inner_exclusive_access().parent {
        return parent.upgrade().map_or(0, |p| p.getpid() as isize);
    }
    let supervisor = RUN.exclusive_access();
    if supervisor
        .child
        .as_ref()
        .is_some_and(|p| Arc::ptr_eq(p, &task))
        || supervisor.descendants.iter().any(|p| Arc::ptr_eq(p, &task))
    {
        supervisor.pid.0 as isize
    } else {
        0
    }
}

pub(crate) fn expired() -> bool {
    timer::get_time_ms() >= RUN.exclusive_access().deadline_ms
}

pub(crate) fn missing_syscall(id: usize) {
    RUN.exclusive_access().first_enosys.get_or_insert(id);
}

pub(crate) fn exit(outcome: Outcome) -> ! {
    let task = take_current_task().expect("active suite task");
    {
        let mut state = RUN.exclusive_access();
        let root = state.child.as_ref().is_some_and(|p| Arc::ptr_eq(p, &task));
        if root || !matches!(outcome, Outcome::Exit(_)) {
            state.outcome = Some(outcome);
        } else if let Outcome::Exit(code) = outcome {
            disk::exit_files(task.getpid());
            process::finish_child(&task, code);
        }
    }
    drop(task);
    let mut unused = TaskContext::zero_init();
    // SAFETY: RUN retains the outgoing stack until __switch returns to the idle stack.
    unsafe { schedule(&mut unused) };
    unreachable!("exited suite task resumed")
}
