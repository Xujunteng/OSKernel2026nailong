// SPDX-License-Identifier: GPL-3.0-only
//! Check wait4 after a child reads then branches to the same anonymous NX page.
#![no_main]
#![no_std]

use core::arch::asm;

const SIGCHLD: usize = 17;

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
        exit(step)
    }
}

fn wait_for(child: isize, expected_status: i32) {
    let mut status = -1;
    check(child > 0, 3);
    check(
        sys(
            260,
            [child as usize, (&raw mut status) as usize, 0, 0, 0, 0],
        ) == child,
        4,
    );
    check(status == expected_status, 5);
}

const PAGE: usize = 4096;

#[unsafe(no_mangle)]
extern "C" fn _start() -> ! {
    let page = sys(222, [0, PAGE, 3, 0x22, usize::MAX, 0]);
    check(page > 0, 1);
    let pid = sys(220, [SIGCHLD, 0, 0, 0, 0, 0]);
    if pid == 0 {
        unsafe { asm!("ld.w $zero, {0}, 0", "jirl $zero, {0}, 0", in(reg) page, options(noreturn)) }
    }
    wait_for(pid, 11);
    let s = b"NX read+jump wait4 SIGSEGV verified\n";
    sys(64, [1, s.as_ptr() as usize, s.len(), 0, 0, 0]);
    exit(0)
}
#[panic_handler]
fn panic(_: &core::panic::PanicInfo<'_>) -> ! {
    exit(20)
}
