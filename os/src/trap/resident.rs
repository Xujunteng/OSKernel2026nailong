// SPDX-License-Identifier: GPL-3.0-only
//! Single-hart, nonblocking calls with the user page table still active.
//! A transient root shares the user's subtrees and the kernel's S-only
//! identity map for RAM. No device map or kernel-stack mapping is imported.
//! Only eligible zero leaves may change. A colliding ELF uses normal traps.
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
    cx.seek_fd = usize::MAX;
    cx.seek_off_ptr = 0;
    Some((8usize << 60) | ((shadow as usize) >> 12))
}

#[cold]
#[inline(never)]
fn attempt_other(regs: &[usize; 32]) -> Option<(usize, bool)> {
    let args: [usize; 6] = regs[10..16].try_into().unwrap();
    let [a, b, c, d, e, _] = args;
    match regs[17] {
        72 => crate::disk::resident_select(args),
        79 if d == 0x1000 => crate::disk::resident_stat(a, Some(b), c),
        80 => crate::disk::resident_stat(a, None, b),
        82 | 83 => crate::disk::resident_sync(a),
        291 => crate::disk::resident_statx(a, b, c, d, e),

        99 => Some((crate::task::disk_suite::robust::set(a, b) as usize, false)),
        // The window excludes pending signals. Validate both buffers before
        // changing the mask, including the case of aliased sets.
        135 if d == 8 => {
            let token = crate::task::current_user_token();
            if b != 0 {
                mm::resident_user_slice(token, b, 8, UserAccess::Read)?;
            }
            let exec = if c != 0 {
                mm::resident_user_slice(token, c, 8, UserAccess::Write)?.1
            } else {
                false
            };
            Some((
                crate::task::disk_suite::child_signal::sigprocmask(args) as usize,
                exec,
            ))
        }
        113 if matches!(a as i32, 1 | 4 | 7) => {
            let (_, is_exec) = mm::resident_user_slice(
                crate::task::current_user_token(),
                b,
                16,
                UserAccess::Write,
            )?;
            Some((
                crate::task::disk_suite::clock::read(a as i32, false, b) as usize,
                is_exec,
            ))
        }
        134 if a != 14 => {
            let token = crate::task::current_user_token();
            if b != 0 && mm::resident_user_slice(token, b, 32, UserAccess::Read).is_none() {
                return None;
            }
            let wrote_exec = if c != 0 {
                mm::resident_user_slice(token, c, 32, UserAccess::Write)?.1
            } else {
                false
            };
            Some((
                crate::task::disk_suite::signals::sigaction(args) as usize,
                wrote_exec,
            ))
        }
        op @ (206 | 207) => crate::disk::resident_socket_io(op, args).map(|n| (n, op == 207)),
        _ => None,
    }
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
    // Interrupts are masked and all user pointers are validated before access,
    // so stvec remains at TRAMPOLINE across resident hits (avoiding two csrw
    // stvec EXIT_TBs per syscall). Misses restore trap_from_kernel in trap_handler.
    // An interrupted store can have any a7, including SYS_lseek or SYS_write.
    // Do not dispatch it or overwrite a0, even when resolution fails.
    if matches!(super::scause::read().cause(), super::Trap::Exception(15)) {
        return if crate::disk::resident_zero_store(super::stval::read()) {
            super::RETRY_STORE
        } else {
            0
        };
    }
    if let Some((value, wrote_exec)) = attempt(&cx.x, now_ticks) {
        let (seek_fd, seek_off_ptr) = crate::disk::resident_seek_hint();
        if cx.seek_fd != seek_fd {
            cx.seek_fd = seek_fd;
            cx.seek_off_ptr = seek_off_ptr;
        }
        cx.x[10] = value;
        if wrote_exec { super::COPYOUT_EXEC } else { 1 }
    } else {
        0
    }
}
