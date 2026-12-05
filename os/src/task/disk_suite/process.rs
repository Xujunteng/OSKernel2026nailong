// SPDX-License-Identifier: GPL-3.0-only
//! Fork-style Linux processes for the isolated RV suite.
use super::{RUN, TaskControlBlock, add_task, current_task, disk, schedule, take_current_task};
use crate::mm::{UserAccess, copy_to_user, translated_byte_buffer};
use crate::task::{TaskContext, TaskStatus};
use alloc::sync::Arc;

use super::child_signal::SIGCHLD;
const CLONE_SETTLS: usize = 0x0008_0000;
const CLONE_PARENT_SETTID: usize = 0x0010_0000;
const CLONE_CHILD_CLEARTID: usize = 0x0020_0000;
const CLONE_CHILD_SETTID: usize = 0x0100_0000;
const CLONE_VM: usize = 0x100;
const CLONE_FS: usize = 0x200;
const CLONE_FILES: usize = 0x400;
const CLONE_SIGHAND: usize = 0x800;
const CLONE_THREAD: usize = 0x1_0000;
const CLONE_SYSVSEM: usize = 0x4_0000;
const CLONE_DETACHED: usize = 0x40_0000; // obsolete, ignored by Linux
const THREAD_SHARING: usize = CLONE_VM | CLONE_FS | CLONE_FILES | CLONE_SIGHAND | CLONE_THREAD;
// Fork duplicates an address space and fd table; threads share both. Keep the
// existing budget for child processes and separately cap all resident tasks
// (including the case root) to a 4 MiB budget for 64 KiB kernel stacks.
const MAX_CHILD_PROCESSES: usize = 8;
const MAX_CASE_TASKS: usize = (4 * 1024 * 1024) / crate::config::KERNEL_STACK_SIZE;

pub(crate) fn clone_process(args: [usize; 6]) -> isize {
    let [flags, stack, parent_tid, tls, child_tid, _] = args;
    let supported = CLONE_SETTLS | CLONE_PARENT_SETTID | CLONE_CHILD_CLEARTID | CLONE_CHILD_SETTID;
    let thread = flags & THREAD_SHARING == THREAD_SHARING
        && flags & !(THREAD_SHARING | CLONE_SYSVSEM | CLONE_DETACHED | supported) == 0;
    let fork = flags & 0xff == SIGCHLD && flags & !(0xff | supported) == 0;
    if !thread && !fork {
        super::missing_syscall(220);
        return -38;
    }
    {
        let run = RUN.exclusive_access();
        if 1 + run.descendants.len() >= MAX_CASE_TASKS {
            return -11; // EAGAIN
        }
        if fork {
            let processes = run.descendants.iter().filter(|t| t.getpid() == t.tgid());
            if processes.count() >= MAX_CHILD_PROCESSES {
                return -11;
            }
        }
    }
    if thread && stack == 0 {
        return -22;
    }
    let parent = current_task().expect("clone from a suite task");
    let token = parent.inner_exclusive_access().get_user_token();
    let writable = |addr, len| {
        translated_byte_buffer(token, addr as *const u8, len, UserAccess::Write).is_some()
    };
    if (flags & CLONE_PARENT_SETTID != 0 && !writable(parent_tid, 4))
        || (flags & CLONE_CHILD_SETTID != 0 && !writable(child_tid, 4))
        || (stack != 0 && !writable(stack - 1, 1))
    {
        return -14;
    }
    let child = if thread {
        match parent.clone_thread() {
            Ok(task) => task,
            Err(e) => return e,
        }
    } else {
        if !parent
            .inner_exclusive_access()
            .memory_set
            .can_clone_eagerly()
        {
            return -12;
        }
        match parent.fork() {
            Ok(task) => task,
            Err(error) => return error,
        }
    };
    let pid = child.getpid();
    let undo_fork = || {
        parent
            .inner_exclusive_access()
            .children
            .retain(|p| !Arc::ptr_eq(p, &child))
    };
    if !thread && let Err(error) = disk::fork_files(parent.tgid(), pid) {
        undo_fork();
        return error;
    }
    let tid = (pid as i32).to_ne_bytes();
    let child_tid_written = {
        let mut inner = child.inner_exclusive_access();
        let cx = inner.get_trap_cx();
        cx.x[10] = 0;
        if stack != 0 {
            cx.x[2] = stack;
        }
        if flags & CLONE_SETTLS != 0 {
            cx.x[4] = tls;
        }
        if flags & CLONE_CHILD_CLEARTID != 0 {
            inner.clear_child_tid = child_tid;
        }
        flags & CLONE_CHILD_SETTID == 0
            || copy_to_user(inner.get_user_token(), child_tid as *mut u8, &tid).is_some()
    };
    if !child_tid_written
        || (flags & CLONE_PARENT_SETTID != 0
            && copy_to_user(token, parent_tid as *mut u8, &tid).is_none())
    {
        if !thread {
            disk::exit_files(pid);
            undo_fork();
        }
        return -14;
    }
    if !thread && parent.tgid() != parent.getpid() {
        // wait4 and SIGCHLD belong to the creating process, even if a worker forked.
        let leader = RUN.exclusive_access().leader(parent.tgid());
        undo_fork();
        child.inner_exclusive_access().parent = Some(Arc::downgrade(&leader));
        leader
            .inner_exclusive_access()
            .children
            .push(Arc::clone(&child));
    }
    RUN.exclusive_access().descendants.push(Arc::clone(&child));
    add_task(child);
    pid as isize
}

pub(super) fn finish_child(run: &super::Run, task: &Arc<TaskControlBlock>, code: i32) {
    let mut inner = task.inner_exclusive_access();
    super::itimer::cancel(task.tgid());
    inner.task_status = TaskStatus::Zombie;
    inner.exit_code = code;
    // wait4 needs the exit status only. Release this child's file-page pins
    // and address space now, even if its parent waits much later.
    inner.memory_set.recycle_data_pages();
    for orphan in inner.children.drain(..) {
        orphan.inner_exclusive_access().parent = None;
    }
    let parent = inner.parent.as_ref().and_then(|p| p.upgrade());
    let usage = inner.cpu_times_with_retired_workers();
    drop(inner);
    if let Some(parent) = parent {
        let parent_pid = parent.tgid();
        let mut waiting = parent.inner_exclusive_access();
        if super::signals::auto_reap(&waiting) {
            waiting.children.retain(|p| !Arc::ptr_eq(p, task));
            task.inner_exclusive_access().parent = None;
        }
        let signal_waiter = super::signals::queue_child(&mut waiting, task.getpid(), code, usage);
        drop(waiting);
        if signal_waiter {
            crate::task::manager::interrupt_for_signal(parent);
        }
        for waiter in run.tasks().filter(|p| p.tgid() == parent_pid) {
            let mut inner = waiter.inner_exclusive_access();
            if inner.task_status == TaskStatus::WaitingForChild {
                inner.task_status = TaskStatus::Ready;
                drop(inner);
                add_task(Arc::clone(waiter));
            }
        }
    }
}

pub(crate) fn wait4(args: [usize; 6]) -> isize {
    let [selector, status, options, usage, _, _] = args;
    let selector = selector as i32;
    let options = options as u32;
    if options & (3 << 30) == 1 << 31 {
        return -10;
    }
    // Linux resolves pid=0 at syscall entry. Pin the selected group in the TCB,
    // not on a parked kernel stack, which may be abandoned at the suite deadline.
    let group = if selector == 0 || selector < -1 {
        let parent = super::current_leader();
        let wanted = if selector == 0 {
            parent.membership.pgid()
        } else {
            selector.unsigned_abs() as usize
        };
        let inner = parent.inner_exclusive_access();
        let Some(child) = inner
            .children
            .iter()
            .find(|child| child.membership.pgid() == wanted)
        else {
            return -10;
        };
        let handle = child.membership.group_handle();
        drop(inner);
        current_task().unwrap().inner_exclusive_access().wait_group = Some(handle);
        Some(wanted)
    } else {
        None
    };
    let result = wait_selected(selector, group, status, options, usage);
    if group.is_some() {
        current_task().unwrap().inner_exclusive_access().wait_group = None;
    }
    result
}

fn wait_selected(
    selector: i32,
    group: Option<usize>,
    status: usize,
    options: u32,
    usage: usize,
) -> isize {
    loop {
        {
            let parent = super::current_leader();
            let mut inner = parent.inner_exclusive_access();
            let matches = |p: &Arc<TaskControlBlock>| match group {
                Some(pgid) => p.membership.pgid() == pgid,
                None => selector == -1 || p.getpid() == selector as usize,
            };
            if !inner.children.iter().any(matches) {
                return -10;
            }
            if let Some(index) = inner
                .children
                .iter()
                .position(|p| matches(p) && p.inner_exclusive_access().is_zombie())
            {
                if usage != 0 {
                    // wait4 rusage has a separate ABI from times(2).
                    return -95;
                }
                let child = &inner.children[index];
                let code = child.inner_exclusive_access().exit_code;
                let encoded = if code < 0 { -code } else { (code & 0xff) << 8 };
                if status != 0
                    && copy_to_user(
                        inner.get_user_token(),
                        status as *mut u8,
                        &encoded.to_ne_bytes(),
                    )
                    .is_none()
                {
                    return -14;
                }
                let pid = child.getpid();
                RUN.exclusive_access()
                    .descendants
                    .retain(|p| !Arc::ptr_eq(p, child));
                let child = inner.children.remove(index);
                inner.cpu_times.reap(
                    child
                        .inner_exclusive_access()
                        .cpu_times_with_retired_workers(),
                );
                return pid as isize;
            }
            if options & 1 != 0 {
                return 0;
            }
        }
        if super::signals::current_has_deliverable() {
            return super::signals::ERESTARTSYS;
        }
        // Do not retain an Arc or a borrow across this switch. A timeout can
        // cancel the whole case, including parked stacks that never resume.
        let parent = take_current_task().expect("park current parent");
        let mut inner = parent.inner_exclusive_access();
        inner.task_status = TaskStatus::WaitingForChild;
        let context: *mut TaskContext = &mut inner.task_cx;
        drop(inner);
        drop(parent);
        // SAFETY: the runner owns the process and its kernel stack until reap.
        unsafe { schedule(context) };
    }
}
