// SPDX-License-Identifier: GPL-3.0-only
//! Block node, volume and unmount checks on a disposable second disk.
#![no_std]
#![no_main]

use core::{arch::asm, ffi::CStr};

const CWD: usize = (-100isize) as usize;
const FILE: &CStr = c"/mnt/persist.dat";

fn syscall(id: usize, [a, b, c, d, e]: [usize; 5]) -> isize {
    let result;
    // SAFETY: all pointers are to local buffers or static strings. The guest
    // kernel validates access using the Linux userspace syscall ABI.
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

fn finish(status: usize) -> ! {
    syscall(93, [status, 0, 0, 0, 0]);
    loop {
        core::hint::spin_loop();
    }
}

fn check(condition: bool, step: usize) {
    if !condition {
        finish(step);
    }
}

fn open(path: &CStr, flags: usize) -> isize {
    syscall(56, [CWD, path.as_ptr() as usize, flags, 0o666, 0])
}

fn close(fd: usize, step: usize) {
    check(syscall(57, [fd, 0, 0, 0, 0]) == 0, step);
}

fn mount(options: Option<&CStr>) -> isize {
    syscall(
        40,
        [
            c"/dev/vdb1".as_ptr() as usize,
            c"/mnt".as_ptr() as usize,
            c"vfat".as_ptr() as usize,
            0,
            options.map_or(0, |option| option.as_ptr() as usize),
        ],
    )
}

fn unmount() -> isize {
    syscall(39, [c"/mnt".as_ptr() as usize, 0, 0, 0, 0])
}

#[unsafe(no_mangle)]
extern "C" fn _start() -> ! {
    check(open(c"/dev/vda", 2) == -30, 1);
    check(open(c"/dev/vdb2", 0) == -2, 2);
    let disk = open(c"/dev/vdb", 2);
    check(disk >= 0, 3);
    let disk = disk as usize;
    let marker = b"raw";
    let mut readback = [0; 3];
    check(
        syscall(68, [disk, marker.as_ptr() as usize, 3, 1023, 0]) == 3,
        4,
    );
    check(syscall(82, [disk, 0, 0, 0, 0]) == 0, 5);
    check(
        syscall(67, [disk, readback.as_mut_ptr() as usize, 3, 1023, 0]) == 3 && readback == *marker,
        6,
    );
    close(disk, 7);
    let part = open(c"/dev/vdb1", 0);
    check(part >= 0, 8);
    let mut size = 0u64;
    check(
        syscall(
            29,
            [
                part as usize,
                0x80081272,
                &mut size as *mut _ as usize,
                0,
                0,
            ],
        ) == 0
            && size == 40 * 1024 * 1024,
        9,
    );
    let mut stat = [0u64; 16];
    check(
        syscall(80, [part as usize, stat.as_mut_ptr() as usize, 0, 0, 0]) == 0
            && stat[4] == (252 << 8) | 17
            && stat[0] == 252 << 8,
        10,
    );
    close(part as usize, 11);
    check(mount(Some(c"rw")) == 0, 12);
    let file = open(FILE, 0o102);
    check(file >= 0, 13);
    let file = file as usize;
    check(
        syscall(80, [file, stat.as_mut_ptr() as usize, 0, 0, 0]) == 0
            && stat[0] == (252 << 8) | 17
            && stat[4] == 0,
        14,
    );
    check(
        syscall(64, [file, marker.as_ptr() as usize, 3, 0, 0]) == 3,
        15,
    );
    check(unmount() == -16, 16);
    close(file, 17);
    let notify = syscall(26, [0o4000, 0, 0, 0, 0]) as usize;
    let wd = syscall(27, [notify, FILE.as_ptr() as usize, 4, 0, 0]);
    check(wd > 0, 18);
    check(unmount() == 0, 19);
    let mut events = [0u32; 8];
    check(
        syscall(63, [notify, events.as_mut_ptr() as usize, 32, 0, 0]) == 32,
        20,
    );
    check(
        events == [wd as u32, 8192, 0, 0, wd as u32, 32768, 0, 0],
        21,
    );
    finish(0)
}
#[panic_handler]
fn panic(_: &core::panic::PanicInfo<'_>) -> ! {
    finish(22)
}
