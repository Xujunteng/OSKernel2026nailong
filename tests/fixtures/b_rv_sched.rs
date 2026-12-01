// SPDX-License-Identifier: GPL-3.0-only
//! Exercise the single-hart Linux scheduling ABI across live processes.
#![no_std]
#![no_main]

use core::arch::asm;

fn sys(id: usize, a: usize, b: usize, c: usize, d: usize) -> isize {
    let result;
    // SAFETY: RV64 Linux syscall ABI. User pointers refer to live objects,
    // except for the deliberately invalid buffers passed in the error checks.
    unsafe {
        asm!("ecall", in("a7") id, inlateout("a0") a => result, in("a1") b,
             in("a2") c, in("a3") d, in("a4") 0, in("a5") 0, options(nostack));
    }
    result
}

fn finish(code: usize) -> ! {
    sys(93, code, 0, 0, 0);
    loop {
        core::hint::spin_loop();
    }
}

fn check(condition: bool, step: usize) {
    if !condition {
        finish(step);
    }
}

fn policy(pid: usize, kind: usize, priority: i32) -> isize {
    sys(119, pid, kind, (&raw const priority) as usize, 0)
}

fn priority(pid: usize) -> i32 {
    let mut value = -1;
    check(sys(121, pid, (&raw mut value) as usize, 0, 0) == 0, 1);
    value
}

fn reap(pid: isize, step: usize) {
    let mut status = -1i32;
    check(
        sys(260, pid as usize, (&raw mut status) as usize, 0, 0) == pid && status == 0,
        step,
    );
}

fn clock_ns() -> u64 {
    let mut ts = [0u64; 2];
    check(sys(113, 1, ts.as_mut_ptr() as usize, 0, 0) == 0, 2);
    ts[0] * 1_000_000_000 + ts[1]
}

fn busy_for_three_quanta() {
    let start = clock_ns();
    while clock_ns() - start < 35_000_000 {
        core::hint::spin_loop();
    }
}

fn pipe() -> [i32; 2] {
    let mut fds = [-1; 2];
    check(sys(59, fds.as_mut_ptr() as usize, 0x800, 0, 0) == 0, 3);
    fds
}

fn ready_byte(fd: i32) -> isize {
    let mut byte = 0u8;
    sys(63, fd as usize, (&raw mut byte) as usize, 1, 0)
}

fn fifo_child(fds: [i32; 2]) -> isize {
    let child = sys(220, 17, 0, 0, 0);
    if child == 0 {
        check(sys(120, 0, 0, 0, 0) == 1, 4);
        check(
            sys(64, fds[1] as usize, b"x".as_ptr() as usize, 1, 0) == 1,
            5,
        );
        finish(0);
    }
    check(child > 0, 6);
    child
}

#[unsafe(no_mangle)]
extern "C" fn _start() -> ! {
    let tid = sys(178, 0, 0, 0, 0) as usize;
    let mut mask = [usize::MAX; 2];
    let addr = mask.as_mut_ptr() as usize;
    check(
        sys(123, tid, 16, addr, 0) == 8 && mask == [1, usize::MAX],
        7,
    );
    check(sys(123, tid, 1, addr, 0) == -22, 8);
    check(sys(123, tid, 8, 0, 0) == -14, 9);
    check(sys(123, i32::MAX as usize, 8, addr, 0) == -3, 10);
    let offline_cpu = 2usize;
    let both_cpus = 3usize;
    check(
        sys(122, tid, 8, (&raw const offline_cpu) as usize, 0) == -22,
        11,
    );
    check(
        sys(122, tid, 1, (&raw const both_cpus) as usize, 0) == 0,
        12,
    );
    check(priority(tid) == 0 && sys(120, tid, 0, 0, 0) == 0, 13);
    check(policy(tid, 1, 100) == -22 && policy(tid, 0, 1) == -22, 14);
    check(sys(125, 1, 0, 0, 0) == 99 && sys(126, 1, 0, 0, 0) == 1, 15);
    check(policy(tid, 1, 40) == 0 && priority(tid) == 40, 16);

    // A FIFO peer at equal priority stays ready while the parent runs across
    // timer ticks. Yield then lets the peer run and publish a byte through a pipe.
    let fds = pipe();
    let first = fifo_child(fds);
    check(priority(first as usize) == 40, 17);
    busy_for_three_quanta();
    check(ready_byte(fds[0]) == -11, 18);
    sys(124, 0, 0, 0, 0);
    check(ready_byte(fds[0]) == 1, 19);
    reap(first, 20);

    // Raise a queued child above the running parent. It must make progress
    // without a voluntary yield from the parent.
    let second = fifo_child(fds);
    let higher = 60i32;
    check(
        sys(118, second as usize, (&raw const higher) as usize, 0, 0) == 0,
        21,
    );
    busy_for_three_quanta();
    check(ready_byte(fds[0]) == 1, 22);
    reap(second, 23);

    check(policy(tid, 0x4000_0001, 40) == 0, 24);
    let child = sys(220, 17, 0, 0, 0);
    if child == 0 {
        check(priority(0) == 0 && sys(120, 0, 0, 0, 0) == 0, 25);
        finish(0);
    }
    check(child > 0 && policy(tid, 0, 0) == 0, 26);
    reap(child, 27);
    let message = b"RV affinity, FIFO priority, fork reset and dispatch order verified\n";
    check(
        sys(64, 1, message.as_ptr() as usize, message.len(), 0) == message.len() as isize,
        28,
    );
    finish(0)
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo<'_>) -> ! {
    finish(99)
}
