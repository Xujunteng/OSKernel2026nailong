//! Source: rCore-Tutorial-v3/ch5@a55bd5598a19cd5878af9bd8211540cff48dd4d1, GPL-3.0.
//! Imported/adapted 2026-11-17; modification details in THIRD_PARTY.md.
//!Implementation of [`TaskControlBlock`]
use super::TaskContext;
use super::pid::try_pid_alloc;
use super::{KernelStack, PidHandle, pid_alloc};
use crate::mm::{KERNEL_SPACE, MemorySet, PhysPageNum, TaskAddressSpace};
use crate::sync::UPSafeCell;
use crate::trap::{TrapContext, trap_handler};
use alloc::sync::{Arc, Weak};
use alloc::vec::Vec;
use core::cell::RefMut;

// RV64 uses the asm-generic MINSIGSTKSZ.
#[cfg(feature = "disk-suite")]
pub(crate) type SignalStack = crate::linux_altstack::AltStack<2048>;

pub struct TaskControlBlock {
    // immutable
    pub pid: Arc<PidHandle>,
    #[cfg(feature = "disk-suite")]
    tgid: Arc<PidHandle>,
    #[cfg(feature = "disk-suite")]
    pub(crate) membership: super::disk_suite::session::Membership,
    #[cfg(feature = "disk-suite")]
    pub(crate) resource_limits: super::disk_suite::rlimit::ProcessLimits,
    // Kept outside inner: a file-backed page fault may already borrow the VM.
    #[cfg(feature = "disk-suite")]
    pub(crate) credentials: UPSafeCell<crate::linux_credentials::Credentials>,
    // mutable
    inner: UPSafeCell<TaskControlBlockInner>,
}

pub struct TaskControlBlockInner {
    // A waitable zombie keeps its PID, exit status and usage, not the stack
    // used to deliver the exit syscall. Only the idle context retires it.
    pub(super) kernel_stack: Option<KernelStack>,
    pub trap_cx_ppn: PhysPageNum,
    #[allow(unused)]
    pub base_size: usize,
    pub task_cx: TaskContext,
    pub task_status: TaskStatus,
    pub memory_set: TaskAddressSpace,
    pub parent: Option<Weak<TaskControlBlock>>,
    #[cfg(feature = "disk-suite")]
    pub(crate) vfork_waiter: Option<Weak<TaskControlBlock>>,
    pub children: Vec<Arc<TaskControlBlock>>,
    pub exit_code: i32,
    /// Last waitable stop/continue transition. Only used on the group leader.
    #[cfg(feature = "disk-suite")]
    pub(crate) job_event: Option<i32>,
    #[cfg(feature = "disk-suite")]
    pub(crate) scheduling: super::disk_suite::sched::Scheduling,
    #[cfg(feature = "disk-suite")]
    pub cpu_times: crate::linux_times::CpuTimes,
    #[cfg(feature = "disk-suite")]
    pub(crate) started_at: u64,
    #[cfg(feature = "disk-suite")]
    pub(crate) comm: [u8; 15],
    /// Shared by the thread group. Only the leader's value is authoritative.
    #[cfg(feature = "disk-suite")]
    pub(crate) dumpable: bool,
    /// User/system ticks from already-exited workers, owned by the group leader.
    #[cfg(feature = "disk-suite")]
    pub(crate) retired_worker_ticks: (u64, u64),
    // Dispatch starts a fresh interval; trap entry/return divide it by privilege.
    #[cfg(feature = "disk-suite")]
    pub cpu_interval_start: u64,
    #[cfg(feature = "disk-suite")]
    pub clear_child_tid: usize,
    #[cfg(feature = "disk-suite")]
    pub(crate) robust_head: usize,
    #[cfg(feature = "disk-suite")]
    pub(crate) futex_woken: Option<u8>,
    /// Keep the identity selected by a sleeping wait4 alive even if its last member leaves.
    #[cfg(feature = "disk-suite")]
    pub(crate) wait_group: Option<Arc<PidHandle>>,
    #[cfg(feature = "disk-suite")]
    pub(crate) signals: super::disk_suite::signals::ThreadSignals,
    #[cfg(feature = "disk-suite")]
    pub(crate) altstack: SignalStack,
}

impl TaskControlBlockInner {
    #[cfg(feature = "disk-suite")]
    pub(crate) fn cpu_times_with_retired_workers(&self) -> crate::linux_times::CpuTimes {
        let mut result = self.cpu_times;
        result.add_user(self.retired_worker_ticks.0);
        result.add_system(self.retired_worker_ticks.1);
        result
    }

    #[cfg(feature = "disk-suite")]
    pub(crate) fn charge_kernel_until(&mut self, now: u64) {
        self.cpu_times
            .add_system(now.wrapping_sub(self.cpu_interval_start));
        self.cpu_interval_start = now;
    }

    #[cfg(feature = "disk-suite")]
    pub(crate) fn charge_user_until(&mut self, now: u64) {
        let inline = core::mem::take(&mut self.get_trap_cx().system_ticks);
        self.cpu_times
            .finish_user(&mut self.cpu_interval_start, now, inline as u64);
    }

    /*
    pub fn get_task_cx_ptr2(&self) -> *const usize {
        &self.task_cx_ptr as *const usize
    }
    */
    pub fn get_trap_cx(&self) -> &'static mut TrapContext {
        self.trap_cx_ppn.get_mut()
    }
    pub fn get_user_token(&self) -> usize {
        self.memory_set.token()
    }
    pub fn is_zombie(&self) -> bool {
        self.task_status == TaskStatus::Zombie
    }
}

impl TaskControlBlock {
    pub fn inner_exclusive_access(&self) -> RefMut<'_, TaskControlBlockInner> {
        self.inner.exclusive_access()
    }
    pub fn new(elf_data: &[u8]) -> Self {
        // memory_set with elf program headers/trampoline/trap context/user stack
        let (memory_set, user_sp, entry_point) = MemorySet::from_elf(elf_data);
        Self::from_address_space(memory_set, user_sp, entry_point)
    }

    #[cfg(feature = "disk-firstcase")]
    pub(crate) fn new_linux_elf<#[cfg(feature = "disk-suite")] 'a>(
        elf_data: &[u8],
        argv0: &str,
        args: &[&str],
        #[cfg(feature = "disk-suite")] read_interpreter: impl FnOnce(&str) -> Result<&'a [u8], isize>,
    ) -> Result<Self, &'static str> {
        let (memory_set, user_sp, entry_point) = MemorySet::from_linux_elf(
            elf_data,
            argv0,
            args,
            #[cfg(feature = "disk-suite")]
            read_interpreter,
        )?;
        println!(
            "[firstcase] entry={:#x} sp={:#x} argc={} argv0={}",
            entry_point,
            user_sp,
            args.len() + 1,
            argv0
        );
        Ok(Self::from_address_space(memory_set, user_sp, entry_point))
    }

    fn from_address_space(memory_set: MemorySet, user_sp: usize, entry_point: usize) -> Self {
        let memory_set = TaskAddressSpace::new(memory_set);
        let trap_cx_ppn = memory_set.trap_ppn();
        // alloc a pid and a kernel stack in kernel space
        let pid_handle = Arc::new(pid_alloc());
        let kernel_stack = KernelStack::new(&pid_handle);
        let kernel_stack_top = kernel_stack.get_top();
        // push a task context which goes to trap_return to the top of kernel stack
        let task_control_block = Self {
            #[cfg(feature = "disk-suite")]
            tgid: Arc::clone(&pid_handle),
            #[cfg(feature = "disk-suite")]
            membership: super::disk_suite::session::Membership::initial(),
            #[cfg(feature = "disk-suite")]
            resource_limits: Default::default(),
            #[cfg(feature = "disk-suite")]
            // SAFETY: only the single active hart accesses a task’s credentials.
            credentials: unsafe { UPSafeCell::new(crate::linux_credentials::Credentials::ROOT) },
            pid: pid_handle,
            inner: unsafe {
                UPSafeCell::new(TaskControlBlockInner {
                    kernel_stack: Some(kernel_stack),
                    trap_cx_ppn,
                    base_size: user_sp,
                    task_cx: TaskContext::goto_trap_return(kernel_stack_top),
                    task_status: TaskStatus::Ready,
                    memory_set,
                    parent: None,
                    children: Vec::new(),
                    exit_code: 0,
                    #[cfg(feature = "disk-suite")]
                    vfork_waiter: None,
                    #[cfg(feature = "disk-suite")]
                    job_event: None,
                    #[cfg(feature = "disk-suite")]
                    scheduling: Default::default(),
                    #[cfg(feature = "disk-suite")]
                    comm: [0; 15],
                    #[cfg(feature = "disk-suite")]
                    dumpable: true,
                    #[cfg(feature = "disk-suite")]
                    cpu_times: crate::linux_times::CpuTimes::ZERO,
                    #[cfg(feature = "disk-suite")]
                    retired_worker_ticks: (0, 0),
                    #[cfg(feature = "disk-suite")]
                    cpu_interval_start: 0,
                    #[cfg(feature = "disk-suite")]
                    started_at: crate::timer::get_time() as u64,
                    #[cfg(feature = "disk-suite")]
                    clear_child_tid: 0,
                    #[cfg(feature = "disk-suite")]
                    robust_head: 0,
                    #[cfg(feature = "disk-suite")]
                    futex_woken: None,
                    #[cfg(feature = "disk-suite")]
                    wait_group: None,
                    #[cfg(feature = "disk-suite")]
                    signals: Default::default(),
                    #[cfg(feature = "disk-suite")]
                    altstack: SignalStack::DISABLED,
                })
            },
        };
        // prepare TrapContext in user space
        let trap_cx = task_control_block.inner_exclusive_access().get_trap_cx();
        *trap_cx = TrapContext::app_init_context(
            entry_point,
            user_sp,
            KERNEL_SPACE.exclusive_access().token(),
            kernel_stack_top,
            linker_symbol_addr!(trap_handler),
        );
        task_control_block
    }
    pub fn exec(&self, elf_data: &[u8]) {
        // memory_set with elf program headers/trampoline/trap context/user stack
        let (memory_set, user_sp, entry_point) = MemorySet::from_elf(elf_data);
        self.replace_image(memory_set, user_sp, entry_point);
    }

    /// Install a fully prepared image into this task; its PID, parent, children
    /// and kernel stack remain owned by the same control block.
    pub(super) fn replace_image(&self, memory_set: MemorySet, user_sp: usize, entry_point: usize) {
        let memory_set = TaskAddressSpace::new(memory_set);
        let trap_cx_ppn = memory_set.trap_ppn();

        // **** access inner exclusively
        let mut inner = self.inner_exclusive_access();
        #[cfg(feature = "disk-suite")]
        {
            inner.clear_child_tid = 0;
            inner.signals.exec();
            inner.altstack = SignalStack::DISABLED;
        }
        // substitute memory_set
        inner.memory_set = memory_set;
        super::set_current_user_token(inner.get_user_token());
        // update trap_cx ppn
        inner.trap_cx_ppn = trap_cx_ppn;
        // initialize base_size
        inner.base_size = user_sp;
        // initialize trap_cx
        let trap_cx = inner.get_trap_cx();
        *trap_cx = TrapContext::app_init_context(
            entry_point,
            user_sp,
            KERNEL_SPACE.exclusive_access().token(),
            inner
                .kernel_stack
                .as_ref()
                .expect("live exec stack")
                .get_top(),
            linker_symbol_addr!(trap_handler),
        );
        // **** release inner automatically
    }
    pub fn fork(self: &Arc<Self>) -> Result<Arc<Self>, isize> {
        let mut parent = self.inner_exclusive_access();
        let child_pid = Arc::new(try_pid_alloc()?);
        let child_space = parent.memory_set.fork(child_pid.0)?;
        let child = self.child_task(&parent, child_pid, child_space, false);
        parent.children.push(Arc::clone(&child));
        Ok(child)
    }

    #[cfg(feature = "disk-suite")]
    pub(crate) fn tgid(&self) -> usize {
        self.tgid.0
    }

    // 共享虚拟内存仍需要新的任务身份和独立的寄存器现场。
    // 线程关系由 thread 参数决定，不能由两者持有同一地址空间推断。
    #[cfg(feature = "disk-suite")]
    pub(crate) fn clone_vm(self: &Arc<Self>, thread: bool) -> Result<Arc<Self>, isize> {
        let mut parent = self.inner_exclusive_access();
        let pid = Arc::new(try_pid_alloc()?);
        let space = parent.memory_set.share_for_thread(pid.mapping_slot())?;
        let child = self.child_task(&parent, pid, space, thread);
        if !thread {
            parent.children.push(Arc::clone(&child));
        }
        Ok(child)
    }

    fn child_task(
        self: &Arc<Self>,
        parent: &TaskControlBlockInner,
        pid: Arc<PidHandle>,
        memory_set: TaskAddressSpace,
        thread: bool,
    ) -> Arc<Self> {
        let trap_cx_ppn = memory_set.trap_ppn();
        let kernel_stack = KernelStack::new(&pid);
        let top = kernel_stack.get_top();
        // fork by a worker copies its own registers, even though the new
        // process resumes through the normal, fixed TRAP_CONTEXT address.
        *trap_cx_ppn.get_mut::<TrapContext>() = TrapContext {
            kernel_sp: top,
            ..*parent.get_trap_cx()
        };
        Arc::new(Self {
            #[cfg(feature = "disk-suite")]
            tgid: Arc::clone(if thread { &self.tgid } else { &pid }),
            #[cfg(feature = "disk-suite")]
            membership: self.membership.child(thread),
            #[cfg(feature = "disk-suite")]
            resource_limits: self.resource_limits.child(thread),
            #[cfg(feature = "disk-suite")]
            // SAFETY: the single guest hart snapshots the calling thread at clone.
            credentials: unsafe { UPSafeCell::new(*self.credentials.exclusive_access()) },
            pid,
            // SAFETY: tasks and their registers are accessed on a single hart.
            inner: unsafe {
                UPSafeCell::new(TaskControlBlockInner {
                    kernel_stack: Some(kernel_stack),
                    trap_cx_ppn,
                    base_size: parent.base_size,
                    task_cx: TaskContext::goto_trap_return(top),
                    task_status: TaskStatus::Ready,
                    memory_set,
                    parent: (!thread).then(|| Arc::downgrade(self)),
                    children: Vec::new(),
                    exit_code: 0,
                    #[cfg(feature = "disk-suite")]
                    vfork_waiter: None,
                    #[cfg(feature = "disk-suite")]
                    job_event: None,
                    #[cfg(feature = "disk-suite")]
                    scheduling: parent.scheduling.child(),
                    #[cfg(feature = "disk-suite")]
                    comm: parent.comm,
                    #[cfg(feature = "disk-suite")]
                    dumpable: parent.dumpable,
                    #[cfg(feature = "disk-suite")]
                    cpu_times: crate::linux_times::CpuTimes::ZERO,
                    #[cfg(feature = "disk-suite")]
                    retired_worker_ticks: (0, 0),
                    #[cfg(feature = "disk-suite")]
                    cpu_interval_start: 0,
                    #[cfg(feature = "disk-suite")]
                    started_at: crate::timer::get_time() as u64,
                    #[cfg(feature = "disk-suite")]
                    clear_child_tid: 0,
                    #[cfg(feature = "disk-suite")]
                    robust_head: 0,
                    #[cfg(feature = "disk-suite")]
                    futex_woken: None,
                    #[cfg(feature = "disk-suite")]
                    wait_group: None,
                    #[cfg(feature = "disk-suite")]
                    signals: parent.signals.child(thread),
                    #[cfg(feature = "disk-suite")]
                    altstack: if thread {
                        SignalStack::DISABLED
                    } else {
                        parent.altstack
                    },
                })
            },
        })
    }

    pub fn getpid(&self) -> usize {
        self.pid.0
    }
}

#[derive(PartialEq)]
pub enum TaskStatus {
    /// Awaiting a timer deadline.
    Sleeping,
    /// Awaiting an event on a scheduler wait queue.
    Blocked,
    Ready,
    Running,
    #[cfg(feature = "disk-suite")]
    WaitingForChild,
    #[cfg(feature = "disk-suite")]
    WaitingForVfork(usize),
    #[cfg(feature = "disk-suite")]
    WaitingForSignal(u64),
    #[cfg(feature = "disk-suite")]
    WaitingForVector(alloc::vec::Vec<crate::mm::FutexKey>),
    #[cfg(feature = "disk-suite")]
    WaitingForFutex {
        key: crate::mm::FutexKey,
        mask: u32,
    },
    #[cfg(feature = "disk-suite")]
    ExitedThread,
    Zombie,
}
