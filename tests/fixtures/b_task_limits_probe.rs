// SPDX-License-Identifier: GPL-3.0-only
//! RV disk suite concurrent process/thread capacity, EAGAIN and slot reuse.
#![no_std]
#![no_main]

use core::arch::{asm, global_asm};
use core::sync::atomic::{AtomicI32, AtomicU32, Ordering::SeqCst};

// Mirror the RV disk-suite stack budget in task/disk_suite/process.rs.
// Keep the first excess creation and post-reap slot reuse checks below.
const TASKS: usize = (32 << 20) / (64 << 10);
// One suite root and its blocked thread occupy the other two task slots.
const FORK_CHILDREN: usize = TASKS - 2;
// A single process can use the same budget for threads.
const WORKERS: usize = TASKS - 1;
const EAGAIN: isize = -11;
const STACK_BYTES: usize = 1024;
const THREAD_FLAGS: usize = 0x1_0f00 | 0x10_0000 | 0x20_0000; // sharing, PARENT_SETTID, CHILD_CLEARTID
static TIDS: [AtomicI32; WORKERS + 1] = [const { AtomicI32::new(0) }; WORKERS + 1];
static GATE: AtomicU32 = AtomicU32::new(0);
#[repr(align(16))]
struct Stacks([u8; STACK_BYTES * (WORKERS + 1)]);
static mut STACKS: Stacks = Stacks([0; STACK_BYTES * (WORKERS + 1)]);

fn sys(id: usize, args: [usize; 4]) -> isize {
    let result: isize;
    // SAFETY: bare RV64 syscall, with pointers into live userspace buffers.
    unsafe {
        asm!("ecall", in("a7") id, inlateout("a0") args[0] => result, in("a1") args[1],
             in("a2") args[2], in("a3") args[3], in("a4") 0usize, in("a5") 0usize, options(nostack));
    }
    result
}
fn exit(syscall: usize, code: usize) -> ! {
    sys(syscall, [code, 0, 0, 0]);
    loop {
        core::hint::spin_loop()
    }
}
fn check(ok: bool, step: usize) {
    if !ok {
        exit(94, step)
    }
}

global_asm!(
    ".balign 4",
    ".globl spawn",
    "spawn:",
    "li a7, 220",
    "ecall",
    "beqz a0, worker",
    "ret"
);
unsafe extern "C" {
    fn spawn(flags: usize, sp: usize, ptid: usize, tls: usize, ctid: usize) -> isize;
}
fn start(i: usize) -> isize {
    let tid_word = TIDS[i].as_ptr() as usize;
    // SAFETY: each worker has a disjoint aligned stack and a permanent TID word.
    unsafe {
        let top = (&raw mut STACKS.0 as *mut u8).add((i + 1) * STACK_BYTES);
        spawn(THREAD_FLAGS, top as usize, tid_word, 0, tid_word)
    }
}
#[unsafe(no_mangle)]
extern "C" fn worker() -> ! {
    while GATE.load(SeqCst) == 0 {
        let ret = sys(98, [GATE.as_ptr() as usize, 128, 0, 0]);
        check(matches!(ret, 0 | EAGAIN | -4), 1);
    }
    exit(93, 0)
}
fn join(i: usize) {
    while TIDS[i].load(SeqCst) != 0 {
        sys(124, [0; 4]);
    }
}

fn process_budget() {
    let mut pipe = [0i32; 2];
    check(sys(59, [pipe.as_mut_ptr() as usize, 0, 0, 0]) == 0, 2);
    let mut children = [0usize; FORK_CHILDREN];
    for pid in &mut children {
        let child = sys(220, [17, 0, 0, 0]);
        check(child >= 0, 3);
        if child == 0 {
            let mut byte = 0u8;
            check(
                sys(63, [pipe[0] as usize, &raw mut byte as usize, 1, 0]) == 1,
                4,
            );
            exit(93, 0);
        }
        *pid = child as usize;
    }
    check(sys(220, [17, 0, 0, 0]) == EAGAIN, 5);
    fn reap(pid: usize) {
        let mut status = -1i32;
        check(
            sys(260, [pid, &raw mut status as usize, 0, 0]) == pid as isize && status == 0,
            7,
        );
    }
    // Release all readers first, since the wake order need not match PID order.
    let bytes = [1u8; FORK_CHILDREN];
    check(
        sys(
            64,
            [pipe[1] as usize, bytes.as_ptr() as usize, bytes.len(), 0],
        ) == bytes.len() as isize,
        8,
    );
    for pid in children {
        reap(pid);
    }
    let reused = sys(220, [17, 0, 0, 0]);
    check(reused >= 0, 10);
    if reused == 0 {
        exit(93, 0);
    }
    reap(reused as usize);
    for fd in pipe {
        check(sys(57, [fd as usize, 0, 0, 0]) == 0, 12);
    }
}

#[unsafe(no_mangle)]
extern "C" fn _start() -> ! {
    check(start(0) > 0, 13);
    process_budget();
    for i in 1..WORKERS {
        check(start(i) > 0, 14);
    }
    check(start(WORKERS) == EAGAIN, 15);
    GATE.store(1, SeqCst);
    check(sys(98, [GATE.as_ptr() as usize, 129, WORKERS, 0]) >= 0, 16);
    for i in 0..WORKERS {
        join(i);
    }
    check(start(0) > 0, 17);
    join(0);
    let msg = b"concurrent fork and thread limits, EAGAIN and slot reuse verified\n";
    check(
        sys(64, [1, msg.as_ptr() as usize, msg.len(), 0]) == msg.len() as isize,
        18,
    );
    exit(93, 0)
}
#[panic_handler]
fn panic(_: &core::panic::PanicInfo<'_>) -> ! {
    exit(94, 19)
}
