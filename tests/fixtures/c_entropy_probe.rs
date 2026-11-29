// SPDX-License-Identifier: GPL-3.0-only
//! Read the suite's character device through real Linux user descriptors.
#![no_main]
#![no_std]

use core::arch::asm;

fn syscall(id: usize, [a, b, c, d]: [usize; 4]) -> isize {
    let result;
    // SAFETY: the suite checks the user pointers supplied to the syscall.
    unsafe {
        #[cfg(target_arch = "riscv64")]
        asm!("ecall", in("a7") id, inlateout("a0") a => result,
             in("a1") b, in("a2") c, in("a3") d, options(nostack));
        #[cfg(target_arch = "loongarch64")]
        asm!("syscall 0", in("$a7") id, inlateout("$a0") a => result,
             in("$a1") b, in("$a2") c, in("$a3") d, options(nostack));
    }
    result
}

fn finish(code: usize) -> ! {
    syscall(93, [code, 0, 0, 0]);
    loop {
        core::hint::spin_loop();
    }
}

fn check(condition: bool, step: usize) {
    if !condition {
        finish(step);
    }
}

fn read(fd: usize, output: &mut [u8]) -> isize {
    syscall(63, [fd, output.as_mut_ptr() as usize, output.len(), 0])
}

#[unsafe(no_mangle)]
extern "C" fn _start() -> ! {
    let fd = syscall(
        56,
        [
            (-100isize) as usize,
            c"/dev/urandom".as_ptr() as usize,
            0,
            0,
        ],
    );
    check(fd >= 3, 1);
    let fd = fd as usize;
    let mut stat = [0u64; 16];
    check(syscall(80, [fd, stat.as_mut_ptr() as usize, 0, 0]) == 0, 2);
    check(stat[4] == 0x109 && stat[2] & 0xf000 == 0x2000, 3);
    check(syscall(62, [fd, 0, 0, 0]) == -29, 4);
    check(syscall(63, [fd, 0, 0, 0]) == 0, 5);
    let mut first = [0xa5; 272];
    let mut next = [0x5a; 272];
    let marker: &[u8] = match read(fd, &mut first) {
        -19 => {
            check(first == [0xa5; 272] && read(fd, &mut next) == -19, 6);
            check(next == [0x5a; 272], 7);
            b"C entropy missing\n"
        }
        256 => {
            check(first[256..] == [0xa5; 16] && read(fd, &mut next) == 256, 8);
            check(first[..256] != next[..256] && next[256..] == [0x5a; 16], 9);
            b"C entropy full\n"
        }
        16 => {
            check(first[16..] == [0xa5; 256], 10);
            check(read(fd, &mut next) == -110 && next == [0x5a; 272], 11);
            check(read(fd, &mut next) == -110 && next == [0x5a; 272], 12);
            b"C entropy short\n"
        }
        _ => finish(13),
    };
    check(syscall(57, [fd, 0, 0, 0]) == 0, 14);
    syscall(64, [1, marker.as_ptr() as usize, marker.len(), 0]);
    finish(0)
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo<'_>) -> ! {
    finish(99)
}
