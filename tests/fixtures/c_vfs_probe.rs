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
