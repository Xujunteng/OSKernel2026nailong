// SPDX-License-Identifier: GPL-3.0-only
//! Exercise fd allocation and polling against the live process limit.
#![no_std]
#![no_main]

use core::arch::asm;

const EMFILE: isize = -24;
const EINVAL: isize = -22;
const EBADF: isize = -9;
const CLOEXEC: usize = 0o2000000;

fn sys(id: usize, [a, b, c, d]: [usize; 4]) -> isize {
    let result;
    // SAFETY: pass the Linux syscall arguments in each architecture's ABI registers.
    unsafe {
        #[cfg(target_arch = "riscv64")]
        asm!("ecall", in("a7") id, inlateout("a0") a => result, in("a1") b,
             in("a2") c, in("a3") d, in("a4") 0usize, in("a5") 0usize, options(nostack));
        #[cfg(target_arch = "loongarch64")]
        asm!("syscall 0", in("$a7") id, inlateout("$a0") a => result, in("$a1") b,
             in("$a2") c, in("$a3") d, in("$a4") 0usize, in("$a5") 0usize, options(nostack));
    }
    result
}

fn finish(code: usize) -> ! {
    sys(93, [code, 0, 0, 0]);
    loop {
        core::hint::spin_loop();
    }
}

fn expect(condition: bool, step: usize) {
    if !condition {
        finish(step);
    }
}

fn open_zero() -> isize {
    sys(
        56,
        [(-100isize) as usize, c"/dev/zero".as_ptr() as usize, 2, 0],
    )
}

fn set_limit(soft: usize, step: usize) {
    let limit = [soft, 128];
    expect(sys(164, [7, limit.as_ptr() as usize, 0, 0]) == 0, step);
}

fn close(fd: usize, step: usize) {
    expect(sys(57, [fd, 0, 0, 0]) == 0, step);
}

#[cfg(target_arch = "riscv64")]
fn check_system_file_limit() {
    const ENFILE: isize = -23;
    let mut ready = [0i32; 2];
    let mut release = [0i32; 2];
    expect(sys(59, [ready.as_mut_ptr() as usize, 0, 0, 0]) == 0, 60);
    expect(sys(59, [release.as_mut_ptr() as usize, 0, 0, 0]) == 0, 61);
    let mut byte = 1u8;
    let buffer = &mut byte as *mut u8 as usize;
    let mut children = [0; 2];
    for pid in &mut children {
        *pid = sys(220, [17, 0, 0, 0]);
        expect(*pid >= 0, 62);
        if *pid == 0 {
            close(ready[0] as usize, 63);
            close(release[1] as usize, 64);
            for _ in 0..200 {
                expect(open_zero() >= 0, 65);
            }
            expect(sys(64, [ready[1] as usize, buffer, 1, 0]) == 1, 67);
            expect(sys(63, [release[0] as usize, buffer, 1, 0]) == 1, 68);
            finish(0);
        }
        expect(sys(63, [ready[0] as usize, buffer, 1, 0]) == 1, 71);
    }
    close(ready[1] as usize, 69);
    close(release[0] as usize, 70);

    let mut opened = [0; 256];
    let mut count = 0;
    loop {
        let fd = open_zero();
        if fd < 0 {
            expect(fd == ENFILE, 66);
            break;
        }
        opened[count] = fd;
        count += 1;
    }
    expect(open_zero() == ENFILE, 72);
    expect(sys(198, [2, 2, 0, 0]) == ENFILE, 73);
    expect(sys(202, [4, 0, 0, 0]) == ENFILE, 74);
    expect(sys(242, [4, 0, 0, CLOEXEC]) == ENFILE, 75);
    let mut pair = [-1i32, -2];
    let ptr = pair.as_mut_ptr() as usize;
    expect(sys(59, [ptr, 0, 0, 0]) == ENFILE && pair == [-1, -2], 83);
    expect(sys(199, [1, 1, 0, ptr]) == ENFILE && pair == [-1, -2], 84);
    let dup = sys(23, [3, 0, 0, 0]);
    expect(dup >= 0, 76);
    close(dup as usize, 77);

    let tokens = [1u8; 2];
    expect(
        sys(64, [release[1] as usize, tokens.as_ptr() as usize, 2, 0]) == 2,
        78,
    );
    for pid in children {
        let mut status = -1i32;
        expect(
            sys(260, [pid as usize, &mut status as *mut i32 as usize, 0, 0]) == pid && status == 0,
            79,
        );
    }
    let recovered = open_zero();
    expect(recovered >= 0, 85);
    close(recovered as usize, 86);
    for &fd in &opened[..count] {
        close(fd as usize, 87);
    }
    close(ready[0] as usize, 80);
    close(release[1] as usize, 81);
}

#[unsafe(no_mangle)]
extern "C" fn _start() -> ! {
    expect(open_zero() == 3, 1);
    expect(sys(24, [3, 70, 0, 0]) == 70, 2);
    expect(sys(198, [2, 1, 0, 0]) == 4, 3);
    expect(sys(198, [2, 1, 0, 0]) == 5, 4);
    let endpoint = [2u8, 0, 0x70, 0x01, 127, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0];
    let address = endpoint.as_ptr() as usize;
    expect(sys(200, [4, address, endpoint.len(), 0]) == 0, 5);
    expect(sys(201, [4, 2, 0, 0]) == 0, 6);
    expect(sys(203, [5, address, endpoint.len(), 0]) == 0, 7);

    #[cfg(target_arch = "riscv64")]
    check_system_file_limit();

    set_limit(42, 8);
    for fd in 6..42 {
        expect(open_zero() == fd, 9);
    }
    expect(open_zero() == EMFILE, 10);
    expect(sys(23, [3, 0, 0, 0]) == EMFILE, 11);
    expect(sys(198, [2, 2, 0, 0]) == EMFILE, 12);
    expect(sys(202, [4, 0, 0, 0]) == EMFILE, 13);
    expect(sys(242, [4, 0, 0, CLOEXEC]) == EMFILE, 14);
    for command in [0, 1030] {
        expect(sys(25, [3, command, 41, 0]) == EMFILE, 15);
        expect(sys(25, [3, command, 42, 0]) == EINVAL, 16);
        expect(sys(25, [3, command, usize::MAX, 0]) == EINVAL, 17);
    }
    expect(sys(24, [3, 42, 0, 0]) == EBADF, 18);
    expect(sys(24, [1, 70, 0, 0]) == EBADF, 19);
    let mut byte = 0xa5u8;
    let pointer = &mut byte as *mut u8 as usize;
    expect(sys(63, [70, pointer, 1, 0]) == 1 && byte == 0, 20);
    expect(sys(64, [70, pointer, 1, 0]) == 1, 21);
    close(70, 22);

    close(41, 23);
    let mut pipe = [-1i32, -2];
    let pair = pipe.as_mut_ptr() as usize;
    expect(sys(59, [pair, 0, 0, 0]) == EMFILE && pipe == [-1, -2], 24);
    expect(sys(242, [4, 0, 0, CLOEXEC]) == 41, 25);
    expect(sys(25, [41, 1, 0, 0]) == 1, 26);
    let payload = 0x6bu8;
    let input = &raw const payload as usize;
    expect(sys(64, [5, input, 1, 0]) == 1, 27);
    byte = 0;
    expect(sys(63, [41, pointer, 1, 0]) == 1 && byte == 0x6b, 28);
    close(41, 29);
    expect(sys(25, [3, 1030, 41, 0]) == 41, 30);
    expect(sys(25, [41, 1, 0, 0]) == 1, 31);
    expect(sys(24, [3, 41, 0, 0]) == 41, 32);
    expect(sys(25, [41, 1, 0, 0]) == 0, 33);
    close(41, 34);
    expect(sys(25, [3, 0, 41, 0]) == 41, 35);
    close(41, 36);
    close(40, 37);
    expect(sys(59, [1, 0, 0, 0]) == -14, 38);
    expect(sys(59, [pair, CLOEXEC, 0, 0]) == 0 && pipe == [40, 41], 39);
    expect(sys(64, [41, input, 1, 0]) == 1, 40);
    byte = 0;
    expect(sys(63, [40, pointer, 1, 0]) == 1 && byte == 0x6b, 41);
    close(40, 42);
    close(41, 43);
    expect(sys(23, [3, 0, 0, 0]) == 40, 44);
    expect(sys(198, [2, 2, 0, 0]) == 41, 45);
    close(40, 46);
    close(41, 47);
    close(5, 48);
    expect(sys(198, [2, 1, 0, 0]) == 5, 49);
    expect(sys(203, [5, address, endpoint.len(), 0]) == 0, 50);
    expect(sys(202, [4, 0, 0, 0]) == 40, 51);
    close(40, 52);
    expect(open_zero() == 40, 53);
    set_limit(3, 58);
    // Linux pollfd packs a negative i32 fd and two zero 16-bit event fields.
    let mut pollfds = [u64::from(u32::MAX); 4];
    let fds = pollfds.as_mut_ptr() as usize;
    let timeout = [0i64; 2];
    let timeout = timeout.as_ptr() as usize;
    expect(sys(73, [fds, 4, timeout, 0]) == EINVAL, 59);
    expect(sys(73, [fds, 3, timeout, 0]) == 0, 82);
    set_limit(0, 54);
    expect(sys(23, [3, 0, 0, 0]) == EMFILE, 55);
    expect(sys(25, [3, 0, 0, 0]) == EINVAL, 56);
    close(40, 57);

    let marker = b"C NOFILE verified allocation paths and rollback\n";
    sys(64, [1, marker.as_ptr() as usize, marker.len(), 0]);
    finish(0)
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo<'_>) -> ! {
    finish(99)
}
