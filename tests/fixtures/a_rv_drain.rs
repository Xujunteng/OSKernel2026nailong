// SPDX-License-Identifier: GPL-3.0-only
//! Only the exiting root holds the pipe writer. Its grandchildren must
//! see EOF before their parent can wait for them and report success.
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

fn reap(pid: isize, step: usize) {
    let mut status = -1i32;
    check(
        sys(260, pid as usize, (&raw mut status) as usize, 0, 0) == pid && status == 0,
        step,
    );
}

fn pipe() -> [i32; 2] {
    let mut fds = [-1; 2];
    check(sys(59, fds.as_mut_ptr() as usize, 0, 0, 0) == 0, 2);
    fds
}

#[unsafe(no_mangle)]
extern "C" fn _start() -> ! {
    let gate = pipe();
    let ready = pipe();
    let mut byte = 0u8;
    let ptr = (&raw mut byte) as usize;
    let parent = sys(220, 17, 0, 0, 0);
    check(parent >= 0, 3);
    if parent > 0 {
        check(sys(63, ready[0] as usize, ptr, 1, 0) == 1, 4);
        finish(0);
    }
    check(sys(57, gate[1] as usize, 0, 0, 0) == 0, 5);
    let mut workers = [0; 16];
    for pid in &mut workers {
        *pid = sys(220, 17, 0, 0, 0);
        check(*pid >= 0, 6);
        if *pid == 0 {
            check(sys(63, gate[0] as usize, ptr, 1, 0) == 0, 7);
            finish(0);
        }
    }
    check(sys(64, ready[1] as usize, ptr, 1, 0) == 1, 8);
    for pid in workers {
        reap(pid, 9);
    }
    let marker = b"RV background parent reaped all 16 children after root exit\n";
    sys(64, 1, marker.as_ptr() as usize, marker.len(), 0);
    finish(0);
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo<'_>) -> ! {
    finish(99)
}
