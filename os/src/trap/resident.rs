// SPDX-License-Identifier: GPL-3.0-only
//! Single-hart, nonblocking calls with the user page table still active.
//! A transient root shares the user's subtrees and the kernel's S-only
//! identity map for RAM. No device map or kernel-stack mapping is imported.
//! Neither original root is edited. A first store may materialize an
//! eligible shared zero leaf. A colliding ELF uses normal traps.
use super::context::TrapContext;
use crate::mm::{self, UserAccess};
use core::ptr::addr_of_mut;

#[repr(C, align(4096))]
struct Root([usize; 512]);
#[repr(C, align(16))]
struct Stack([u8; crate::config::KERNEL_STACK_SIZE]);

static mut ROOT: Root = Root([0; 512]);
static mut STACK: Stack = Stack([0; crate::config::KERNEL_STACK_SIZE]);

fn root(token: usize) -> *const Root {
    ((token & ((1usize << 44) - 1)) << 12) as *const Root
}

pub(super) fn prepare(cx: &mut TrapContext, user: usize) -> Option<usize> {
    const RAM: usize = 2; // Sv39 [0x80000000, 0xc0000000)
    if crate::device_tree::memory_end() > (RAM + 1) << 30 {
        return None;
    }
    let shadow = addr_of_mut!(ROOT);
    // SAFETY: called with the kernel root active and SIE off. There is
    // one hart. Both roots are live, identity-mapped page frames. Reuse
    // only after the previous full entry has switched satp and flushed.
    unsafe {
        if (*root(user)).0[RAM] != 0 {
            return None;
        }
        let subtree = (*root(cx.kernel_satp)).0[RAM];
        if subtree & 0x1f != 1 {
            return None;
        }
        shadow.copy_from_nonoverlapping(root(user), 1);
        (*shadow).0[RAM] = subtree;
    }
    cx.inline_sp = addr_of_mut!(STACK) as usize + core::mem::size_of::<Stack>();
    cx.answer = handle as *const () as usize;
    cx.query = 0;
    Some((8usize << 60) | ((shadow as usize) >> 12))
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
    match regs[17] {
        op @ 63..=70 => crate::disk::resident_ram_io(op, args),
        72 => crate::disk::resident_select(args),
        79 if args[3] == 0x1000 => crate::disk::resident_stat(a, Some(b), c),
        80 => crate::disk::resident_stat(a, None, b),
        // set_robust_list records the user address and checks only its
        // declared size. Dereferences remain in the normal exit path.
        99 => Some(crate::task::disk_suite::robust::set(a, b) as usize),
        135 if args[3] == 8 => {
            // prepare_batch excludes even blocked pending signals. There
            // are no senders, waits or timeouts inside this single-hart
            // window. Use the ordinary mask change, including aliased sets.
            let token = crate::task::current_user_token();
            if (b != 0 && !resident(token, b, 8, UserAccess::Read))
                || (c != 0 && !resident(token, c, 8, UserAccess::Write))
            {
                return None;
            }
            Some(crate::task::disk_suite::child_signal::sigprocmask(args) as usize)
        }
        113 if matches!(a as i32, 1 | 4 | 7) => {
            if !resident(crate::task::current_user_token(), b, 16, UserAccess::Write) {
                return None;
            }
            Some(crate::task::disk_suite::clock::read(a as i32, false, b) as usize)
        }
        134 if a != 14 => {
            let token = crate::task::current_user_token();
            if (b != 0 && !resident(token, b, 32, UserAccess::Read))
                || (c != 0 && !resident(token, c, 32, UserAccess::Write))
            {
                return None;
            }
            Some(crate::task::disk_suite::signals::sigaction(args) as usize)
        }
        op @ (206 | 207) => crate::disk::resident_socket_io(op, args),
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
    let result = attempt(&cx.x);
    super::set_user_trap_entry();
    if let Some(value) = result {
        cx.x[10] = value;
        1
    } else {
        0
    }
}
