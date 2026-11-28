// SPDX-License-Identifier: GPL-3.0-only
//! Synthetic Linux syscall probe for both disk-suite kernels.
#![no_std]
#![no_main]

use core::arch::asm;

fn syscall(id: usize, [a, b, c, d, e]: [usize; 5]) -> isize {
    let result;
    // SAFETY: the probe uses the Linux userspace syscall ABI. The five
    // arguments, including any user pointers, are validated by the guest.
    unsafe {
        #[cfg(target_arch = "riscv64")]
        asm!("ecall", in("a7") id, inlateout("a0") a => result,
             in("a1") b, in("a2") c, in("a3") d, in("a4") e, options(nostack));
        #[cfg(target_arch = "loongarch64")]
        asm!("syscall 0", in("$a7") id, inlateout("$a0") a => result,
             in("$a1") b, in("$a2") c, in("$a3") d, in("$a4") e, options(nostack));
    }
    result
}

fn finish(code: usize) -> ! {
    syscall(93, [code, 0, 0, 0, 0]);
    loop {
        core::hint::spin_loop();
    }
}

fn expect(actual: isize, wanted: isize, step: usize) {
    if actual != wanted {
        finish(step);
    }
}

#[unsafe(no_mangle)]
extern "C" fn _start() -> ! {
    let cwd = -100isize as usize;
    let mut missing_stat = [0u64; 16];
    expect(
        syscall(
            79,
            [
                cwd,
                c"/etc/busybox.conf".as_ptr() as usize,
                missing_stat.as_mut_ptr() as usize,
                0,
                0,
            ],
        ),
        -2,
        19,
    );
    let null = syscall(56, [cwd, c"/dev/null".as_ptr() as usize, 2, 0, 0]);
    if null < 0 {
        finish(20);
    }
    let null = null as usize;
    let mut byte = b'x';
    expect(
        syscall(63, [null, &mut byte as *mut u8 as usize, 1, 0, 0]),
        0,
        21,
    );
    expect(
        syscall(64, [null, &byte as *const u8 as usize, 1, 0, 0]),
        1,
        22,
    );
    expect(syscall(57, [null, 0, 0, 0, 0]), 0, 23);
    let zero = syscall(56, [cwd, c"/dev/zero".as_ptr() as usize, 2, 0, 0]);
    if zero < 0 {
        finish(24);
    }
    let zero = zero as usize;
    let mut zeros = [0xaau8; 16];
    expect(
        syscall(63, [zero, zeros.as_mut_ptr() as usize, zeros.len(), 0, 0]),
        16,
        25,
    );
    if zeros != [0; 16] {
        finish(26);
    }
    expect(
        syscall(64, [zero, zeros.as_mut_ptr() as usize, zeros.len(), 0, 0]),
        16,
        27,
    );
    expect(syscall(62, [zero, 12, 0, 0, 0]), 0, 28);
    let mut zero_stat = [0u64; 16];
    expect(
        syscall(80, [zero, zero_stat.as_mut_ptr() as usize, 0, 0, 0]),
        0,
        29,
    );
    expect(zero_stat[4] as isize, 0x105, 30);
    expect(syscall(57, [zero, 0, 0, 0, 0]), 0, 31);
    let old = c"probe-old".as_ptr() as usize;
    let new = c"probe-new".as_ptr() as usize;
    let fd = syscall(56, [cwd, old, 0o102, 0o600, 0]);
    if fd < 0 {
        finish(1);
    }
    let fd = fd as usize;
    let source = [
        [b"abc".as_ptr() as usize, 3],
        [b"defg".as_ptr() as usize, 4],
    ];
    expect(syscall(62, [fd, 27, 0, 0, 0]), 27, 2);
    expect(
        syscall(70, [fd, source.as_ptr() as usize, 2, 4094, 0]),
        7,
        3,
    );
    expect(syscall(82, [fd, 0, 0, 0, 0]), 0, 4);
    let timestamps = [1_650_000_000i64, 123, 0, (1 << 30) - 1];
    expect(
        syscall(88, [cwd, old, timestamps.as_ptr() as usize, 0, 0]),
        0,
        14,
    );
    let mut stat = [0u64; 16];
    expect(
        syscall(80, [fd, stat.as_mut_ptr() as usize, 0, 0, 0]),
        0,
        15,
    );
    expect(stat[9] as isize, 1_650_000_000, 16);
    expect(stat[10] as isize, 123, 17);
    if stat[11] < stat[9] || stat[12] >= 1_000_000_000 || stat[13..15] != stat[11..13] {
        finish(18);
    }

    expect(syscall(276, [cwd, old, cwd, new, 1]), 0, 5);
    expect(syscall(56, [cwd, old, 0, 0, 0]), -2, 6);
    expect(syscall(35, [cwd, new, 0, 0, 0]), 0, 7);
    let mut first = [0; 2];
    let mut second = [0; 5];
    let output = [
        [first.as_mut_ptr() as usize, 2],
        [second.as_mut_ptr() as usize, 5],
    ];
    expect(
        syscall(69, [fd, output.as_ptr() as usize, 2, 4094, 0]),
        7,
        8,
    );
    if &first != b"ab" || &second != b"cdefg" {
        finish(9);
    }
    expect(syscall(62, [fd, 0, 1, 0, 0]), 27, 10);
    expect(syscall(57, [fd, 0, 0, 0, 0]), 0, 11);
    let marker = b"C VFS probe verified bytes and offset\n";
    expect(
        syscall(64, [1, marker.as_ptr() as usize, marker.len(), 0, 0]),
        marker.len() as isize,
        12,
    );
    finish(0)
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo<'_>) -> ! {
    finish(13)
}
