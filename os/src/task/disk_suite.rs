// SPDX-License-Identifier: GPL-3.0-only
//! Run one Linux disk process at a time and reap it on the idle stack.
use super::{TaskContext, TaskControlBlock, add_task, processor, schedule, take_current_task};
use crate::suite::{self, Case, Outcome};
use crate::sync::UPSafeCell;
use crate::{disk, sbi, timer, trap};
use alloc::sync::Arc;
use core::ptr::addr_of_mut;
use lazy_static::lazy_static;

const CASE_TIMEOUT_MS: usize = 3_000;
static mut ELF: [u8; suite::MAX_ELF_BYTES] = [0; suite::MAX_ELF_BYTES];

#[derive(Default)]
struct Run {
    retired: Option<(Arc<TaskControlBlock>, Outcome)>,
    deadline_ms: usize,
    first_enosys: Option<usize>,
}

lazy_static! {
    // SAFETY: the boot stack and this hart's trap handler take short, disjoint borrows.
    static ref RUN: UPSafeCell<Run> = unsafe { UPSafeCell::new(Run::default()) };
}

pub(crate) fn run() -> ! {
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
    {
        let mut state = RUN.exclusive_access();
        state.deadline_ms = timer::get_time_ms().saturating_add(CASE_TIMEOUT_MS);
        state.first_enosys = None;
    }
    if disk::start_case(case.cwd, case.workspace).is_err() {
        return Outcome::Load("cannot open case cwd");
    }
    add_task(Arc::new(task));
    loop {
        assert!(processor::run_next(), "suite lost its runnable task");
        let mut state = RUN.exclusive_access();
        if let Some((task, outcome)) = state.retired.take() {
            if let Some(id) = state.first_enosys.take() {
                println!("[c-suite] first enosys {}", id);
            }
            drop(state);
            // Kernel stack and address space can be released only on the idle stack.
            drop(task);
            return outcome;
        }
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
    assert!(
        RUN.exclusive_access()
            .retired
            .replace((task, outcome))
            .is_none()
    );
    let mut unused = TaskContext::zero_init();
    // SAFETY: RUN retains the outgoing stack until __switch returns to the idle stack.
    unsafe { schedule(&mut unused) };
    unreachable!("exited suite task resumed")
}
