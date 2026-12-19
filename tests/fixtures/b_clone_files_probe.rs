// SPDX-License-Identifier: GPL-3.0-only
//! Verify fd sharing, per-thread detach, cwd, fork and exec on a synthetic filesystem.
#![no_std]
#![no_main]

use core::arch::{asm, global_asm};
use core::sync::atomic::{AtomicUsize, Ordering::SeqCst};

const KEEP: usize = usize::MAX;
static DONE: AtomicUsize = AtomicUsize::new(0);

#[cfg(target_arch = "riscv64")]
global_asm!(
    ".globl _start",
    "_start:",
    "mv a0, sp",
    "tail inspect",
    ".globl spawn",
    "spawn:",
    "li a7, 220",
    "ecall",
    "beqz a0, worker",
    "ret"
);

#[cfg(target_arch = "loongarch64")]
global_asm!(
    ".globl _start",
    "_start:",
    "move $a0, $sp",
    "b inspect",
    ".globl spawn",
    "spawn:",
    "li.d $a7, 220",
    "syscall 0",
    "beqz $a0, worker",
    "jr $ra"
);

unsafe extern "C" {
    fn spawn(flags: usize, stack: usize, ptid: usize, fourth: usize, fifth: usize) -> isize;
}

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

fn finish(code: usize) -> ! {
    sys(93, [code, 0, 0, 0, 0, 0]);
    loop {
        core::hint::spin_loop();
    }
}

fn line(message: &[u8]) {
    sys(64, [1, message.as_ptr() as usize, message.len(), 0, 0, 0]);
}

fn check(ok: bool, step: usize) {
    if !ok {
        line(b"B_CLONE_FILES_FAIL\n");
        sys(94, [step, 0, 0, 0, 0, 0]);
        finish(step);
    }
}

fn call(id: usize, a: usize, b: usize, c: usize) -> isize {
    sys(id, [a, b, c, 0, 0, 0])
}

fn get(id: usize) -> isize {
    call(id, 0, 0, 0)
}

fn getfd(fd: usize) -> isize {
    call(25, fd, 1, 0)
}

fn duplicate(fd: usize, target: usize) {
    check(call(24, fd, target, 0) == target as isize, 10);
}

fn wait(child: isize) {
    let mut status = -1i32;
    check(
        child > 0
            && call(260, child as usize, (&raw mut status) as usize, 0) == child
            && status == 0,
        11,
    );
}

const FILES: usize = 0x400;
const UNSHARE: usize = 2;
const CLOEXEC: usize = 4;
const FLAGS: [usize; 4] = [0, UNSHARE, CLOEXEC, UNSHARE | CLOEXEC];

fn share(flags: usize) {
    // A sparse high fd and a duplicate created before or after detaching.
    duplicate(0, 3);
    duplicate(3, 1000);
    let child = call(220, FILES | 17, 0, 0);
    if child == 0 {
        if flags & CLOEXEC == 0 {
            duplicate(1000, 42);
        }
        check(call(436, 3, KEEP, flags) == 0, 12);
        if flags & CLOEXEC != 0 {
            check(getfd(3) == 1 && getfd(1000) == 1, 13);
            duplicate(1000, 42);
            check(getfd(42) == 0, 14);
        } else {
            check([3, 42, 1000].into_iter().all(|fd| getfd(fd) == -9), 15);
        }
        finish(0);
    }
    wait(child);
    let expected = match flags {
        0 => [-9, -9, -9],
        UNSHARE => [0, 0, 0],
        CLOEXEC => [1, 0, 1],
        _ => [0, -9, 0],
    };
    check([getfd(3), getfd(42), getfd(1000)] == expected, 20 + flags);
    check(call(436, 3, KEEP, 0) == 0, 27);
}

// SIGUSR1's disposition belongs to the group even when the first worker
// runs in LA's first worker-only slot (LIMIT). Return the previous handler.
fn replace_handler(handler: usize) -> usize {
    let new = [handler, 0, 0, 0];
    let mut old = [0usize; 4];
    check(
        sys(
            134,
            [
                10,
                new.as_ptr() as usize,
                old.as_mut_ptr() as usize,
                8,
                0,
                0,
            ],
        ) == 0,
        50,
    );
    old[0]
}

#[unsafe(no_mangle)]
extern "C" fn worker() -> ! {
    check(get(178) != get(172), 51);
    let fd = sys(
        56,
        [
            (-100isize) as usize,
            c"/tmp/worker".as_ptr() as usize,
            0x242,
            0o600,
            0,
            0,
        ],
    );
    check(fd >= 0, 52);
    let fd = fd as usize;
    let mut stat = [0u64; 16];
    check(call(64, fd, b"ram".as_ptr() as usize, 3) == 3, 53);
    check(
        call(80, fd, stat.as_mut_ptr() as usize, 0) == 0 && stat[6] == 3,
        54,
    );
    check(call(57, fd, 0, 0) == 0, 55);
    check(replace_handler(1) == worker as *const () as usize, 56);
    duplicate(0, 43);
    check(call(436, 43, KEEP, UNSHARE) == 0 && getfd(43) == -9, 30);
    check(call(49, c"/tmp".as_ptr() as usize, 0, 0) == 0, 31);
    let child = call(220, 17, 0, 0);
    if child == 0 {
        check(getfd(43) == -9, 32);
        check(replace_handler(0) == 1, 57); // fork has a private copy
        finish(0);
    }
    wait(child);
    DONE.store(1, SeqCst);
    finish(0)
}

#[unsafe(no_mangle)]
extern "C" fn inspect(stack: *const usize) -> ! {
    // SAFETY: the loader supplies argc as the first word of the initial stack.
    if unsafe { stack.read() } == 2 {
        check(getfd(42) == -9 && getfd(43) == 0, 40);
        check(call(57, 43, 0, 0) == 0, 41);
        finish(0)
    }
    let mut limits = [0usize; 2];
    check(
        call(163, 7, limits.as_mut_ptr() as usize, 0) == 0 && limits[0] >= 1001,
        1,
    );
    for flags in FLAGS {
        share(flags);
    }
    duplicate(0, 42);
    let child = call(220, FILES | 17, 0, 0);
    if child == 0 {
        check(call(97, FILES, 0, 0) == 0 && call(57, 42, 0, 0) == 0, 2);
        finish(0);
    }
    wait(child);
    check(getfd(42) == 0, 3);
    check(replace_handler(0) == 0, 58);
    check(replace_handler(worker as *const () as usize) == 0, 59);
    let mem = sys(222, [0, 16384, 3, 0x22, KEEP, 0]);
    check(mem > 0, 4);
    // SAFETY: a dedicated aligned stack, no TID/TLS pointer arguments.
    check(
        unsafe { spawn(0x10f00, mem as usize + 16384, 0, 0, 0) } > 0,
        5,
    );
    while DONE.load(SeqCst) == 0 {
        get(124);
    }
    check(replace_handler(0) == 1, 60); // shared update survived the fork
    let mut cwd = [0u8; 32];
    check(
        call(17, cwd.as_mut_ptr() as usize, cwd.len(), 0) == 5 && &cwd[..5] == b"/tmp\0",
        6,
    );
    check(getfd(43) == 0, 7);
    check(call(25, 42, 2, 1) == 0, 8);
    let child = call(220, FILES | 17, 0, 0);
    if child == 0 {
        let name = c"/b_clone_files_probe".as_ptr() as usize;
        let argv = [name, name, 0];
        let env = [0usize];
        call(221, name, argv.as_ptr() as usize, env.as_ptr() as usize);
        finish(42);
    }
    wait(child);
    check(getfd(42) == 1 && getfd(43) == 0, 9);
    line(b"B_CLONE_FILES_PASS\n");
    finish(0)
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo<'_>) -> ! {
    finish(99)
}
