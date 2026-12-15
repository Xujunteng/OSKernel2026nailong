// SPDX-License-Identifier: GPL-3.0-only
//! Exercise NPROC and non-thread clones with independent FS and file sharing.
#![no_std]
#![no_main]

use core::arch::{asm, global_asm};
use core::sync::atomic::{AtomicUsize, Ordering::SeqCst};

fn sys(id: usize, [a, b, c, d, e, f]: [usize; 6]) -> isize {
    let result;
    // SAFETY: this fixture invokes the target Linux syscall ABI with explicit
    // pointer arguments. Intentionally invalid pointers test kernel validation.
    unsafe {
        #[cfg(target_arch = "riscv64")]
        asm!("ecall", in("a7") id, inlateout("a0") a => result,
             in("a1") b, in("a2") c, in("a3") d, in("a4") e, in("a5") f,
             options(nostack));
        #[cfg(target_arch = "loongarch64")]
        asm!("syscall 0", in("$a7") id, inlateout("$a0") a => result,
             in("$a1") b, in("$a2") c, in("$a3") d, in("$a4") e, in("$a5") f,
             options(nostack));
    }
    result
}

fn finish(id: usize, code: usize) -> ! {
    sys(id, [code, 0, 0, 0, 0, 0]);
    loop {
        core::hint::spin_loop()
    }
}

fn check(ok: bool, step: usize) {
    if !ok {
        finish(94, step)
    }
}

static SHARED: AtomicUsize = AtomicUsize::new(0);
#[cfg(target_arch = "riscv64")]
global_asm!(
    ".balign 4",
    ".globl spawn",
    "spawn:",
    "li a7, 220",
    "ecall",
    "beqz a0, shared_child",
    "ret",
);
#[cfg(target_arch = "loongarch64")]
global_asm!(
    ".globl spawn",
    "spawn:",
    // Move the wrapper's (tls, ctid) into the LA syscall's (ctid, tls).
    "move $t0, $a3",
    "move $a3, $a4",
    "move $a4, $t0",
    "li.d $a7, 220",
    "syscall 0",
    "beqz $a0, shared_child",
    "jr $ra",
);

unsafe extern "C" {
    fn spawn(flags: usize, sp: usize, ptid: usize, tls: usize, ctid: usize) -> isize;
}

fn mask(value: usize) -> isize {
    sys(166, [value, 0, 0, 0, 0, 0])
}

fn wait(pid: isize) {
    let mut status = -1i32;
    check(
        pid > 0
            && sys(260, [pid as usize, (&raw mut status) as usize, 0, 0, 0, 0]) == pid
            && status == 0,
        20,
    );
}

#[unsafe(no_mangle)]
extern "C" fn shared_child() -> ! {
    let parent = SHARED.load(SeqCst);
    check(
        sys(173, [0; 6]) == parent as isize && sys(172, [0; 6]) != parent as isize,
        21,
    );
    check(mask(0o077) == 0o022, 22);
    // The file table was copied. Closing stderr must not close the parent's.
    check(sys(57, [2, 0, 0, 0, 0, 0]) == 0, 23);
    SHARED.store(0, SeqCst);
    // An ordinary fork while two processes share memory still gets a copy.
    let pid = sys(220, [17, 0, 0, 0, 0, 0]);
    if pid == 0 {
        SHARED.store(7, SeqCst);
        mask(0o066);
        finish(93, 0);
    }
    wait(pid);
    check(mask(0o077) == 0o077 && SHARED.load(SeqCst) == 0, 24);
    finish(93, 0)
}

fn set_limit(cur: usize, max: usize) -> isize {
    let values = [cur, max];
    sys(164, [6, values.as_ptr() as usize, 0, 0, 0, 0])
}

#[unsafe(no_mangle)]
extern "C" fn _start() -> ! {
    let stack = sys(222, [0, 16384, 3, 0x22, usize::MAX, 0]);
    check(stack > 0, 1);
    let me = sys(172, [0; 6]) as usize;
    SHARED.store(me, SeqCst);
    mask(0o022);
    // SAFETY: the child starts shared_child with its own aligned stack.
    let child = unsafe { spawn(0xb11, stack as usize + 16384, 0, 0, 0) };
    wait(child);
    check(SHARED.load(SeqCst) == 0 && mask(0o022) == 0o077, 2);
    check(sys(25, [2, 1, 0, 0, 0, 0]) >= 0, 3);
    check(sys(220, [0x811, 0, 0, 0, 0, 0]) == -22, 4);
    check(set_limit(1, 1) == 0 && set_limit(2, 2) == 0, 5);
    let unpriv = sys(220, [17, 0, 0, 0, 0, 0]);
    if unpriv == 0 {
        check(sys(146, [65534, 0, 0, 0, 0, 0]) == 0, 6);
        check(set_limit(3, 3) == -1 && set_limit(2, 1) == -22, 7);
        check(sys(261, [me, 6, 0, 0, 0, 0]) == -1, 8);
        for _ in 0..2 {
            let pid = sys(220, [17, 0, 0, 0, 0, 0]);
            if pid == 0 {
                finish(93, 0)
            }
            check(pid > 0, 9);
            sys(124, [0; 6]);
            check(sys(220, [17, 0, 0, 0, 0, 0]) == -11, 10);
            wait(pid);
        }
        finish(93, 0);
    }
    wait(unpriv);
    let msg = b"NPROC and non-thread clone verified\n";
    sys(64, [1, msg.as_ptr() as usize, msg.len(), 0, 0, 0]);
    finish(93, 0)
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo<'_>) -> ! {
    finish(94, 99)
}
