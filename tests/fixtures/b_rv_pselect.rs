// SPDX-License-Identifier: GPL-3.0-only
//! Raw RV64 pselect6 tests for control pipes, timeout copyback and signal masks.
#![no_std]
#![no_main]

use core::arch::asm;
use core::sync::atomic::{AtomicBool, Ordering};

fn sys(id: usize, [a, b, c, d, e, f]: [usize; 6]) -> isize {
    let result;
    // SAFETY: RV64 Linux calling convention, with live buffers except where
    // the probe explicitly asks the kernel to reject a bad user address.
    unsafe {
        asm!("ecall", in("a7") id, inlateout("a0") a => result, in("a1") b,
             in("a2") c, in("a3") d, in("a4") e, in("a5") f, options(nostack));
    }
    result
}

fn exit(code: usize) -> ! {
    sys(93, [code, 0, 0, 0, 0, 0]);
    loop {
        core::hint::spin_loop();
    }
}
fn check(ok: bool, code: usize) {
    if !ok {
        exit(code);
    }
}
fn ready(n: usize, r: &mut usize, w: &mut usize, e: &mut usize, t: &mut [u64; 2]) -> isize {
    sys(
        72,
        [
            n,
            r as *mut _ as usize,
            w as *mut _ as usize,
            e as *mut _ as usize,
            t.as_mut_ptr() as usize,
            0,
        ],
    )
}
fn fork() -> isize {
    let child = sys(220, [17, 0, 0, 0, 0, 0]);
    check(child >= 0, 1);
    child
}
fn reap(child: isize) {
    let mut status = -1i32;
    check(
        sys(
            260,
            [child as usize, (&raw mut status) as usize, 0, 0, 0, 0],
        ) == child
            && status == 0,
        2,
    );
}
fn delay() {
    let ts = [0u64, 15_000_000];
    check(sys(101, [ts.as_ptr() as usize, 0, 0, 0, 0, 0]) == 0, 3);
}

fn pipe_readiness() {
    let mut pair = [-1i32; 2];
    check(sys(59, [pair.as_mut_ptr() as usize, 0, 0, 0, 0, 0]) == 0, 4);
    let (rd, wr) = (pair[0] as usize, pair[1] as usize);
    let n = rd.max(wr) + 1;
    let (mut r, mut w, mut e) = (1 << rd, 1 << wr, 1 << rd);
    check(ready(n, &mut r, &mut w, &mut e, &mut [0, 0]) == 1, 5);
    check(r == 0 && w == 1 << wr && e == 0, 6);
    let child = fork();
    if child == 0 {
        delay();
        check(sys(64, [wr, b"x".as_ptr() as usize, 1, 0, 0, 0]) == 1, 7);
        exit(0);
    }
    let mut timeout = [2, 0];
    r = 1 << rd;
    w = 0;
    check(ready(n, &mut r, &mut w, &mut e, &mut timeout) == 1, 8);
    check(r == 1 << rd && timeout != [0, 0] && timeout < [2, 0], 9);
    reap(child);
    // A shared regular file is readable and writable in the same call. Linux
    // counts the bits across sets, including the same descriptor twice.
    let fd = sys(
        56,
        [
            (-100isize) as usize,
            c"/dev/null".as_ptr() as usize,
            2,
            0,
            0,
            0,
        ],
    );
    check((0..64).contains(&fd), 10);
    r = 1 << fd;
    w = r;
    check(
        ready(fd as usize + 1, &mut r, &mut w, &mut e, &mut [0, 0]) == 2,
        11,
    );
    check(sys(57, [fd as usize, 0, 0, 0, 0, 0]) == 0, 12);
    check(
        ready(fd as usize + 1, &mut r, &mut w, &mut e, &mut [0, 0]) == -9,
        13,
    );
    check(sys(72, [usize::MAX, 0, 0, 0, 0, 0]) == -22, 14);
    check(sys(72, [1, 1, 0, 0, 0, 0]) == -14, 15);
    let mut short = [0u64, 1_000_000];
    check(
        sys(72, [0, 0, 0, 0, short.as_mut_ptr() as usize, 0]) == 0 && short == [0, 0],
        16,
    );
}

static HANDLED: AtomicBool = AtomicBool::new(false);
extern "C" fn handler(_: usize) {
    HANDLED.store(true, Ordering::Relaxed);
}
fn masked_wait() {
    let bit = 1u64 << 9; // SIGUSR1
    let action = [handler as *const () as usize, 0, 0];
    check(
        sys(134, [10, action.as_ptr() as usize, 0, 8, 0, 0]) == 0,
        17,
    );
    check(
        sys(135, [0, (&raw const bit) as usize, 0, 8, 0, 0]) == 0,
        18,
    );
    let parent = sys(172, [0; 6]) as usize;
    let child = fork();
    if child == 0 {
        delay();
        check(sys(129, [parent, 10, 0, 0, 0, 0]) == 0, 19);
        exit(0);
    }
    let empty = 0u64;
    let mut sigarg = [(&raw const empty) as usize, 7];
    let mut timeout = [2u64, 0];
    check(
        sys(
            72,
            [
                0,
                0,
                0,
                0,
                timeout.as_mut_ptr() as usize,
                sigarg.as_ptr() as usize,
            ],
        ) == -22,
        20,
    );
    sigarg[1] = 8;
    check(
        sys(
            72,
            [
                0,
                0,
                0,
                0,
                timeout.as_mut_ptr() as usize,
                sigarg.as_ptr() as usize,
            ],
        ) == -4,
        21,
    );
    check(
        HANDLED.load(Ordering::Relaxed) && timeout != [0, 0] && timeout < [2, 0],
        22,
    );
    let mut restored = 0u64;
    check(
        sys(135, [2, 0, (&raw mut restored) as usize, 8, 0, 0]) == 0 && restored & bit != 0,
        23,
    );
    reap(child);
}

#[unsafe(no_mangle)]
extern "C" fn _start() -> ! {
    pipe_readiness();
    masked_wait();
    let msg = b"RV pselect6 fd sets, pipe wakeup, timeout and signal mask verified\n";
    check(
        sys(64, [1, msg.as_ptr() as usize, msg.len(), 0, 0, 0]) == msg.len() as isize,
        24,
    );
    exit(0)
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo<'_>) -> ! {
    exit(99)
}
