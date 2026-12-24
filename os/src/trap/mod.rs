//! Source: rCore-Tutorial-v3/ch5@a55bd5598a19cd5878af9bd8211540cff48dd4d1, GPL-3.0.
//! Imported/adapted 2026-11-17; modification details in THIRD_PARTY.md.
//! Trap handling functionality
//!
//! For rCore, we have a single trap entry point, namely `__alltraps`. At
//! initialization in [`init()`], we set the `stvec` CSR to point to it.
//!
//! All traps go through `__alltraps`, which is defined in `trap.S`. The
//! assembly language code does just enough work restore the kernel space
//! context, ensuring that Rust code safely runs, and transfers control to
//! [`trap_handler()`].
//!
//! It then calls different functionality based on what exactly the exception
//! was. For example, timer interrupts trigger task preemption, and syscalls go
//! to [`syscall()`].
mod context;
#[cfg(feature = "disk-suite")]
mod resident;
#[cfg(feature = "disk-suite")]
pub(crate) use resident::{leave as leave_resident, translations_changed};

use crate::config::TRAMPOLINE;
#[cfg(not(feature = "disk-suite"))]
use crate::syscall::syscall;
#[cfg(not(feature = "disk-suite"))]
use crate::task::exit_current_and_run_next;
#[cfg(not(feature = "disk-suite"))]
use crate::task::suspend_current_and_run_next;
use crate::task::wake_sleepers;
use crate::task::{current_task, current_trap_cx};
use core::arch::{asm, global_asm};
use riscv::interrupt::{Exception, Interrupt, Trap};
use riscv::register::{mtvec::TrapMode, scause, sie, stval, stvec};

// Resident handler ABI. Only completed ecalls replace a0 and advance sepc.
const COPYOUT_EXEC: usize = 2;
const RETRY_STORE: usize = 3;
global_asm!(
    include_str!("trap.S"),
    disk_fp = const cfg!(feature = "disk-suite") as usize,
    copyout_exec = const COPYOUT_EXEC,
    retry_store = const RETRY_STORE,
);
/// initialize CSR `stvec` as the entry of `__alltraps`
pub fn init() {
    set_kernel_trap_entry();
}

fn set_kernel_trap_entry() {
    unsafe {
        stvec::write(stvec::Stvec::new(
            linker_symbol_addr!(trap_from_kernel),
            TrapMode::Direct,
        ));
    }
}

fn set_user_trap_entry() {
    unsafe {
        stvec::write(stvec::Stvec::new(TRAMPOLINE, TrapMode::Direct));
    }
}
/// enable timer interrupt in sie CSR
pub fn enable_timer_interrupt() {
    unsafe {
        sie::set_stimer();
    }
}

#[unsafe(no_mangle)]
/// handle an interrupt, exception, or system call from user space
pub extern "C" fn trap_handler(#[cfg(feature = "disk-suite")] entered: usize) -> ! {
    set_kernel_trap_entry();
    #[cfg(feature = "disk-suite")]
    crate::task::current_task()
        .expect("trap from a running disk task")
        .inner_exclusive_access()
        .charge_user_until(entered as u64);
    let scause = scause::read();
    let stval = stval::read();
    let trap: Trap<Interrupt, Exception> = match scause.cause().try_into() {
        Ok(trap) => trap,
        Err(_) => panic!(
            "Unsupported trap {:?}, stval = {:#x}!",
            scause.cause(),
            stval
        ),
    };
    #[cfg(feature = "disk-suite")]
    if !matches!(trap, Trap::Exception(Exception::UserEnvCall))
        || !matches!(current_trap_cx().x[17],
            17 | 23..=25 | 29 | 34..=38 | 43..=50 | 53..=80 | 82..=84
                | 96 | 98..=101 | 113..=116 | 123..=125 | 129..=135 | 139
                | 153 | 160 | 163 | 165 | 169 | 172..=179 | 260 | 261 | 278 | 291)
    {
        // In particular fork, exec, exit, VM changes, faults and interrupts
        // begin under the kernel root. Blocked calls can resume with the
        // same supervisor mappings. prepare() rechecks the VM on return.
        resident::leave();
    }
    match trap {
        Trap::Exception(Exception::UserEnvCall) => {
            let mut cx = current_trap_cx();
            // 先把返回点放在 ecall 之后。若信号处理要求重启调用，下方再回退到这条指令。
            cx.sepc += 4;
            let id = cx.x[17];
            #[cfg(not(feature = "disk-suite"))]
            let result = syscall(id, [cx.x[10], cx.x[11], cx.x[12]]);
            #[cfg(feature = "disk-suite")]
            let result = crate::syscall::linux_syscall(
                id,
                [cx.x[10], cx.x[11], cx.x[12], cx.x[13], cx.x[14], cx.x[15]],
            );
            // exec 可能替换地址空间和陷阱上下文。写回结果前重新取得当前任务的现场。
            cx = current_trap_cx();
            #[cfg(feature = "disk-suite")]
            if result == crate::task::disk_suite::signals::ERESTARTSYS {
                if crate::task::disk_suite::signals::restart_syscall() {
                    // musl recognizes the ecall PC in a cancellation point.
                    cx.sepc -= 4;
                } else {
                    cx.x[10] = (-4isize) as usize;
                }
            } else {
                cx.x[10] = result as usize;
            }
            #[cfg(not(feature = "disk-suite"))]
            {
                cx.x[10] = result as usize;
                #[cfg(feature = "timer-platform")]
                if id == crate::syscall::SYSCALL_FORK {
                    crate::timer::after_fork(result);
                }
            }
        }
        Trap::Exception(
            _cause @ (Exception::StoreFault
            | Exception::StorePageFault
            | Exception::InstructionFault
            | Exception::InstructionPageFault
            | Exception::LoadFault
            | Exception::LoadPageFault),
        ) => {
            #[cfg(feature = "disk-suite")]
            let signal = {
                let access = match _cause {
                    Exception::LoadPageFault => Some(1),        // PROT_READ
                    Exception::StorePageFault => Some(2),       // PROT_WRITE
                    Exception::InstructionPageFault => Some(4), // PROT_EXEC
                    _ => None,
                };
                // 只有页故障能从异常类型还原所需读、写或执行权限。修复成功时
                // 直接返回原指令重试，不能套用 ecall 的返回地址推进规则。
                if let Some(access) = access {
                    crate::disk::sync_current_memcg();
                    if crate::mm::handle_user_page_fault(
                        crate::task::current_user_token(),
                        stval,
                        access,
                    ) {
                        // 缺页时访存指令尚未完成。保留原 sepc，让处理器在新映射上重试。
                        resume_user(access == 2);
                    }
                }
                access.map(|access| {
                    match crate::task::disk_suite::signals::page_fault(stval, access) {
                        Ok(()) => trap_return(),
                        Err(signo) => signo,
                    }
                })
            };
            println!(
                "[kernel] {:?} in application, bad addr = {:#x}, bad instruction = {:#x}, kernel killed it.",
                scause.cause(),
                stval,
                current_trap_cx().sepc,
            );
            #[cfg(feature = "disk-suite")]
            match signal {
                Some(signo) => crate::task::disk_suite::fatal_page_fault(signo),
                None => crate::task::disk_suite::fatal_signal(11),
            }
            #[cfg(not(feature = "disk-suite"))]
            exit_current_and_run_next(-2);
        }
        Trap::Exception(Exception::IllegalInstruction) => {
            println!("[kernel] IllegalInstruction in application, kernel killed it.");
            // illegal instruction exit code
            #[cfg(feature = "disk-suite")]
            crate::task::disk_suite::fatal_signal(4); // SIGILL.
            #[cfg(not(feature = "disk-suite"))]
            exit_current_and_run_next(-3);
        }
        Trap::Interrupt(Interrupt::SupervisorTimer) => {
            // A stale quantum from a previous ordinary task can fire
            // before any current deadline. Acknowledge it without rotating.
            #[cfg(feature = "disk-suite")]
            if crate::sbi::early_timer_irq() {
                trap_return();
            }
            // Expired sleepers go ahead of the preempted task.
            wake_sleepers();
            #[cfg(feature = "disk-suite")]
            if crate::task::disk_suite::expired() {
                crate::task::disk_suite::exit(crate::suite::Outcome::Timeout);
            }
            #[cfg(feature = "disk-suite")]
            crate::task::on_tick();
            #[cfg(not(feature = "disk-suite"))]
            suspend_current_and_run_next();
        }
        _ => {
            panic!(
                "Unsupported trap {:?}, stval = {:#x}!",
                scause.cause(),
                stval
            );
        }
    }
    trap_return();
}

/// On one hart an identity cannot change between two user ecalls without
/// another trap. Recompute it *after* rescheduling and signal delivery.
/// Never take an answer from a user register or a saved signal frame.
#[cfg(feature = "disk-suite")]
fn prepare_batch(task: &crate::task::TaskControlBlock, user: usize, retry_store: bool) -> usize {
    let inner = task.inner_exclusive_access();
    let cx = inner.get_trap_cx();
    cx.remaining = 0;
    cx.system_ticks = 0;
    // brk, munmap and mmap entered on the kernel root and cannot start
    // an inline window. Return through the two-root trampoline instead
    // of immediately copying 4 KiB for an unarmed window. A resolved
    // store still needs the resident retry path, regardless of a7.
    if !retry_store && matches!(cx.x[17], 214 | 215 | 222) {
        cx.inline_sp = 0;
        resident::leave();
        return user;
    }
    let query = cx.x[17];
    let transfer = !retry_store && matches!(query, 206 | 207);
    let socket = transfer
        && (1..=crate::config::PAGE_SIZE).contains(&cx.x[10])
        && crate::ipv4::local_burst(cx.x[10]);
    // An isolated sendto/recvfrom needs the normal syscall path on the
    // next trap anyway. Avoid composing a temporary root with no inline
    // window. A blocked call may have resumed under a different owner.
    if transfer && !socket {
        cx.inline_sp = 0;
        resident::leave();
        return user;
    }
    // 这里同时保留原用户页表和可选的驻留映射。后续选择取决于操作是否
    // 需要数据窗口，准备失败时还要能用原页表恢复执行。
    let shadow = resident::prepare(cx, user);
    let resume = shadow.unwrap_or(user);
    // A resolved store or a prior result is only a hint. Large transfers,
    // EOF and failed calls don't justify copying a root page for the next
    // ecall. The handler rechecks the actual operation and all arguments.
    let window = retry_store
        || socket
        || match query {
            63..=70 => (1..=crate::disk::RESIDENT_FILE_BYTES).contains(&cx.x[10]),
            35 | 56 | 57 | 62 | 72 | 79 | 80 | 82 | 83 | 113 | 115 | 129 | 134 | 135 | 139
            | 291 => true,
            // Thread startup and hand-off often lead directly to signal mask
            // or robust-list registration. This hint never answers a syscall.
            98 | 99 | 220 | 226 | 435 => (cx.x[10] as isize) >= 0,
            _ => false,
        };
    if !(window || matches!(query, 172 | 173 | 178))
        || !inner.signals.can_batch_queries()
        || !crate::task::disk_suite::itimer::can_batch_queries()
    {
        return resume;
    }
    cx.inline_until = crate::task::disk_suite::itimer::next().unwrap_or(usize::MAX);
    // A sleep always runs through the full scheduler. Once it returns
    // we can service the next synchronous query, e.g. a fresh timestamp.
    if window {
        let Some(shadow) = shadow else {
            return user;
        };
        let tgid = task.tgid();
        let pid = task.getpid();
        let cred = *task.credentials.exclusive_access();
        let fsize = crate::task::disk_suite::rlimit::fsize_soft_limit();
        if !crate::disk::prepare_resident_batch(tgid, pid, cred, user, fsize) {
            return resume;
        }
        cx.remaining = if socket { 32 } else { 4096 };
        return shadow;
    }
    drop(inner);
    let answer = match query {
        172 => task.tgid(),
        173 => crate::task::disk_suite::parent_pid() as usize,
        _ => task.getpid(),
    };
    let cx = task.inner_exclusive_access().get_trap_cx();
    cx.query = query;
    cx.answer = answer;
    // Register-only calls touch neither user memory nor other tasks.
    // The assembly checks interrupts and wall deadlines on every entry.
    cx.remaining = 64;
    resume
}

#[unsafe(no_mangle)]
/// set the new addr of __restore asm function in TRAMPOLINE page,
/// set the reg a0 = trap_cx_ptr, reg a1 = phy addr of usr page table,
/// finally, jump to new addr of __restore asm function
pub fn trap_return() -> ! {
    resume_user(false)
}

fn resume_user(_retry_store: bool) -> ! {
    #[cfg(all(feature = "timer-platform", not(feature = "disk-suite")))]
    {
        crate::timer::verify_sleep_once();
        crate::timer::on_return();
    }

    #[cfg(feature = "disk-suite")]
    {
        crate::task::schedule_on_user_return();
        crate::task::disk_suite::signals::deliver_current();
    }

    let (trap_cx_ptr, user_satp) = {
        let task = current_task().expect("return to a user task");
        let user = task.inner_exclusive_access().get_user_token();
        #[cfg(feature = "disk-suite")]
        let user = prepare_batch(&task, user, _retry_store);
        let inner = task.inner_exclusive_access();
        #[cfg(feature = "disk-suite")]
        let mut inner = inner;
        #[cfg(feature = "disk-suite")]
        inner.charge_kernel_until(crate::timer::get_time() as u64);
        (inner.memory_set.trap_address(), user)
    };
    set_user_trap_entry();
    unsafe extern "C" {
        /// # Safety
        /// Trap entry requires the hardware trap state and a valid `sscratch`.
        /// Use this symbol only to compute the trampoline offset from Rust.
        unsafe fn __alltraps();
        /// # Safety
        /// Jump via the shared trampoline with the user trap context in `a0` and
        /// its page table token in `a1`. There is no Rust return address.
        unsafe fn __restore();
    }
    let restore_va = linker_symbol_addr!(__restore) - linker_symbol_addr!(__alltraps) + TRAMPOLINE;
    // SAFETY: Both labels lie in the same trampoline mapped at the same virtual
    // address in both roots. The context and token were taken from one task above.
    // The task borrow has ended before assembly switches roots and restores registers.
    unsafe {
        asm!(
            "fence.i",
            "jr {restore_va}",
            restore_va = in(reg) restore_va,
            in("a0") trap_cx_ptr,
            in("a1") user_satp,
            options(noreturn)
        );
    }
}

#[unsafe(no_mangle)]
/// Unimplement: traps/interrupts/exceptions from kernel mode
/// Todo: Chapter 9: I/O device
pub fn trap_from_kernel() -> ! {
    let scause = scause::read();
    let trap: Trap<Interrupt, Exception> = match scause.cause().try_into() {
        Ok(trap) => trap,
        Err(_) => panic!("Unsupported trap from kernel: {:?}!", scause.cause()),
    };
    panic!("a trap {:?} from kernel!", trap);
}

pub use context::TrapContext;
