// SPDX-License-Identifier: GPL-3.0-only
//! Exercise Linux futex mask selection, requeue, and relative and absolute timeouts on RV64 and LoongArch64.
#![no_std]
#![no_main]

use core::arch::asm;

const FUTEX: usize = 98;
const WAIT: usize = 0;
const WAKE: usize = 1;
const REQUEUE: usize = 3;
const WAIT_BITSET: usize = 9;
const WAKE_BITSET: usize = 10;
const PRIVATE: usize = 128;
const CLOCK_REALTIME: usize = 256;
const SECOND: u64 = 1_000_000_000;

fn sys(id: usize, [a, b, c, d, e, f]: [usize; 6]) -> isize {
    let result;
    // SAFETY: the kernel validates userspace addresses passed through the target syscall ABI.
    unsafe {
        #[cfg(target_arch = "riscv64")]
        asm!("ecall", in("a7") id, inlateout("a0") a => result, in("a1") b,
             in("a2") c, in("a3") d, in("a4") e, in("a5") f, options(nostack));
        #[cfg(target_arch = "loongarch64")]
        asm!("syscall 0", in("$a7") id, inlateout("$a0") a => result, in("$a1") b,
             in("$a2") c, in("$a3") d, in("$a4") e, in("$a5") f, options(nostack));
    }
    result
}

fn exit(code: usize) -> ! {
    sys(93, [code, 0, 0, 0, 0, 0]);
    loop {
        core::hint::spin_loop()
    }
}
fn check(ok: bool, code: usize) {
    if !ok {
        exit(code);
    }
}

fn now(clock: usize) -> u64 {
    let mut ts = [0u64; 2];
    check(
        sys(113, [clock, ts.as_mut_ptr() as usize, 0, 0, 0, 0]) == 0,
        1,
    );
    ts[0] * SECOND + ts[1]
}

fn timespec(ns: u64) -> [u64; 2] {
    [ns / SECOND, ns % SECOND]
}

/// Each child enters on a distinct gate. Requeue's return count proves it
/// is actually asleep before the parent attempts a selective wake.
fn park(gate: usize, queue: usize, op: usize, mask: u32) -> isize {
    let pid = sys(220, [17, 0, 0, 0, 0, 0]); // fork with SIGCHLD
    check(pid >= 0, 2);
    if pid == 0 {
        let limit = if op == WAIT {
            [3, 0]
        } else {
            timespec(now(1) + 3 * SECOND)
        };
        let result = sys(
            FUTEX,
            [gate, op, 0, limit.as_ptr() as usize, 0, mask as usize],
        );
        exit(if result == 0 { 0 } else { 3 });
    }
    let stop = now(1) + 2 * SECOND;
    loop {
        match sys(FUTEX, [gate, REQUEUE, 0, 1, queue, 0]) {
            1 => return pid,
            0 => {
                check(now(1) < stop, 4);
                sys(124, [0; 6]); // sched_yield
            }
            _ => exit(5),
        }
    }
}

fn join(pid: isize) {
    let mut status = -1i32;
    check(
        sys(260, [pid as usize, &raw mut status as usize, 0, 0, 0, 0]) == pid && status == 0,
        6,
    );
}

/// Legacy futex(2) tests the signed wake count after waking a matching
/// waiter. REQUEUE uses its own wake count, where zero has its usual meaning.
#[cfg(target_arch = "loongarch64")]
fn legacy_wake_counts(queue: usize) {
    for op in [WAKE, WAKE_BITSET] {
        for count in [0, usize::MAX] {
            let a = park(queue + 4, queue, WAIT_BITSET, 1);
            let b = park(queue + 8, queue, WAIT_BITSET, 1);
            check(sys(FUTEX, [queue, REQUEUE, 0, 0, queue + 12, 0]) == 0, 23);
            if op == WAKE_BITSET {
                check(sys(FUTEX, [queue, op, count, 0, 0, 2]) == 0, 24);
            }
            check(sys(FUTEX, [queue, op, count, 0, 0, 1]) == 1, 25);
            check(sys(FUTEX, [queue, WAKE, 2, 0, 0, 0]) == 1, 26);
            join(a);
            join(b);
            check(sys(FUTEX, [queue, op, count, 0, 0, 1]) == 0, 27);
        }
    }
}

#[unsafe(no_mangle)]
extern "C" fn _start() -> ! {
    let page = sys(222, [0, 4096, 3, 0x21, usize::MAX, 0]); // shared, anonymous
    check(page > 0, 7);
    let queue = page as usize;

    check(
        sys(FUTEX, [queue, WAIT_BITSET | PRIVATE, 0, 0, 0, 0]) == -22,
        8,
    );
    check(
        sys(FUTEX, [queue, WAKE_BITSET | PRIVATE, 1, 0, 0, 0]) == -22,
        9,
    );
    check(
        sys(FUTEX, [queue, WAIT_BITSET | PRIVATE, 1, 0, 0, 1]) == -11,
        10,
    );

    // Linux copies a supplied wait deadline before checking the wait mask.
    let valid = [0i64, 0];
    let invalid = [0i64, -1];
    for (timeout, error) in [
        (usize::MAX, -14),
        (invalid.as_ptr() as usize, -22),
        (valid.as_ptr() as usize, -22),
    ] {
        check(
            sys(FUTEX, [queue, WAIT_BITSET, 0, timeout, 0, 0]) == error,
            20,
        );
    }

    let first = park(queue + 4, queue, WAIT_BITSET, 1);
    let second = park(queue + 8, queue, WAIT_BITSET, 6);
    check(sys(FUTEX, [queue, WAKE_BITSET, 2, 0, 0, 8]) == 0, 11);
    check(sys(FUTEX, [queue, WAKE_BITSET, 2, 0, 0, 2]) == 1, 12);
    join(second);
    check(sys(FUTEX, [queue, WAKE, 2, 0, 0, 0]) == 1, 13);
    join(first);

    let plain = park(queue + 4, queue, WAIT, 0);
    check(sys(FUTEX, [queue, WAKE_BITSET, 1, 0, 0, 1 << 31]) == 1, 14);
    join(plain);

    for (clock, flag) in [(1, 0), (0, CLOCK_REALTIME)] {
        let op = WAIT_BITSET | PRIVATE | flag;
        let past = timespec(now(clock).saturating_sub(1));
        check(
            sys(FUTEX, [queue, op, 0, past.as_ptr() as usize, 0, 1]) == -110,
            15,
        );
        let deadline = now(clock) + 20_000_000;
        let future = timespec(deadline);
        check(
            sys(FUTEX, [queue, op, 0, future.as_ptr() as usize, 0, 1]) == -110,
            16,
        );
        check(now(clock) >= deadline, 17);
    }
    #[cfg(target_arch = "loongarch64")]
    legacy_wake_counts(queue);

    let start = now(1);
    let duration = 20_000_000;
    let relative = timespec(duration);
    check(
        sys(
            FUTEX,
            [queue, WAIT | PRIVATE, 0, relative.as_ptr() as usize, 0, 0],
        ) == -110,
        21,
    );
    check(now(1) >= start + duration, 22);

    let msg = b"futex masks, requeue, relative and absolute deadlines verified\n";
    check(
        sys(64, [1, msg.as_ptr() as usize, msg.len(), 0, 0, 0]) == msg.len() as isize,
        18,
    );
    exit(0)
}
#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    exit(19)
}
