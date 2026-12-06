// SPDX-License-Identifier: GPL-3.0-only
//! RV64 Linux clock reads, absolute deadlines, and interrupted sleeps.
#![no_std]
#![no_main]
use core::arch::asm;
use core::sync::atomic::{AtomicUsize, Ordering};

fn sys(n: usize, a: usize, b: usize, c: usize, d: usize) -> isize {
    let result;
    // SAFETY: raw Linux RV64 syscall; all input and output objects are live.
    unsafe {
        asm!("ecall", in("a7") n, inlateout("a0") a => result,
             in("a1") b, in("a2") c, in("a3") d, in("a4") 0usize, in("a5") 0usize,
             options(nostack));
    }
    result
}

fn exit(code: usize) -> ! {
    sys(93, code, 0, 0, 0);
    loop {
        core::hint::spin_loop();
    }
}

fn check(condition: bool, step: usize) {
    if !condition {
        exit(step);
    }
}

type Timespec = [u64; 2];
const SECOND: u64 = 1_000_000_000;
fn read(id: usize) -> u64 {
    let mut ts = [0u64; 2];
    check(sys(113, id, ts.as_mut_ptr() as usize, 0, 0) == 0, 1);
    check(ts[1] < SECOND, 2);
    ts[0] * SECOND + ts[1]
}

fn spec(ns: u64) -> Timespec {
    [ns / SECOND, ns % SECOND]
}

fn sleep(id: usize, flags: usize, request: &Timespec, remaining: &mut Timespec) -> isize {
    sys(
        115,
        id,
        flags,
        request.as_ptr() as usize,
        remaining.as_mut_ptr() as usize,
    )
}

static SIGNALS: AtomicUsize = AtomicUsize::new(0);
extern "C" fn handler(_: usize) {
    SIGNALS.fetch_add(1, Ordering::Relaxed);
}

fn interrupted(absolute: bool) {
    let parent = sys(172, 0, 0, 0, 0) as usize;
    let child = sys(220, 17, 0, 0, 0);
    check(child >= 0, 14);
    if child == 0 {
        let delay = [0u64, 50_000_000];
        check(sys(101, delay.as_ptr() as usize, 0, 0, 0) == 0, 15);
        check(sys(129, parent, 10, 0, 0) == 0, 16);
        exit(0);
    }
    let delay = if absolute {
        spec(read(1) + 2 * SECOND)
    } else {
        [2, 0]
    };
    let mut remaining = [42, 42];
    let seen = SIGNALS.load(Ordering::Relaxed);
    check(
        sleep(1, absolute as usize, &delay, &mut remaining) == -4,
        17,
    );
    check(SIGNALS.load(Ordering::Relaxed) == seen + 1, 18);
    if absolute {
        check(remaining == [42, 42], 19);
    } else {
        check(
            remaining[0] < 2 && remaining[1] < SECOND && remaining != [0, 0],
            20,
        );
    }
    let mut status = -1i32;
    check(
        sys(260, child as usize, &raw mut status as usize, 0, 0) == child && status == 0,
        21,
    );
}

#[unsafe(no_mangle)]
extern "C" fn _start() -> ! {
    let wall = read(0);
    let mut tv = [0u64; 2];
    check(sys(169, tv.as_mut_ptr() as usize, 0, 0, 0) == 0, 3);
    let wall_us = tv[0] * 1_000_000 + tv[1];
    check(wall / 1000 <= wall_us && wall_us <= read(0) / 1000, 4);
    check(wall > read(1), 5);
    let mut remaining = [42, 42];
    for clock in [0, 1, 7] {
        let mut resolution = [0u64; 2];
        check(
            sys(114, clock, resolution.as_mut_ptr() as usize, 0, 0) == 0,
            6,
        );
        check(
            resolution[0] == 0 && (1..SECOND).contains(&resolution[1]),
            7,
        );
        let target = read(clock) + 2_000_000;
        check(
            sleep(clock, 1, &spec(target), &mut remaining) == 0 && read(clock) >= target,
            8,
        );
        check(
            sleep(clock, 1, &[0, 0], &mut remaining) == 0 && remaining == [42, 42],
            9,
        );
    }
    // The RV scheduler runs at 100 Hz; both coarse clocks expose its 10 ms quantum.
    const COARSE_TICK: u64 = 10_000_000;
    for (fine, coarse) in [(0, 5), (1, 6)] {
        let mut resolution = [0u64; 2];
        check(
            sys(114, coarse, resolution.as_mut_ptr() as usize, 0, 0) == 0,
            22,
        );
        check(resolution == [0, COARSE_TICK], 23);
        let before = read(fine);
        let value = read(coarse);
        let after = read(fine);
        check(
            value.is_multiple_of(COARSE_TICK)
                && before / COARSE_TICK * COARSE_TICK <= value
                && value <= after,
            24,
        );
        check(
            sys(114, coarse, 0, 0, 0) == 0 && sys(113, coarse, 0, 0, 0) == -14,
            25,
        );
        check(sleep(coarse, 0, &[0, 0], &mut remaining) == -95, 26);
    }
    let start = read(1);
    check(
        sleep(1, 0, &[0, 2_000_000], &mut remaining) == 0 && read(1) >= start + 2_000_000,
        10,
    );
    check(sys(114, 1, 0, 0, 0) == 0 && sys(113, 1, 0, 0, 0) == -14, 11);
    check(
        sys(114, 900, 0, 0, 0) == -22 && sleep(1, 0, &[0, SECOND], &mut remaining) == -22,
        12,
    );
    let action = [handler as *const () as usize, 0, 0];
    check(sys(134, 10, action.as_ptr() as usize, 0, 8) == 0, 13);
    interrupted(false);
    interrupted(true);
    let marker = b"RV clock sources, absolute deadlines and interrupted sleeps verified\n";
    sys(64, 1, marker.as_ptr() as usize, marker.len(), 0);
    exit(0)
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo<'_>) -> ! {
    exit(98)
}
