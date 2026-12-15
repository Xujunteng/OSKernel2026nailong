// SPDX-License-Identifier: GPL-3.0-only
//! Exercise repeated stack I/O, page transitions and slow-path errors.
#![no_main]
#![no_std]

use core::arch::asm;

fn call(nr: usize, [a, b, c, d, e, f]: [usize; 6]) -> isize {
    let ret;
    unsafe {
        asm!("syscall 0", in("$a7") nr, inlateout("$a0") a => ret,
             in("$a1") b, in("$a2") c, in("$a3") d, in("$a4") e, in("$a5") f,
             options(nostack))
    }
    ret
}

fn exit(code: usize) -> ! {
    call(93, [code, 0, 0, 0, 0, 0]);
    loop {
        core::hint::spin_loop();
    }
}

fn check(ok: bool, code: usize) {
    if !ok {
        exit(code)
    }
}

#[unsafe(no_mangle)]
extern "C" fn _start() -> ! {
    let path = c"/tmp/io-roundtrip";
    let open = |flags| {
        call(
            56,
            [
                (-100isize) as usize,
                path.as_ptr() as usize,
                flags,
                0o600,
                0,
                0,
            ],
        )
    };
    let fd = open(0o1102);
    check(fd >= 0, 1);
    let fd = fd as usize;
    let mut value = 0u64;
    let ptr = (&raw mut value) as usize;
    for i in 0..4096u64 {
        value = i ^ 0xabcd;
        core::hint::black_box(value);
        check(call(64, [fd, ptr, 8, 0, 0, 0]) == 8, 2);
    }
    check(call(62, [fd, 0, 1, 0, 0, 0]) == 32768, 3);
    check(call(62, [fd, 0, 0, 0, 0, 0]) == 0, 4);
    check(call(63, [fd, usize::MAX, 8, 0, 0, 0]) == -14, 5);
    check(call(62, [fd, 0, 1, 0, 0, 0]) == 0, 6);
    for i in 0..4096u64 {
        check(call(63, [fd, ptr, 8, 0, 0, 0]) == 8, 7);
        check(value == (i ^ 0xabcd), 8);
    }
    check(call(63, [fd, ptr, 8, 0, 0, 0]) == 0, 9);
    let ro = open(0);
    check(ro >= 0, 10);
    check(call(64, [ro as usize, ptr, 8, 0, 0, 0]) == -9, 11);
    check(
        call(63, [ro as usize, ptr, 8, 0, 0, 0]) == 8 && value == 0xabcd,
        12,
    );
    let dev = |path: &core::ffi::CStr, mode| {
        let fd = call(
            56,
            [(-100isize) as usize, path.as_ptr() as usize, mode, 0, 0, 0],
        );
        check(fd >= 0, 13);
        fd as usize
    };
    let zero = dev(c"/dev/zero", 0);
    let null = dev(c"/dev/null", 2);
    for _ in 0..256 {
        value = u64::MAX;
        check(
            call(64, [null, ptr, 8, 0, 0, 0]) == 8 && value == u64::MAX,
            14,
        );
        check(call(63, [zero, ptr, 8, 0, 0, 0]) == 8 && value == 0, 15);
    }
    check(call(64, [zero, ptr, 1, 0, 0, 0]) == -9, 16);
    check(call(63, [null, ptr, 1, 0, 0, 0]) == 0, 17);
    check(call(63, [zero, usize::MAX, 1, 0, 0, 0]) == -14, 18);
    check(call(64, [null, usize::MAX, 1, 0, 0, 0]) == -14, 19);
    let msg = b"LA resident file I/O verified\n";
    call(64, [1, msg.as_ptr() as usize, msg.len(), 0, 0, 0]);
    exit(0)
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo<'_>) -> ! {
    exit(100)
}
