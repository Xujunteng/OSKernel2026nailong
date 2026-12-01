// SPDX-License-Identifier: GPL-3.0-only
//! Verify RV Linux page residency through frame counts and real memory accesses.
#![no_std]
#![no_main]

use core::arch::asm;
const PAGE: usize = 4096;

fn sys(number: usize, [a, b, c, d, e, f]: [usize; 6]) -> isize {
    let result;
    // SAFETY: use the raw RV64 syscall registers, with live user buffers.
    unsafe {
        asm!("ecall", in("a7") number, inlateout("a0") a => result, in("a1") b,
             in("a2") c, in("a3") d, in("a4") e, in("a5") f, options(nostack));
    }
    result
}
fn finish(code: usize) -> ! {
    sys(93, [code, 0, 0, 0, 0, 0]);
    loop {
        core::hint::spin_loop();
    }
}
fn check(ok: bool, step: usize) {
    if !ok {
        finish(step);
    }
}

fn lock(id: usize, address: usize, len: usize) -> isize {
    sys(id, [address, len, 0, 0, 0, 0])
}

fn free_pages() -> usize {
    let mut info = [0usize; 14];
    check(
        sys(179, [info.as_mut_ptr() as usize, 0, 0, 0, 0, 0]) == 0,
        1,
    );
    check(info[13] as u32 == PAGE as u32, 2);
    info[5]
}

#[unsafe(no_mangle)]
extern "C" fn _start() -> ! {
    let page = sys(222, [0, 4 * PAGE, 3, 0x22, usize::MAX, 0]);
    check(page > 0, 3);
    let base = page as usize;
    let last = base + 3 * PAGE;
    let free = free_pages();
    check(lock(229, base, 2 * PAGE) == 0, 4);
    check(lock(228, base + PAGE - 1, 2) == 0, 5);
    check(free_pages() + 2 == free, 6);
    check(lock(228, base + 1, 30) == 0 && free_pages() + 2 == free, 7);
    // SAFETY: the mapping is live, private and writable.
    unsafe {
        (base as *mut u8).write_volatile(17);
    }

    let child = sys(220, [17, 0, 0, 0, 0, 0]);
    if child == 0 {
        let before = free_pages();
        check(lock(228, base, 1) == 0 && free_pages() + 1 == before, 8);
        // SAFETY: the observed byte is in the child's own mapping.
        unsafe {
            check((base as *const u8).read_volatile() == 17, 9);
            (base as *mut u8).write_volatile(42);
        }
        finish(0);
    }
    let mut status = -1i32;
    check(
        child > 0
            && sys(
                260,
                [child as usize, (&raw mut status) as usize, 0, 0, 0, 0],
            ) == child
            && status == 0,
        10,
    );
    // SAFETY: the parent still owns its original mapping.
    unsafe {
        check((base as *const u8).read_volatile() == 17, 11);
    }

    check(
        sys(226, [last, PAGE, 1, 0, 0, 0]) == 0 && lock(228, last, 1) == 0,
        12,
    );
    check(sys(163, [7, last, 0, 0, 0, 0]) == -14, 13);
    check(sys(226, [last, PAGE, 0, 0, 0, 0]) == 0, 14);
    check(lock(228, last, 1) == -12 && lock(229, last, 1) == 0, 15);
    check(sys(215, [last, PAGE, 0, 0, 0, 0]) == 0, 16);
    check(
        lock(228, last - PAGE, 2 * PAGE) == -12 && lock(229, last, 1) == -12,
        17,
    );
    check(
        lock(228, 1 << 38, 1) == -12 && lock(228, usize::MAX, 3) == -22,
        18,
    );
    check(lock(229, base, PAGE) == 0, 19);
    check(
        sys(215, [base, 3 * PAGE, 0, 0, 0, 0]) == 0 && free_pages() == free,
        20,
    );

    let name = b"/b_rv_mlock_probe\0";
    let fd = sys(
        56,
        [(-100isize) as usize, name.as_ptr() as usize, 0, 0, 0, 0],
    );
    check(fd >= 0, 21);
    let eof = sys(222, [0, PAGE, 1, 2, fd as usize, 32 << 20]);
    check(
        eof > 0 && lock(228, eof as usize, 1) == -12 && lock(229, eof as usize, 1) == 0,
        22,
    );
    check(sys(215, [eof as usize, PAGE, 0, 0, 0, 0]) == 0, 23);
    let message = b"RV resident pages and fork isolation verified\n";
    check(
        sys(64, [1, message.as_ptr() as usize, message.len(), 0, 0, 0]) == message.len() as isize,
        24,
    );
    finish(0)
}
#[panic_handler]
fn panic(_: &core::panic::PanicInfo<'_>) -> ! {
    finish(99)
}
