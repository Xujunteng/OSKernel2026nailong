// SPDX-License-Identifier: GPL-3.0-only
//! Exercise RV and LA Linux process, thread and reaped-child CPU accounting.
#![no_std]
#![no_main]

use core::arch::{asm, global_asm};
use core::sync::atomic::{AtomicI32, AtomicU64, Ordering::SeqCst};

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

fn usage(who: usize) -> [u64; 2] {
    let mut buf = [u64::MAX; 19];
    check(
        sys(165, [who, buf.as_mut_ptr() as usize, 0, 0, 0, 0]) == 0,
        1,
    );
    check(
        buf[1] < 1_000_000 && buf[3] < 1_000_000 && buf[18] == u64::MAX,
        2,
    );
    [buf[0] * 1_000_000 + buf[1], buf[2] * 1_000_000 + buf[3]]
}

// Accumulate a measurable *user* interval, with occasional sampling traps.
fn burn() -> [u64; 2] {
    let start = usage(1);
    loop {
        for _ in 0..10_000 {
            core::hint::spin_loop();
        }
        let now = usage(1);
        if now[0] >= start[0] + 20_000 {
            return now;
        }
    }
}

static CLEAR_TID: AtomicI32 = AtomicI32::new(1);
static WORKER_US: AtomicU64 = AtomicU64::new(0);
#[cfg(target_arch = "riscv64")]
global_asm!(
    ".balign 4",
    ".globl start_worker",
    "start_worker:",
    "li a7, 220",
    "ecall",
    "beqz a0, worker",
    "ret",
);
#[cfg(target_arch = "loongarch64")]
global_asm!(
    ".globl start_worker",
    "start_worker:",
    // Move the wrapper's (tls, ctid) into the LA syscall's (ctid, tls).
    "move $t0, $a3",
    "move $a3, $a4",
    "move $a4, $t0",
    "li.d $a7, 220",
    "syscall 0",
    "beqz $a0, worker",
    "jr $ra",
);
unsafe extern "C" {
    fn start_worker(flags: usize, stack: usize, ptid: usize, tls: usize, ctid: usize) -> isize;
}

#[unsafe(no_mangle)]
extern "C" fn worker() -> ! {
    WORKER_US.store(burn()[0], SeqCst);
    finish(93, 0)
}

#[unsafe(no_mangle)]
extern "C" fn _start() -> ! {
    check(
        sys(165, [2, 0, 0, 0, 0, 0]) == -22 && sys(165, [0, 0, 0, 0, 0, 0]) == -14,
        3,
    );
    check(usage(usize::MAX) == [0, 0], 4);
    let stack = sys(222, [0, 16_384, 3, 0x22, usize::MAX, 0]);
    check(stack > 0, 5);
    // SAFETY: mmap supplied a dedicated aligned stack; CLONE_CHILD_CLEARTID is
    // directed to the shared atomic. The assembly child starts a new function.
    let tid = unsafe {
        start_worker(
            0x21_0f00,
            stack as usize + 16_384,
            0,
            0,
            CLEAR_TID.as_ptr() as usize,
        )
    };
    check(tid > 0, 6);
    while CLEAR_TID.load(SeqCst) != 0 {
        sys(124, [0; 6]);
    }
    let worker_us = WORKER_US.load(SeqCst);
    let own = usage(1);
    let group = usage(0);
    check(
        worker_us >= 20_000 && group[0] + 1 >= own[0] + worker_us && group[1] > 0,
        7,
    );

    let child = sys(220, [17, 0, 0, 0, 0, 0]);
    check(child >= 0, 8);
    if child == 0 {
        check(usage(usize::MAX) == [0, 0], 9);
        burn();
        finish(93, 0)
    }
    check(usage(usize::MAX) == [0, 0], 10);
    let mut status = -1i32;
    check(
        sys(
            260,
            [child as usize, (&raw mut status) as usize, 0, 0, 0, 0],
        ) == child
            && status == 0,
        11,
    );
    let child_cpu = usage(usize::MAX);
    check(child_cpu[0] >= 20_000 && child_cpu[1] > 0, 12);
    #[cfg(target_arch = "riscv64")]
    let msg = b"RV thread, process and reaped-child CPU usage verified\n";
    #[cfg(target_arch = "loongarch64")]
    let msg = b"LA thread, process and reaped-child CPU usage verified\n";
    sys(64, [1, msg.as_ptr() as usize, msg.len(), 0, 0, 0]);
    finish(93, 0)
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo<'_>) -> ! {
    finish(94, 99)
}
