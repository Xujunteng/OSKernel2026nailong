// SPDX-License-Identifier: GPL-3.0-only
//! Check vfork lifetime, descriptor isolation and file size enforcement on both ports.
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
    "beqz a0, vfork_child",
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
    "beqz $a0, vfork_child",
    "jr $ra",
);

unsafe extern "C" {
    fn spawn(flags: usize, sp: usize, ptid: usize, tls: usize, ctid: usize) -> isize;
}

#[unsafe(no_mangle)]
extern "C" fn vfork_child() -> ! {
    let missing = b"/definitely-missing-program\0";
    let argv = [missing.as_ptr() as usize, 0];
    check(
        sys(221, [argv[0], argv.as_ptr() as usize, 0, 0, 0, 0]) == -2,
        31,
    );
    sys(124, [0; 6]);
    let fd = SHARED.load(SeqCst);
    check(sys(57, [fd, 0, 0, 0, 0, 0]) == 0, 32);
    let mut limit = [0usize; 2];
    check(
        sys(163, [1, limit.as_mut_ptr() as usize, 0, 0, 0, 0]) == 0 && limit == [4, 8],
        33,
    );
    set_size(2, 34);
    SHARED.store(0, SeqCst);
    finish(93, 0)
}

fn set_size(soft: usize, step: usize) {
    let pair = [soft, 8];
    check(sys(164, [1, pair.as_ptr() as usize, 0, 0, 0, 0]) == 0, step);
}

fn pending() -> bool {
    let mut mask = 0u64;
    check(sys(136, [(&raw mut mask) as usize, 8, 0, 0, 0, 0]) == 0, 35);
    mask & (1 << 24) != 0
}

#[unsafe(no_mangle)]
extern "C" fn _start() -> ! {
    let name = b"/tmp/size-limit-check\0";
    let fd = sys(
        56,
        [
            (-100isize) as usize,
            name.as_ptr() as usize,
            0x242,
            0o600,
            0,
            0,
        ],
    );
    check(fd >= 0, 1);
    let fd = fd as usize;
    let mask = 1u64 << 24;
    check(
        sys(135, [0, (&raw const mask) as usize, 0, 8, 0, 0]) == 0,
        2,
    );
    set_size(4, 3);
    let stack = sys(222, [0, 16384, 3, 0x22, usize::MAX, 0]);
    check(stack > 0, 4);
    SHARED.store(fd, SeqCst);
    // SAFETY: the child enters vfork_child on a fresh aligned stack.
    let pid = unsafe { spawn(0x4111, stack as usize + 16384, 0, 0, 0) };
    check(pid > 0 && SHARED.load(SeqCst) == 0, 5);
    let mut status = -1i32;
    check(
        sys(260, [pid as usize, (&raw mut status) as usize, 0, 0, 0, 0]) == pid && status == 0,
        6,
    );
    let data = b"abcdef";
    let write = |len| sys(64, [fd, data.as_ptr() as usize, len, 0, 0, 0]);
    check(write(6) == 4 && write(0) == 0 && !pending(), 7);
    check(write(1) == -27 && pending(), 8);
    let take = || sys(137, [(&raw const mask) as usize, 0, 0, 8, 0, 0]);
    check(take() == 25 && !pending(), 9);
    let resize = |size| sys(46, [fd, size, 0, 0, 0, 0]);
    check(resize(5) == -27 && pending() && take() == 25, 10);
    check(sys(62, [fd, 0, 2, 0, 0, 0]) == 4, 11);
    set_size(2, 12);
    check(resize(3) == 0 && !pending(), 13);
    check(
        sys(45, [name.as_ptr() as usize, 4, 0, 0, 0, 0]) == -27 && pending(),
        14,
    );
    check(sys(62, [fd, 0, 2, 0, 0, 0]) == 3, 15);
    let msg = b"vfork and RLIMIT_FSIZE verified\n";
    sys(64, [1, msg.as_ptr() as usize, msg.len(), 0, 0, 0]);
    finish(93, 0)
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo<'_>) -> ! {
    finish(94, 99)
}
