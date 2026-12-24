// SPDX-License-Identifier: GPL-3.0-only
//! One hart, SIE masked. The scratch root combines live user subtrees with
//! supervisor-only RAM, kernel stacks and MMIO. The real user root is still
//! the sole input to checked user copies. A first store may
//! privatize a zero leaf. No top-level entries of either input root change.
use super::context::TrapContext;
use crate::mm::{self, UserAccess};
use core::ptr::addr_of_mut;
use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};
use riscv::register::satp;

#[repr(C, align(4096))]
struct Root([usize; 512]);
#[repr(C, align(16))]
struct Stack([u8; crate::config::KERNEL_STACK_SIZE]);

// Install a different address space in the inactive root. Never rewrite
// a live supervisor mapping, even transiently during the 4 KiB copy.
static mut ROOTS: [Root; 2] = [const { Root([0; 512]) }; 2];
static mut STACK: Stack = Stack([0; crate::config::KERNEL_STACK_SIZE]);
static KERNEL: AtomicUsize = AtomicUsize::new(0);
static OWNER: AtomicUsize = AtomicUsize::new(0);
// Token of the inactive root. Like OWNER it is meaningful only while KERNEL
// is installed and no user or supervisor page table has been modified.
static PREVIOUS: AtomicUsize = AtomicUsize::new(0);
static CHANGED: AtomicBool = AtomicBool::new(false);

// A synchronous copyout can itself materialise a deferred or COW leaf.
// Remember that even if this was not a VM syscall. The return path will
// flush before the next user access, including after a failed operation.
pub(crate) fn translations_changed() {
    CHANGED.store(true, Relaxed);
}

// Revert before releasing any borrowed mapping. The idle stack lives
// in the RAM direct map. Every kernel stack is in the same supervisor
// subtree. Switching stacks alone doesn't require a user translation.
pub(crate) fn leave() {
    let kernel = KERNEL.load(Relaxed);
    if kernel != 0 {
        // SAFETY: both roots map this supervisor stack and kernel text.
        unsafe {
            satp::write(satp::Satp::from_bits(kernel));
            core::arch::asm!("sfence.vma", options(nostack));
        }
        PREVIOUS.store(0, Relaxed);
        KERNEL.store(0, Relaxed);
    }
}

fn root(token: usize) -> *const Root {
    ((token & ((1usize << 44) - 1)) << 12) as *const Root
}

pub(super) fn prepare(cx: &mut TrapContext, user: usize) -> Option<usize> {
    cx.inline_sp = 0;
    let active = satp::read().bits();
    let roots = addr_of_mut!(ROOTS).cast::<Root>();
    let current = root(active);
    let first = current == roots.cast_const();
    let mut resume = active;
    let kernel = KERNEL.load(Relaxed);
    let owner = OWNER.load(Relaxed);
    let clean = kernel != 0
        && kernel == cx.kernel_satp
        && !CHANGED.load(Relaxed)
        && (first || current == roots.wrapping_add(1).cast_const());
    if !clean || owner != user {
        let shadow = roots.wrapping_add(usize::from(first));
        // With unchanged page tables the other scratch root may already
        // describe the returning address space. A VM edit invalidates both
        // tags and leave() deactivates the pair before any root is freed.
        // __restore still changes satp and flushes on every root switch.
        let reuse = clean && user != 0 && PREVIOUS.load(Relaxed) == user;
        // SAFETY: only the inactive scratch root is written. The kernel
        // and user roots are distinct live, directly mapped page frames.
        let installed = reuse
            || unsafe {
                mm::suite_root::compose(
                    &mut (*shadow).0,
                    &(*root(user)).0,
                    &(*root(cx.kernel_satp)).0,
                    crate::device_tree::memory_end(),
                    cx.kernel_sp
                        .saturating_sub(crate::config::KERNEL_STACK_SIZE),
                )
            };
        if !installed {
            leave();
            return None;
        }
        resume = (8usize << 60) | ((shadow as usize) >> 12);
        PREVIOUS.store(if clean { owner } else { 0 }, Relaxed);
        OWNER.store(user, Relaxed);
        CHANGED.store(false, Relaxed);
        KERNEL.store(cx.kernel_satp, Relaxed);
    }
    cx.inline_sp = addr_of_mut!(STACK) as usize + core::mem::size_of::<Stack>();
    cx.answer = handle as *const () as usize;
    cx.query = 0;
    cx.seek_fd = usize::MAX;
    cx.seek_off_ptr = 0;
    Some(resume)
}

#[cold]
#[inline(never)]
fn attempt_other(regs: &[usize; 32]) -> Option<(usize, bool)> {
    let args: [usize; 6] = regs[10..16].try_into().unwrap();
    let [a, b, c, d, e, _] = args;
    match regs[17] {
        op @ (35 | 56 | 57) => crate::disk::resident_fs(op, args).map(|n| (n, false)),
        72 => crate::disk::resident_select(args),
        79 => crate::disk::resident_stat(a, Some((b, d)), c),
        80 => crate::disk::resident_stat(a, None, b),
        82 | 83 => crate::disk::resident_sync(a),
        291 => crate::disk::resident_statx(a, b, c, d, e),

        99 => Some((crate::task::disk_suite::robust::set(a, b) as usize, false)),
        // The window excludes pending signals. Validate both buffers before
        // changing the mask, including the case of aliased sets.
        135 if d == 8 => signal_call::<8>(args, false),
        113 => crate::task::disk_suite::clock::resident_read(a as i32, b),
        134 if a != 14 => signal_call::<32>(args, true),
        op @ (206 | 207) => crate::disk::resident_socket_io(op, args).map(|n| (n, op == 207)),
        _ => None,
    }
}

// 只有单页读写都通过时才进入信号处理。写入可执行页时仍执行指令同步。
#[inline]
fn signal_call<const N: usize>(args: [usize; 6], action: bool) -> Option<(usize, bool)> {
    use crate::task::disk_suite::{child_signal, signals};
    let token = crate::task::current_user_token();
    let mut exec = false;
    // SAFETY: 本批次不切换用户映射，信号输入在任何输出前读完。
    let rc = unsafe {
        crate::resident_signal::with_buffers::<N, _>(
            args[1],
            args[2],
            |p, n, w| {
                let access = if w {
                    UserAccess::Write
                } else {
                    UserAccess::Read
                };
                let (ptr, x) = mm::resident_user_slice(token, p, n, access)?;
                exec |= w && x;
                Some(ptr)
            },
            |io| {
                let load = |p, b: &mut [u8]| io.load(p, b);
                let store = |_, p, b: &[u8]| io.store(p, b);
                if action {
                    signals::sigaction_with(args, load, store)
                } else {
                    child_signal::sigprocmask_with(args, load, store)
                }
            },
        )?
    };
    Some((rc as usize, exec))
}

// All calls must finish synchronously. A miss must have no visible
// effects: the original ecall is retried on the full kernel stack.
// Returns `Some((retval, wrote_exec))` where `wrote_exec` indicates whether
// any executable user page was written (requiring `fence.i`).
#[inline]
fn attempt(regs: &[usize; 32], now_ticks: usize) -> Option<(usize, bool)> {
    match regs[17] {
        op @ 63..=70 => {
            let [fd, ptr, len, pos] = [regs[10], regs[11], regs[12], regs[13]];
            let off = (op >= 67).then_some(pos as i64);
            match op {
                63 | 67 => crate::disk::resident_ram_read(fd, ptr, len, off, now_ticks),
                64 | 68 => crate::disk::resident_ram_write(fd, ptr, len, off, now_ticks),
                _ => crate::disk::resident_ram_iov(
                    fd,
                    ptr,
                    len,
                    off,
                    matches!(op, 66 | 70),
                    now_ticks,
                ),
            }
        }
        62 => crate::disk::resident_lseek(regs[10], regs[11] as i64, regs[12]),
        _ => attempt_other(regs),
    }
}

extern "C" fn handle(cx: &mut TrapContext, now_ticks: usize) -> usize {
    super::set_kernel_trap_entry();
    let code = handle_inner(cx, now_ticks);
    super::set_user_trap_entry();
    code
}

#[inline(always)]
fn handle_inner(cx: &mut TrapContext, now_ticks: usize) -> usize {
    // Interrupts are masked and all user pointers are validated before access,
    // so stvec remains at TRAMPOLINE across resident hits (avoiding two csrw
    // stvec EXIT_TBs per syscall). Misses restore trap_from_kernel in trap_handler.
    // An interrupted store can have any a7, including SYS_lseek or SYS_write.
    // Do not dispatch it or overwrite a0, even when resolution fails.
    if matches!(super::scause::read().cause(), super::Trap::Exception(15)) {
        // 此处只修复映射，用户写指令尚未完成。返回 RETRY_STORE 让汇编刷新地址翻译并重试原 PC。
        return if crate::disk::resident_zero_store(super::stval::read()) {
            super::RETRY_STORE
        } else {
            0
        };
    }
    if matches!(cx.x[17], 129 | 139) {
        return usize::from(crate::task::disk_suite::signals::resident_signal(cx).is_some());
    }
    if let Some((value, wrote_exec)) = attempt(&cx.x, now_ticks) {
        let (seek_fd, seek_off_ptr) = crate::disk::resident_seek_hint();
        cx.seek_fd = seek_fd;
        cx.seek_off_ptr = seek_off_ptr;
        cx.x[10] = value;
        if wrote_exec { super::COPYOUT_EXEC } else { 1 }
    } else {
        0
    }
}
