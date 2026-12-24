// SPDX-License-Identifier: GPL-3.0-only
//! Fork-style Linux processes and threads for the isolated RV suite.
use super::{RUN, TaskControlBlock, add_task, current_task, disk};
use crate::mm::{UserAccess, copy_to_user, translated_byte_buffer};
use crate::task::TaskStatus;
use alloc::sync::Arc;

use super::child_signal::SIGCHLD;
const CLONE_SETTLS: usize = 0x0008_0000;
const CLONE_PARENT_SETTID: usize = 0x0010_0000;
const CLONE_CHILD_CLEARTID: usize = 0x0020_0000;
const CLONE_CHILD_SETTID: usize = 0x0100_0000;
const CLONE_VFORK: usize = 0x4000;
const CLONE_VM: usize = 0x100;
const CLONE_FS: usize = 0x200;
const CLONE_FILES: usize = 0x400;
const CLONE_SIGHAND: usize = 0x800;
const CLONE_PARENT: usize = 0x8000;
const CLONE_THREAD: usize = 0x1_0000;
const CLONE_SYSVSEM: usize = 0x4_0000;
const CLONE_DETACHED: usize = 0x40_0000; // obsolete, ignored by Linux
const THREAD_SHARING: usize = CLONE_VM | CLONE_SIGHAND | CLONE_THREAD;
// The per-case limit accounts for kernel stacks and one possible file table
// per task. Frame availability can still reject a fork on smaller guests.
pub(super) const MAX_CASE_TASKS: usize = (32 * 1024 * 1024) / crate::config::KERNEL_STACK_SIZE;
const _: () = assert!(MAX_CASE_TASKS <= disk::MAX_FILE_TABLES);

pub(crate) fn clone_process(id: usize, args: [usize; 6]) -> isize {
    let (args, into) = if id == 435 {
        match crate::linux_process_abi::decode_clone3(args, disk::load_user_bytes, |addr, len| {
            translated_byte_buffer(
                crate::task::current_user_token(),
                addr as *const u8,
                len,
                UserAccess::Write,
            )
            .is_some()
        }) {
            Ok(decoded) => decoded,
            Err(e) => return e,
        }
    } else {
        (args, None)
    };
    let [flags, stack, parent_tid, tls, child_tid, _] = args;
    // Descriptor sharing is independent of VM and thread-group membership.
    let supported = CLONE_FILES
        | CLONE_SETTLS
        | CLONE_PARENT_SETTID
        | CLONE_CHILD_CLEARTID
        | CLONE_CHILD_SETTID;
    // 共享虚拟内存并不一定属于同一线程组。先检查整组标志，文件表是否共享另行判断。
    let thread = flags & THREAD_SHARING == THREAD_SHARING
        && matches!(flags & 0xff, 0 | SIGCHLD)
        && flags & !(THREAD_SHARING | CLONE_FS | CLONE_SYSVSEM | CLONE_DETACHED | supported | 0xff)
            == 0;
    const CLONE_NEWNS: usize = 0x0002_0000;
    const CLONE_NEWNET: usize = 0x4000_0000;
    const CLONE_NEWCGROUP: usize = 0x0200_0000;
    let new_mnt = flags & CLONE_NEWNS != 0;
    let process_opts = supported | CLONE_PARENT | CLONE_NEWNET | CLONE_NEWCGROUP | CLONE_NEWNS;
    let fork = flags & !process_opts == SIGCHLD || (new_mnt && flags & !process_opts == 0);
    let vfork = flags == (CLONE_VM | CLONE_VFORK | SIGCHLD);
    let shared = flags & !(process_opts | CLONE_FS | CLONE_SIGHAND) == (SIGCHLD | CLONE_VM);
    if (flags & CLONE_SIGHAND != 0 && flags & CLONE_VM == 0) || (new_mnt && flags & CLONE_FS != 0) {
        return -22;
    }
    if !thread && !fork && !vfork && !shared {
        super::missing_syscall(220);
        return -38;
    }
    {
        let run = RUN.exclusive_access();
        if 1 + run.descendants.len() >= MAX_CASE_TASKS {
            return -11; // EAGAIN
        }
    }
    if thread && stack == 0 {
        return -22;
    }
    let parent = current_task().expect("clone from a suite task");
    if flags & (CLONE_NEWNET | CLONE_NEWCGROUP | CLONE_NEWNS) != 0
        && !parent
            .credentials
            .exclusive_access()
            .capable(crate::linux_credentials::CAP_SYS_ADMIN)
    {
        return -1;
    }
    let counted = crate::linux_rlimit::counted_uid(&parent.credentials.exclusive_access());
    if let Some(uid) = counted {
        let limit = parent.resource_limits.nproc_soft();
        // Include workers and waitable zombies, until exit/reap removes them.
        if limit < MAX_CASE_TASKS
            && RUN
                .exclusive_access()
                .tasks()
                .filter(|t| t.credentials.exclusive_access().uid.real == uid)
                .count()
                >= limit
        {
            return -11;
        }
    }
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
    let child = if thread || vfork || shared {
        match parent.clone_vm(thread) {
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
    // A supervised shell job owns its mounts for the lifetime of the job,
    // including any surviving descendants. Keep explicit FS sharing intact.
    #[cfg(feature = "ltp-job-groups")]
    let new_mnt =
        new_mnt || (!thread && flags & CLONE_FS == 0 && super::itimer::starts_job(parent.tgid()));
    if let Err(error) = disk::clone_files(
        parent.tgid(),
        parent.getpid(),
        pid,
        thread,
        flags & CLONE_FILES != 0,
        flags & CLONE_FS != 0,
        (
            flags & CLONE_NEWNET != 0,
            flags & CLONE_NEWCGROUP != 0,
            new_mnt,
            into,
        ),
    ) {
        if !thread {
            undo_fork();
        }
        return error;
    }
    if shared {
        let mut inner = child.inner_exclusive_access();
        inner.altstack = crate::linux_altstack::AltStack::DISABLED;
        if flags & CLONE_SIGHAND != 0 {
            inner
                .signals
                .share_handlers(&parent.inner_exclusive_access().signals);
        }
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
        if thread {
            disk::exit_thread_files(pid);
        } else {
            disk::exit_files(pid);
            undo_fork();
        }
        return -14;
    }
    if !thread && (parent.tgid() != parent.getpid() || flags & CLONE_PARENT != 0) {
        // Move wait4 and SIGCHLD ownership together, only after all fallible
        // work. The creator still supplies credentials, limits and job budget.
        let leader = RUN.exclusive_access().leader(parent.tgid());
        undo_fork();
        child.inner_exclusive_access().dumpable = leader.inner_exclusive_access().dumpable;
        let owner = if flags & CLONE_PARENT != 0 {
            // None denotes the suite supervisor, which auto-reaps its orphans.
            leader
                .inner_exclusive_access()
                .parent
                .as_ref()
                .and_then(|p| p.upgrade())
        } else {
            Some(leader)
        };
        child.inner_exclusive_access().parent = owner.as_ref().map(Arc::downgrade);
        if let Some(owner) = owner {
            owner
                .inner_exclusive_access()
                .children
                .push(Arc::clone(&child));
        }
    }
    #[cfg(feature = "ltp-target-timeout")]
    if !thread {
        super::itimer::fork_target(parent.tgid(), &child);
    }
    RUN.exclusive_access().descendants.push(Arc::clone(&child));
    if vfork {
        child.inner_exclusive_access().vfork_waiter = Some(Arc::downgrade(&parent));
    }
    add_task(child);
    if vfork {
        drop(parent);
        // No interrupts can dispatch the child between enqueue and park.
        // The case supervisor owns the stack even if a timeout cancels it.
        let caller = super::take_current_task().expect("vfork caller");
        let mut inner = caller.inner_exclusive_access();
        inner.task_status = TaskStatus::WaitingForVfork(pid);
        let context: *mut super::TaskContext = &mut inner.task_cx;
        drop(inner);
        drop(caller);
        // SAFETY: no references to the suspended task cross this switch.
        unsafe { super::schedule(context) };
    }
    pid as isize
}

/// A failed exec keeps the parent parked. Only detaching the shared
/// address space releases the calling thread (possibly a nonleader).
pub(super) fn release_vfork(child: &TaskControlBlock) {
    let Some(waiter) = child.inner_exclusive_access().vfork_waiter.take() else {
        return;
    };
    if let Some(task) = waiter.upgrade() {
        let mut inner = task.inner_exclusive_access();
        if inner.task_status == TaskStatus::WaitingForVfork(child.getpid()) {
            inner.task_status = TaskStatus::Ready;
            drop(inner);
            add_task(task);
        }
    }
}

pub(super) fn finish_child(run: &super::Run, task: &Arc<TaskControlBlock>, code: i32) {
    let mut inner = task.inner_exclusive_access();
    super::itimer::cancel(task.tgid());
    inner.task_status = TaskStatus::Zombie;
    inner.exit_code = code;
    inner.job_event = None;
    // The wait calls only need exit status and usage. Release the child's file-page pins
    // and address space now, even if its parent waits much later.
    inner.memory_set.recycle_data_pages();
    // A delayed wait only needs the leader's status and usage. Release
    // the child vector capacity and any no-longer-consumable queue storage.
    inner.signals.on_group_exit();
    inner.wait_group = None;
    for orphan in core::mem::take(&mut inner.children) {
        orphan.inner_exclusive_access().parent = None;
    }
    drop(inner);
    release_vfork(task);
    notify_parent(run, task, super::wait::exit_status(code));
}

/// Wake child waiters after publishing the status, independently of whether
/// SIGCHLD is enabled. A job-control event never reaps a living process.
pub(super) fn notify_parent(run: &super::Run, task: &Arc<TaskControlBlock>, status: i32) {
    let child = task.inner_exclusive_access();
    let parent = child.parent.as_ref().and_then(|p| p.upgrade());
    let exited = child.is_zombie();
    drop(child);
    let Some(parent) = parent else { return };
    let parent_pid = parent.tgid();
    let mut waiting = parent.inner_exclusive_access();
    if exited && super::signals::auto_reap(&waiting) {
        waiting.children.retain(|p| !Arc::ptr_eq(p, task));
        task.inner_exclusive_access().parent = None;
    }
    let notify = exited || super::signals::notify_job_signal(&waiting);
    drop(waiting);
    if notify {
        let usage = super::usage::process_usage(run, task).0;
        super::signals::queue_child(run, parent_pid, task.getpid(), status, usage);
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
