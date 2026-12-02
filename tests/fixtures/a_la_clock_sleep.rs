// SPDX-License-Identifier: GPL-3.0-only
//! Validate LoongArch clock_nanosleep from a real PLV3 process.
#![no_main]
#![no_std]

use core::arch::asm;
use core::sync::atomic::{AtomicBool, Ordering};

fn sys(id: usize, [a, b, c, d, e, f]: [usize; 6]) -> isize {
    let result;
    unsafe {
        asm!("syscall 0", in("$a7") id, inlateout("$a0") a => result,
             in("$a1") b, in("$a2") c, in("$a3") d, in("$a4") e, in("$a5") f,
             options(nostack));
    }
    result
}

fn exit(status: usize) -> ! {
    sys(93, [status, 0, 0, 0, 0, 0]);
    loop {
        core::hint::spin_loop();
    }
}

fn check(condition: bool, step: usize) {
    if !condition {
        exit(step);
    }
}

const NS: u64 = 1_000_000_000;
const MONO: usize = 1;
const REAL: usize = 0;
const BOOT: usize = 7;

fn now(clock: usize) -> u64 {
    let mut ts = [0u64; 2];
    check(
        sys(113, [clock, ts.as_mut_ptr() as usize, 0, 0, 0, 0]) == 0,
        1,
    );
    ts[0] * NS + ts[1]
}

fn sleep(clock: usize, absolute: usize, ns: u64, rem: usize) -> isize {
    let ts = [ns / NS, ns % NS];
    sys(115, [clock, absolute, ts.as_ptr() as usize, rem, 0, 0])
}

fn legacy_sleep(ns: u64) -> isize {
    let ts = [ns / NS, ns % NS];
    sys(101, [ts.as_ptr() as usize, 0, 0, 0, 0, 0])
}

static SIGNAL: AtomicBool = AtomicBool::new(false);

extern "C" fn got_signal(_: usize) {
    SIGNAL.store(true, Ordering::Relaxed);
}

fn interrupt(absolute: usize, bad_remaining: bool) {
    SIGNAL.store(false, Ordering::Relaxed);
    let action = [got_signal as *const () as usize, 0x1000_0000, 0];
    check(
        sys(134, [10, action.as_ptr() as usize, 0, 8, 0, 0]) == 0,
        20,
    );
    let parent = sys(172, [0; 6]) as usize;
    let child = sys(220, [17, 0, 0, 0, 0, 0]);
    check(child >= 0, 21);
    if child == 0 {
        check(legacy_sleep(12_000_000) == 0, 22);
        check(sys(129, [parent, 10, 0, 0, 0, 0]) == 0, 23);
        exit(0);
    }
    let mut rem = [88u64, 99u64];
    let request = 5 * NS + if absolute != 0 { now(MONO) } else { 0 };
    let dest = if bad_remaining {
        1
    } else {
        rem.as_mut_ptr() as usize
    };
    let expected = if bad_remaining && absolute == 0 {
        -14
    } else {
        -4
    };
    check(
        sleep(MONO, absolute, request, dest) == expected,
        24 + absolute,
    );
    check(SIGNAL.load(Ordering::Relaxed), 26);
    if absolute == 0 && !bad_remaining {
        let left = rem[0] * NS + rem[1];
        check(rem[1] < NS && left > 0 && left < 5 * NS, 27);
    } else {
        check(rem == [88, 99], 28);
    }
    let mut status = -1i32;
    check(
        sys(
            260,
            [child as usize, (&raw mut status) as usize, 0, 0, 0, 0],
        ) == child,
        29,
    );
    check(status == 0, 30);
}

#[unsafe(no_mangle)]
extern "C" fn _start() -> ! {
    let mut rem = [88u64, 99u64];
    let ptr = rem.as_mut_ptr() as usize;
    let before = now(MONO);
    check(sleep(REAL, 0, 4_000_000, ptr) == 0, 2);
    check(now(MONO) - before >= 4_000_000, 3);
    check(rem == [88, 99], 4);

    let before = now(MONO);
    check(sleep(MONO, 1, before + 3_000_000, ptr) == 0, 5);
    check(now(MONO) >= before + 3_000_000, 6);
    check(sleep(BOOT, 1, 1, 1) == 0, 7);
    let wall_deadline = now(REAL) + 30_000_000;
    check(sleep(REAL, 1, wall_deadline, 1) == 0, 8);
    check(now(REAL) >= wall_deadline, 13);
    check(sleep(99, 0, 0, 0) == -22, 9);
    check(sleep(4, 0, 0, 0) == -95, 10);
    check(sleep(3, 0, 0, 0) == -95, 14);
    check(sys(115, [MONO, 0, 0, 0, 0, 0]) == -14, 11);
    let invalid = [-1i64, 0];
    check(
        sys(115, [MONO, 0, invalid.as_ptr() as usize, 0, 0, 0]) == -22,
        12,
    );

    interrupt(0, false);
    interrupt(1, false);
    interrupt(0, true);
    let msg = b"LA clock_nanosleep deadlines and signal remainder verified\n";
    sys(64, [1, msg.as_ptr() as usize, msg.len(), 0, 0, 0]);
    exit(0);
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo<'_>) -> ! {
    exit(100)
}
