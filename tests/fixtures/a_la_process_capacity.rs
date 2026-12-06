// SPDX-License-Identifier: GPL-3.0-only
//! Hold the process table full, check EAGAIN, then reap and reuse its slots.
#![no_main]
#![no_std]

use core::arch::asm;

#[cfg(low_ram)]
const CHILDREN: usize = 7;
#[cfg(not(low_ram))]
const CHILDREN: usize = 415;

fn syscall(id: usize, [a, b, c, d, e, f]: [usize; 6]) -> isize {
    let result;
    unsafe {
        asm!("syscall 0", in("$a7") id, inlateout("$a0") a => result,
             in("$a1") b, in("$a2") c, in("$a3") d, in("$a4") e,
             in("$a5") f, options(nostack));
    }
    result
}

fn exit(status: usize) -> ! {
    syscall(93, [status, 0, 0, 0, 0, 0]);
    loop {
        core::hint::spin_loop();
    }
}

fn check(condition: bool, status: usize) {
    if !condition {
        exit(status);
    }
}

fn fill_and_reap() {
    let mut pipe = [-1i32; 2];
    check(
        syscall(59, [pipe.as_mut_ptr() as usize, 0, 0, 0, 0, 0]) == 0,
        1,
    );
    let [read, write] = pipe.map(|fd| fd as usize);
    let shared = syscall(222, [0, 4096, 3, 0x21, usize::MAX, 0]);
    check(shared > 0, 2);
    let shared = shared as *mut u8;
    unsafe { shared.write_volatile(42) };
    let mut pids = [0; CHILDREN];
    for pid in &mut pids {
        *pid = syscall(220, [17, 0, 0, 0, 0, 0]);
        if *pid == 0 {
            check(syscall(57, [write, 0, 0, 0, 0, 0]) == 0, 3);
            let mut byte = 0u8;
            // The final writer closes only after the table is full.
            check(
                syscall(63, [read, (&raw mut byte) as usize, 1, 0, 0, 0]) == 0,
                4,
            );
            check(unsafe { shared.read_volatile() } == 42, 5);
            exit(0);
        }
        check(*pid > 0, 6);
    }
    check(syscall(220, [17, 0, 0, 0, 0, 0]) == -11, 7);
    check(syscall(57, [read, 0, 0, 0, 0, 0]) == 0, 8);
    check(syscall(57, [write, 0, 0, 0, 0, 0]) == 0, 9);
    for pid in pids {
        let mut status = -1i32;
        let reaped = syscall(260, [pid as usize, (&raw mut status) as usize, 0, 0, 0, 0]);
        check(reaped == pid && status == 0, 10);
    }
    check(syscall(215, [shared as usize, 4096, 0, 0, 0, 0]) == 0, 11);
}

#[unsafe(no_mangle)]
extern "C" fn _start() -> ! {
    fill_and_reap();
    fill_and_reap();
    let line = b"LA process slots filled, reaped and reused\n";
    check(
        syscall(64, [1, line.as_ptr() as usize, line.len(), 0, 0, 0]) == line.len() as isize,
        12,
    );
    exit(0)
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo<'_>) -> ! {
    exit(13)
}
