// SPDX-License-Identifier: GPL-3.0-only
//! Read-only VFAT mount path and lifetime regression.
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

const CWD: usize = (-100isize) as usize;

fn open(path: &core::ffi::CStr, flags: usize) -> isize {
    syscall(56, [CWD, path.as_ptr() as usize, flags, 0, 0])
}

fn mount(source: &core::ffi::CStr, kind: &core::ffi::CStr) -> isize {
    syscall(
        40,
        [
            source.as_ptr() as usize,
            c"/mnt".as_ptr() as usize,
            kind.as_ptr() as usize,
            0,
            0,
        ],
    )
}

fn unmount() -> isize {
    syscall(39, [c"/mnt".as_ptr() as usize, 0, 0, 0, 0])
}

fn chdir(path: &core::ffi::CStr) -> isize {
    syscall(49, [path.as_ptr() as usize, 0, 0, 0, 0])
}

fn read_at(fd: usize, out: &mut [u8], offset: usize) -> isize {
    syscall(67, [fd, out.as_mut_ptr() as usize, out.len(), offset, 0])
}

fn mounts(expected: &[u8], step: usize) {
    let fd = open(c"/proc/self/mounts", 0);
    if fd < 0 {
        finish(step);
    }
    let mut chunk = [0; 11];
    for expected in expected.chunks(chunk.len()) {
        expect(
            syscall(
                63,
                [
                    fd as usize,
                    chunk.as_mut_ptr() as usize,
                    expected.len(),
                    0,
                    0,
                ],
            ),
            expected.len() as isize,
            step,
        );
        if &chunk[..expected.len()] != expected {
            finish(step);
        }
    }
    expect(
        syscall(
            63,
            [fd as usize, chunk.as_mut_ptr() as usize, chunk.len(), 0, 0],
        ),
        0,
        step,
    );
    expect(syscall(57, [fd as usize, 0, 0, 0, 0]), 0, step);
}

#[unsafe(no_mangle)]
extern "C" fn _start() -> ! {
    let root_mounts = b"/dev/vda1 / ext4 ro 0 0\nproc /proc proc ro 0 0\n";
    mounts(root_mounts, 34);
    let lower = open(c"/mnt/lower", 0);
    if lower < 0 {
        finish(1);
    }
    expect(mount(c"/dev/vda3", c"vfat"), -19, 2);
    expect(mount(c"/dev/vda2", c"ext4"), -19, 3);
    expect(mount(c"/dev/vda2", c"vfat"), 0, 4);
    mounts(
        b"/dev/vda1 / ext4 ro 0 0\nproc /proc proc ro 0 0\n/dev/vda2 /mnt vfat ro 0 0\n",
        35,
    );
    expect(mount(c"/dev/vda2", c"vfat"), -16, 5);
    expect(open(c"/mnt/lower", 0), -2, 6);
    let mut previous = [0; 5];
    expect(read_at(lower as usize, &mut previous, 0), 5, 7);
    if &previous != b"lower" {
        finish(8);
    }

    let root = open(c"/mnt", 0o200000);
    let payload = open(c"/mnt/Long payload.txt", 0);
    if root < 0 || payload < 0 {
        finish(9);
    }
    expect(open(c"/mnt/payload.txt", 2), -30, 10);
    let mut bytes = [0; 10];
    expect(read_at(payload as usize, &mut bytes, 508), 10, 11);
    if &bytes != b"0123456789" {
        finish(12);
    }
    let mut dir = [0u8; 256];
    let size = syscall(
        61,
        [root as usize, dir.as_mut_ptr() as usize, dir.len(), 0, 0],
    );
    if size <= 0
        || !dir[..size as usize]
            .windows(16)
            .any(|name| name == b"Long payload.txt")
    {
        finish(13);
    }
    let mut stat = [0u64; 15];
    expect(
        syscall(44, [payload as usize, stat.as_mut_ptr() as usize, 0, 0, 0]),
        0,
        14,
    );
    if stat[0] != 0x4d44 || stat[1] != 512 || stat[3] >= stat[2] {
        finish(15);
    }
    expect(unmount(), -16, 16);
    expect(syscall(57, [payload as usize, 0, 0, 0, 0]), 0, 17);
    expect(syscall(57, [root as usize, 0, 0, 0, 0]), 0, 18);
    expect(chdir(c"/mnt/nested"), 0, 19);
    let mut cwd = [0u8; 32];
    let want = b"/mnt/NESTED\0";
    expect(
        syscall(17, [cwd.as_mut_ptr() as usize, cwd.len(), 0, 0, 0]),
        want.len() as isize,
        20,
    );
    if &cwd[..want.len()] != want {
        finish(21);
    }
    expect(unmount(), -16, 22);
    expect(chdir(c"../.."), 0, 23);
    expect(unmount(), 0, 24);
    mounts(root_mounts, 36);
    expect(unmount(), -22, 25);
    expect(open(c"/mnt/payload.txt", 0), -2, 26);
    let fd = open(c"/mnt/lower", 0);
    if fd < 0 {
        finish(27);
    }
    expect(syscall(57, [fd as usize, 0, 0, 0, 0]), 0, 28);
    expect(syscall(57, [lower as usize, 0, 0, 0, 0]), 0, 29);
    expect(mount(c"/dev/vda2", c"vfat"), 0, 30);
    expect(unmount(), 0, 31);
    let marker = b"C VFAT verified data and mount lifetimes\n";
    expect(
        syscall(64, [1, marker.as_ptr() as usize, marker.len(), 0, 0]),
        marker.len() as isize,
        32,
    );
    finish(0)
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo<'_>) -> ! {
    finish(33)
}
