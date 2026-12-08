// SPDX-License-Identifier: GPL-3.0-only
//! VFAT write, flush and cold-boot readback on a disposable MBR image.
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
            c"/dev/vda2".as_ptr() as usize,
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

#[cfg(not(verify_persistence))]
fn write(fd: usize, data: &[u8]) -> isize {
    syscall(64, [fd, data.as_ptr() as usize, data.len(), 0, 0])
}

fn statfs(fd: usize, step: usize) -> [u64; 15] {
    let mut stat = [0; 15];
    check(
        syscall(44, [fd, stat.as_mut_ptr() as usize, 0, 0, 0]) == 0,
        step,
    );
    check(stat[0] == 0x4d44 && stat[1] == 512, step);
    stat
}

fn stat(fd: usize) -> [u64; 16] {
    let mut result = [0; 16];
    check(
        syscall(80, [fd, result.as_mut_ptr() as usize, 0, 0, 0]) == 0,
        28,
    );
    result
}

fn verify_file(fd: usize) {
    let mut data = [0xff; 925];
    let stat = stat(fd);
    check(stat[6] == 903 && stat[8] == 2, 29);
    // Linux stat mtime is a timespec at byte 88. FAT stores even seconds.
    check(
        stat[11] >= 315_532_800 && stat[11] % 2 == 0 && stat[12] == 0,
        57,
    );
    check(
        syscall(63, [fd, data.as_mut_ptr() as usize, data.len(), 0, 0]) == 903,
        30,
    );
    check(data[..513].iter().all(|&byte| byte == b'B'), 31);
    check(&data[513..518] == b"tail!", 32);
    check(data[518..900].iter().all(|&byte| byte == 0), 33);
    check(&data[900..903] == b"end", 34);
    check(
        syscall(63, [fd, data.as_mut_ptr() as usize, 1, 0, 0]) == 0,
        35,
    );
}

fn check_grown_directory(flags: usize) {
    for index in 0..29u8 {
        let mut path = *b"/mnt/item00.dat\0";
        path[9] += index / 10;
        path[10] += index % 10;
        let fd = open(CStr::from_bytes_with_nul(&path).unwrap(), flags);
        check(fd >= 0, 52);
        close(fd as usize, 53);
    }
}

#[cfg(not(verify_persistence))]
fn run() {
    check(mount(Some(c"rw")) == 0, 1);
    check(open(FILE, 0) == -2, 2);
    let dir = open(c"/mnt", 0o200000);
    check(dir >= 0, 3);
    let mut mounts = [0; 128];
    let mounts_fd = open(c"/proc/self/mounts", 0);
    check(mounts_fd >= 0, 4);
    let n = syscall(
        63,
        [
            mounts_fd as usize,
            mounts.as_mut_ptr() as usize,
            mounts.len(),
            0,
            0,
        ],
    );
    check(
        n > 0 && mounts[..n as usize].ends_with(b"/dev/vda2 /mnt vfat rw 0 0\n"),
        5,
    );
    close(mounts_fd as usize, 6);
    let free = statfs(dir as usize, 7);
    check(free[10] & 1 == 0, 8);
    let fd = open(FILE, 0o100 | 0o200 | 2);
    check(fd >= 0, 9);
    let fd = fd as usize;
    check(stat(fd)[11] == 0, 58);
    check(open(FILE, 0o100 | 0o200 | 2) == -17, 10);
    check(syscall(48, [CWD, FILE.as_ptr() as usize, 2, 0, 0]) == 0, 50);
    let mut now = [0u64; 2];
    check(
        syscall(169, [now.as_mut_ptr() as usize, 0, 0, 0, 0]) == 0,
        59,
    );
    check(write(fd, &[b'B'; 1_100]) == 1_100, 11);
    check(stat(fd)[11] >= now[0].saturating_sub(1), 60);
    check(statfs(fd, 12)[3] + 3 == free[3], 13);
    check(syscall(46, [fd, 513, 0, 0, 0]) == 0, 14);
    check(statfs(fd, 15)[3] + 2 == free[3], 16);
    check(syscall(46, [fd, 128 * 1024 * 1024, 0, 0, 0]) == -28, 17);
    check(syscall(82, [fd, 0, 0, 0, 0]) == 0, 18);
    close(fd, 19);

    let append = open(FILE, 0o2000 | 2);
    check(append >= 0, 20);
    let append = append as usize;
    check(write(append, b"tail!") == 5, 21);
    close(append, 22);

    let fd = open(FILE, 2);
    check(fd >= 0, 23);
    let fd = fd as usize;
    let data = b"end";
    let iov = [
        (data.as_ptr() as usize, 1usize),
        (data[1..].as_ptr() as usize, 2usize),
    ];
    check(
        syscall(70, [fd, iov.as_ptr() as usize, iov.len(), 900, 0]) == 3,
        24,
    );
    check(syscall(83, [fd, 0, 0, 0, 0]) == 0, 25);
    verify_file(fd);
    check_grown_directory(0o100 | 0o200 | 2);
    // Four original directory slots plus persist.dat and 29 entries span
    // three 512-byte clusters. The growth consumes two additional clusters.
    check(statfs(dir as usize, 54)[3] + 4 == free[3], 55);
    check(syscall(82, [dir as usize, 0, 0, 0, 0]) == 0, 56);
    check(unmount() == -16, 36);
    close(fd, 37);
    close(dir as usize, 38);
    check(unmount() == 0, 39);
    check(open(FILE, 0) == -2, 40);
}

#[cfg(verify_persistence)]
fn run() {
    check(mount(Some(c"rw")) == -30, 41);
    check(mount(None) == 0, 42);
    check(open(FILE, 2) == -30, 43);
    check(
        syscall(48, [CWD, FILE.as_ptr() as usize, 2, 0, 0]) == -30,
        51,
    );
    let fd = open(FILE, 0);
    check(fd >= 0, 44);
    check(statfs(fd as usize, 45)[10] & 1 == 1, 46);
    verify_file(fd as usize);
    close(fd as usize, 47);
    check_grown_directory(0);
    check(unmount() == 0, 48);
}

#[unsafe(no_mangle)]
extern "C" fn _start() -> ! {
    run();
    finish(0)
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo<'_>) -> ! {
    finish(49)
}
