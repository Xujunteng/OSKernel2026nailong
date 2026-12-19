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
        KERNEL.store(0, Relaxed);
    }
}

fn root(token: usize) -> *const Root {
    ((token & ((1usize << 44) - 1)) << 12) as *const Root
}

pub(super) fn prepare(cx: &mut TrapContext, user: usize) -> Option<usize> {
    cx.inline_sp = 0;
    let active = satp::read().bits();
    let mut resume = active;
    if KERNEL.load(Relaxed) == 0 || CHANGED.load(Relaxed) || OWNER.load(Relaxed) != user {
        let roots = addr_of_mut!(ROOTS).cast::<Root>();
        let shadow = roots.wrapping_add(usize::from(root(active) == roots.cast_const()));
        // SAFETY: the scratch root is inactive. The kernel and user roots
        // are distinct live page frames, both directly addressable.
        let installed = unsafe {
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
        OWNER.store(user, Relaxed);
        CHANGED.store(false, Relaxed);
        KERNEL.store(cx.kernel_satp, Relaxed);
    }
    cx.inline_sp = addr_of_mut!(STACK) as usize + core::mem::size_of::<Stack>();
    cx.answer = handle as *const () as usize;
    cx.query = 0;
    Some(resume)
}

fn resident(token: usize, ptr: usize, len: usize, access: UserAccess) -> bool {
    len <= crate::config::PAGE_SIZE - ptr % crate::config::PAGE_SIZE
        && mm::resident_user_buffer(token, ptr, len, access)
}

// All calls must finish synchronously. A miss must have no visible
// effects: the original ecall is retried on the full kernel stack.
fn attempt(regs: &[usize; 32]) -> Option<usize> {
    let args = regs[10..16].try_into().unwrap();
    let [a, b, c, _, _, _] = args;
    // prepare() pins this token for the duration of the non-sleeping
    // window. The shadow root itself is never used to validate user I/O.
    let token = OWNER.load(Relaxed);
    match regs[17] {
        op @ (35 | 56 | 57) => crate::disk::resident_fs(token, op, args),
        op @ 63..=70 => crate::disk::resident_io(token, op, args),
        72 => crate::disk::resident_select(token, args),
        79 | 80 | 291 => crate::disk::resident_stat(token, regs[17], args),
        113 => crate::task::disk_suite::clock::resident_read(a as i32, b),
        // set_robust_list records the user address and checks only its
        // declared size. Dereferences remain in the normal exit path.
        99 => Some(crate::task::disk_suite::robust::set(a, b) as usize),
        135 if args[3] == 8 => {
            // prepare_batch excludes even blocked pending signals. There
            // are no senders, waits or timeouts inside this single-hart
            // window. Use the ordinary mask change, including aliased sets.
            if (b != 0 && !resident(token, b, 8, UserAccess::Read))
                || (c != 0 && !resident(token, c, 8, UserAccess::Write))
            {
                return None;
            }
            Some(crate::task::disk_suite::child_signal::sigprocmask(args) as usize)
        }
        134 if a != 14 => {
            if (b != 0 && !resident(token, b, 32, UserAccess::Read))
                || (c != 0 && !resident(token, c, 32, UserAccess::Write))
            {
                return None;
            }
            Some(crate::task::disk_suite::signals::sigaction(args) as usize)
        }
        _ => None,
    }
}

extern "C" fn handle(cx: &mut TrapContext) -> usize {
    super::set_kernel_trap_entry();
    // The assembly admits just user ecalls and store page faults here.
    // A handled fault retries the faulting instruction with *all* user
    // registers intact, including a0. It does not advance the saved PC.
    if matches!(super::scause::read().cause(), super::Trap::Exception(15)) {
        let resolved = !crate::disk::memory_accounting_active()
            && mm::inline_zero_store(crate::task::current_user_token(), super::stval::read());
        super::set_user_trap_entry();
        return if resolved { super::RETRY_STORE } else { 0 };
    }
    // Signal delivery and sigreturn select the continuation from the
    // verified context. Other calls simply advance past the ecall.
    let done = if matches!(cx.x[17], 129 | 139) {
        crate::task::disk_suite::signals::resident_signal(cx).is_some()
    } else if let Some(value) = attempt(&cx.x) {
        cx.x[10] = value;
        cx.sepc += 4;
        true
    } else {
        false
    };
    super::set_user_trap_entry();
    usize::from(done)
}
