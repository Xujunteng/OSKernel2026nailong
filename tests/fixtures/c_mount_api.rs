// SPDX-License-Identifier: GPL-3.0-only
//! Mount API guest probe. Syscall helpers from the team c_vfs_probe.
#![no_std]
#![no_main]

use core::arch::asm;

fn syscall(id: usize, [a, b, c, d, e]: [usize; 5]) -> isize {
    syscall6(id, [a, b, c, d, e, 0])
}

fn syscall6(id: usize, [a, b, c, d, e, f]: [usize; 6]) -> isize {
    let result;
    // SAFETY: the probe uses the Linux userspace syscall ABI. Arguments,
    // including any user pointers, are validated by the guest.
    unsafe {
        #[cfg(target_arch = "riscv64")]
        asm!("ecall", in("a7") id, inlateout("a0") a => result,
             in("a1") b, in("a2") c, in("a3") d, in("a4") e, in("a5") f, options(nostack));
        #[cfg(target_arch = "loongarch64")]
        asm!("syscall 0", in("$a7") id, inlateout("$a0") a => result,
             in("$a1") b, in("$a2") c, in("$a3") d, in("$a4") e, in("$a5") f, options(nostack));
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

fn fd(result: isize, step: usize) -> usize {
    if result < 0 {
        finish(step);
    }
    result as usize
}

#[unsafe(no_mangle)]
extern "C" fn _start() -> ! {
    const CWD: usize = (-100isize) as usize;
    let a = c"/tmp/source".as_ptr() as usize;
    let b = c"/tmp/view".as_ptr() as usize;
    let empty = c"".as_ptr() as usize;
    for path in [a, b] {
        expect(syscall(34, [CWD, path, 0o755, 0, 0]), 0, 1);
    }
    let ctx = fd(syscall(430, [c"tmpfs".as_ptr() as usize, 1, 0, 0, 0]), 2);
    expect(
        syscall(
            431,
            [
                ctx,
                1,
                c"size".as_ptr() as usize,
                c"64K".as_ptr() as usize,
                0,
            ],
        ),
        0,
        3,
    );
    expect(syscall(431, [ctx, 6, 0, 0, 0]), 0, 4);
    let mount = fd(syscall(432, [ctx, 1, 0, 0, 0]), 5);
    expect(syscall(57, [ctx, 0, 0, 0, 0]), 0, 6);
    expect(syscall(429, [mount, empty, CWD, a, 4]), 0, 7);
    let file = fd(
        syscall(56, [mount, c"data".as_ptr() as usize, 66, 0o755, 0]),
        8,
    );
    expect(
        syscall(64, [file, b"live".as_ptr() as usize, 4, 0, 0]),
        4,
        9,
    );
    for n in [mount, file] {
        expect(syscall(57, [n, 0, 0, 0, 0]), 0, 10);
    }
    let clone = fd(syscall(428, [CWD, a, 1, 0, 0]), 11);
    let attr = [9u64, 0, 1 << 18, 0];
    expect(
        syscall(442, [clone, empty, 4096, attr.as_ptr() as usize, 32]),
        0,
        12,
    );
    expect(syscall(429, [clone, empty, CWD, b, 4]), 0, 13);
    expect(syscall(57, [clone, 0, 0, 0, 0]), 0, 14);
    expect(syscall(39, [a, 0, 0, 0, 0]), 0, 15);
    let path = c"/tmp/view/data".as_ptr() as usize;
    expect(syscall(56, [CWD, path, 1, 0, 0]), -30, 16);
    let view = fd(syscall(56, [CWD, path, 0, 0, 0]), 17);
    let mut buf = [0u8; 4];
    expect(
        syscall(63, [view, buf.as_mut_ptr() as usize, 4, 0, 0]),
        4,
        18,
    );
    if buf != *b"live" {
        finish(19);
    }
    expect(syscall6(222, [0, 4096, 5, 2, view, 0]), -1, 20);
    let addr = fd(syscall6(222, [0, 4096, 1, 2, view, 0]), 21);
    expect(syscall(226, [addr, 4096, 5, 0, 0]), -13, 22);
    expect(syscall(57, [view, 0, 0, 0, 0]), 0, 23);
    expect(syscall(39, [b, 0, 0, 0, 0]), -16, 24);
    expect(syscall(215, [addr, 4096, 0, 0, 0]), 0, 25);
    expect(syscall(39, [b, 0, 0, 0, 0]), 0, 26);
    let marker = b"mount API verified\n";
    expect(
        syscall(64, [1, marker.as_ptr() as usize, marker.len(), 0, 0]),
        marker.len() as isize,
        27,
    );
    finish(0)
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo<'_>) -> ! {
    finish(99)
}
