// SPDX-License-Identifier: GPL-3.0-only
//! Synthetic Linux syscall probe for both disk-suite kernels.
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

fn preallocation(cwd: usize) {
    const PAGE: usize = 4096;
    const LARGE: usize = 33 << 20;
    let name = c"allocate".as_ptr() as usize;
    let fd = syscall(56, [cwd, name, 0o302, 0o600, 0]);
    if fd < 0 {
        finish(101);
    }
    let fd = fd as usize;
    expect(syscall(64, [fd, b"x".as_ptr() as usize, 1, 0, 0]), 1, 102);
    expect(syscall(47, [fd, 1, PAGE, 1, 0]), 0, 103);
    let mut stat = [0u64; 16];
    let ptr = stat.as_mut_ptr() as usize;
    expect(syscall(80, [fd, ptr, 0, 0, 0]), 0, 104);
    if stat[6] != 1 || stat[8] != 16 {
        finish(105);
    }
    expect(syscall(47, [fd, 0, 0, PAGE + 1, 0]), 0, 106);
    expect(syscall(62, [fd, 0, 1, 0, 0]), 1, 107);
    let mut bytes = [1u8; 2];
    expect(
        syscall(67, [fd, bytes.as_mut_ptr() as usize, 2, 0, 0]),
        2,
        108,
    );
    if bytes != [b'x', 0] {
        finish(109);
    }

    let first = c"reserve-a".as_ptr() as usize;
    let second = c"reserve-b".as_ptr() as usize;
    let a = syscall(56, [cwd, first, 0o302, 0o600, 0]);
    let b = syscall(56, [cwd, second, 0o302, 0o600, 0]);
    if a < 0 || b < 0 {
        finish(110);
    }
    let (a, b) = (a as usize, b as usize);
    expect(syscall(47, [a, 1, 0, LARGE, 0]), 0, 111);
    expect(syscall(47, [b, 0, 0, 1 << 40, 0]), -28, 112);
    expect(syscall(80, [b, ptr, 0, 0, 0]), 0, 113);
    if stat[6] != 0 || stat[8] != 0 {
        finish(114);
    }
    // Fill the rest without depending on an architecture's physical budget.
    let mut offset = 0;
    let mut chunk = 4 << 20;
    while chunk >= PAGE {
        match syscall(47, [b, 1, offset, chunk, 0]) {
            0 => offset += chunk,
            -28 => chunk /= 2,
            _ => finish(115),
        }
    }
    expect(
        syscall(68, [fd, b"y".as_ptr() as usize, 1, PAGE, 0]),
        1,
        116,
    );
    expect(
        syscall(68, [fd, b"z".as_ptr() as usize, 1, 2 * PAGE, 0]),
        -28,
        117,
    );
    for (handle, path) in [(fd, name), (a, first), (b, second)] {
        expect(syscall(57, [handle, 0, 0, 0, 0]), 0, 118);
        expect(syscall(35, [cwd, path, 0, 0, 0]), 0, 119);
    }
}

fn vector_offsets(cwd: usize) {
    let path = c"vectors-v2".as_ptr() as usize;
    let fd = syscall(56, [cwd, path, 0o302, 0o600, 0]);
    if fd < 0 {
        finish(120);
    }
    let fd = fd as usize;
    let source = [[b"ab".as_ptr() as usize, 2], [b"c".as_ptr() as usize, 1]];
    let from = source.as_ptr() as usize;
    expect(syscall(287, [fd, from, 2, 4095, 0]), 3, 121);
    expect(syscall(62, [fd, 0, 1, 0, 0]), 0, 122);
    expect(syscall(287, [fd, from, 2, usize::MAX, 0]), 3, 123);
    expect(syscall(62, [fd, 0, 1, 0, 0]), 3, 124);
    let mut a = [0u8; 1];
    let mut b = [0u8; 2];
    let output = [[a.as_mut_ptr() as usize, 1], [b.as_mut_ptr() as usize, 2]];
    let to = output.as_ptr() as usize;
    expect(syscall(286, [fd, to, 2, 4095, 0]), 3, 125);
    if &a != b"a" || &b != b"bc" {
        finish(126);
    }
    expect(syscall(62, [fd, 0, 1, 0, 0]), 3, 127);
    expect(syscall(62, [fd, 4095, 0, 0, 0]), 4095, 128);
    expect(syscall(286, [fd, to, 2, usize::MAX, 0]), 3, 129);
    expect(syscall(62, [fd, 0, 1, 0, 0]), 4098, 130);
    expect(
        syscall6(286, [fd, to, 2, 0, 0, u32::MAX as usize]),
        -95,
        131,
    );
    expect(syscall(286, [fd, to, 2, usize::MAX - 1, 0]), -22, 132);
    let invalid = [source[0], [source[1][0], usize::MAX]];
    expect(
        syscall(287, [fd, invalid.as_ptr() as usize, 2, usize::MAX, 0]),
        -22,
        135,
    );
    expect(syscall(62, [fd, 0, 1, 0, 0]), 4098, 136);
    let mut overlapping = [[0usize; 2]; 2];
    overlapping[0] = [overlapping[1].as_mut_ptr() as usize, 2];
    overlapping[1] = [a.as_mut_ptr() as usize, 1];
    expect(
        syscall(286, [fd, overlapping.as_ptr() as usize, 2, 4095, 0]),
        3,
        137,
    );
    if a[0] != b'c' {
        finish(138);
    }
    expect(syscall(57, [fd, 0, 0, 0, 0]), 0, 133);
    expect(syscall(35, [cwd, path, 0, 0, 0]), 0, 134);
}

fn permissions(cwd: usize) {
    let dir = c"meta-dir".as_ptr() as usize;
    let name = c"file".as_ptr() as usize;
    let link = c"link".as_ptr() as usize;
    let empty = c"".as_ptr() as usize;
    let keep = u32::MAX as usize;
    let nofollow = 0x100;
    let empty_path = 0x1000;
    let mut stat = [0u32; 32];
    let output = stat.as_mut_ptr() as usize;
    expect(syscall(34, [cwd, dir, 0o700, 0, 0]), 0, 32);
    let dirfd = syscall(56, [cwd, dir, 0o200000, 0, 0]);
    let fd = syscall(56, [dirfd as usize, name, 0o102, 0o600, 0]);
    if dirfd < 0 || fd < 0 {
        finish(33);
    }
    let (dirfd, fd) = (dirfd as usize, fd as usize);
    expect(syscall(36, [name, dirfd, link, 0, 0]), 0, 34);
    expect(syscall(53, [dirfd, link, 0o46751, 0, 0]), 0, 35);
    expect(syscall(80, [fd, output, 0, 0, 0]), 0, 36);
    expect(stat[4] as isize, 0o106751, 37);
    expect(syscall(54, [dirfd, name, 1234, keep, 0]), 0, 38);
    expect(syscall(54, [fd, empty, keep, 5678, empty_path]), 0, 39);
    expect(syscall(80, [fd, output, 0, 0, 0]), 0, 40);
    if stat[4] != 0o100751 || stat[6..8] != [1234, 5678] {
        finish(41);
    }
    expect(syscall(54, [dirfd, link, keep, 100, nofollow]), 0, 42);
    expect(syscall(79, [dirfd, link, output, nofollow, 0]), 0, 43);
    if stat[4] != 0o120777 || stat[6..8] != [0, 100] {
        finish(44);
    }
    expect(syscall(452, [dirfd, link, 0o600, nofollow, 0]), -95, 45);
    expect(syscall(452, [fd, 0, 0o640, empty_path, 0]), 0, 46);
    expect(syscall(80, [fd, output, 0, 0, 0]), 0, 47);
    if stat[4] != 0o100640 || stat[6..8] != [1234, 5678] {
        finish(48);
    }
    expect(syscall(53, [fd, name, 0o600, 0, 0]), -20, 49);
    expect(syscall(53, [99, name, 0o600, 0, 0]), -9, 50);
    expect(syscall(53, [dirfd, empty, 0o600, 0, 0]), -2, 51);
    expect(syscall(53, [dirfd, 0, 0o600, 0, 0]), -14, 52);
    expect(syscall(54, [dirfd, name, keep, keep, 1]), -22, 53);
    let disk_file = c"/c-vfs-probe".as_ptr() as usize;
    expect(syscall(53, [99, disk_file, 0o600, 0, 0]), -30, 54);
    expect(syscall(54, [99, disk_file, keep, 0, 0]), -30, 55);
    expect(syscall(57, [fd, 0, 0, 0, 0]), 0, 56);
    expect(syscall(57, [dirfd, 0, 0, 0, 0]), 0, 57);
}

fn creation_mode(cwd: usize) {
    let name = c"create-mode".as_ptr() as usize;
    let mut stat = [0u32; 32];
    let output = stat.as_mut_ptr() as usize;
    let fd = syscall(56, [cwd, name, 0o302, 0o47744, 0]);
    if fd < 0 {
        finish(68);
    }
    expect(syscall(80, [fd as usize, output, 0, 0, 0]), 0, 69);
    expect(stat[4] as isize, 0o107744, 70);
    expect(syscall(57, [fd as usize, 0, 0, 0, 0]), 0, 71);
    // O_CREAT on an existing inode does not apply the supplied mode.
    let fd = syscall(56, [cwd, name, 0o100, 0o600, 0]);
    if fd < 0 {
        finish(72);
    }
    expect(syscall(80, [fd as usize, output, 0, 0, 0]), 0, 73);
    expect(stat[4] as isize, 0o107744, 74);
    expect(syscall(57, [fd as usize, 0, 0, 0, 0]), 0, 75);
}

fn exchange(cwd: usize) {
    let left = c"meta-dir/file".as_ptr() as usize;
    let right = c"exchange-file".as_ptr() as usize;
    let dir = c"meta-dir".as_ptr() as usize;
    let left_fd = syscall(56, [cwd, left, 2, 0, 0]);
    let right_fd = syscall(56, [cwd, right, 0o102, 0o600, 0]);
    if left_fd < 0 || right_fd < 0 {
        finish(58);
    }
    let (left_fd, right_fd) = (left_fd as usize, right_fd as usize);
    expect(
        syscall(64, [left_fd, b"l".as_ptr() as usize, 1, 0, 0]),
        1,
        59,
    );
    expect(
        syscall(64, [right_fd, b"r".as_ptr() as usize, 1, 0, 0]),
        1,
        60,
    );
    expect(syscall(276, [cwd, dir, cwd, left, 2]), -22, 61);
    expect(syscall(276, [cwd, left, cwd, right, 2]), 0, 62);
    expect(
        syscall(276, [cwd, right, cwd, c"missing".as_ptr() as usize, 2]),
        -2,
        63,
    );

    for (path, before, after) in [(left, b'l', b'r'), (right, b'r', b'l')] {
        let old_fd = if path == left { left_fd } else { right_fd };
        let new_fd = syscall(56, [cwd, path, 0, 0, 0]);
        if new_fd < 0 {
            finish(64);
        }
        let new_fd = new_fd as usize;
        for (fd, expected) in [(old_fd, before), (new_fd, after)] {
            let mut byte = 0u8;
            expect(
                syscall(67, [fd, &mut byte as *mut u8 as usize, 1, 0, 0]),
                1,
                65,
            );
            if byte != expected {
                finish(66);
            }
            expect(syscall(57, [fd, 0, 0, 0, 0]), 0, 67);
        }
    }
}

fn kernel_sysctls(cwd: usize) {
    let dirpath = c"/proc/sys/kernel".as_ptr() as usize;
    let dir = syscall(56, [cwd, dirpath, 0o200000, 0, 0]);
    if dir < 0 {
        finish(76);
    }
    let dir = dir as usize;
    expect(syscall(49, [dirpath, 0, 0, 0, 0]), 0, 77);
    let mut text = [0; 64];
    let ptr = text.as_mut_ptr() as usize;
    let path_len = b"/proc/sys/kernel\0".len();
    expect(
        syscall(17, [ptr, text.len(), 0, 0, 0]),
        path_len as isize,
        78,
    );
    if &text[..path_len] != b"/proc/sys/kernel\0" {
        finish(79);
    }
    expect(syscall(49, [c"/".as_ptr() as usize, 0, 0, 0, 0]), 0, 80);

    let pid_max = c"../kernel/pid_max".as_ptr() as usize;
    let fd = syscall(56, [dir, pid_max, 0, 0, 0]);
    if fd < 0 {
        finish(81);
    }
    let fd = fd as usize;
    expect(syscall(63, [fd, ptr, 1, 0, 0]), 1, 82);
    let tail = syscall(63, [fd, ptr + 1, text.len() - 1, 0, 0]);
    if tail <= 0 || text.get(tail as usize) != Some(&b'\n') {
        finish(83);
    }
    let mut max = 0u64;
    for &digit in text.get(..tail as usize).unwrap_or_default() {
        if !digit.is_ascii_digit() || max >= i32::MAX as u64 {
            finish(84);
        }
        max = max * 10 + u64::from(digit - b'0');
    }
    if max <= syscall(172, [0; 5]) as u64 || max > i32::MAX as u64 {
        finish(84);
    }
    expect(syscall(63, [fd, ptr, text.len(), 0, 0]), 0, 85);
    expect(syscall(57, [fd, 0, 0, 0, 0]), 0, 86);
    expect(syscall(56, [dir, pid_max, 1, 0, 0]), -30, 87);

    let tainted = c"tainted".as_ptr() as usize;
    let fd = syscall(56, [dir, tainted, 2 | 0o1000, 0, 0]);
    if fd < 0 {
        finish(88);
    }
    let fd = fd as usize;
    // Linux TAINT_USER. The second open sees the live, sticky boot value.
    expect(syscall(64, [fd, b"64\n".as_ptr() as usize, 3, 0, 0]), 3, 89);
    expect(syscall(57, [fd, 0, 0, 0, 0]), 0, 90);
    let fd = syscall(56, [dir, tainted, 2, 0, 0]);
    if fd < 0 {
        finish(91);
    }
    let fd = fd as usize;
    expect(syscall(64, [fd, b"0\n".as_ptr() as usize, 2, 0, 0]), 2, 92);
    expect(syscall(57, [fd, 0, 0, 0, 0]), 0, 93);
    let fd = syscall(56, [dir, tainted, 0, 0, 0]);
    if fd < 0 {
        finish(94);
    }
    let fd = fd as usize;
    expect(syscall(63, [fd, ptr, text.len(), 0, 0]), 3, 95);
    if &text[..3] != b"64\n" {
        finish(96);
    }
    expect(syscall(57, [fd, 0, 0, 0, 0]), 0, 97);
    expect(syscall(57, [dir, 0, 0, 0, 0]), 0, 98);
}

fn check_proc(cwd: usize, path: &core::ffi::CStr, expected: &[u8], present: bool, step: usize) {
    let fd = syscall(56, [cwd, path.as_ptr() as usize, 0, 0, 0]);
    if fd < 0 {
        finish(step);
    }
    let mut text = [0; 640];
    let count = syscall(
        63,
        [fd as usize, text.as_mut_ptr() as usize, text.len(), 0, 0],
    );
    let Some(text) = text.get(..count as usize) else {
        finish(step);
    };
    let found = (0..text.len()).any(|start| {
        text.get(start..)
            .is_some_and(|suffix| suffix.starts_with(expected))
    });
    if text.is_empty() || found != present {
        finish(step);
    }
    let mut extra = 0u8;
    expect(
        syscall(63, [fd as usize, &mut extra as *mut u8 as usize, 1, 0, 0]),
        0,
        step,
    );
    expect(syscall(57, [fd as usize, 0, 0, 0, 0]), 0, step);
}

fn mount_and_fifo(cwd: usize) {
    let target = c"/tmp/c-tmpfs".as_ptr() as usize;
    let kind = c"tmpfs".as_ptr() as usize;
    let covered = c"/tmp/c-tmpfs/covered".as_ptr() as usize;
    let inside = c"/tmp/c-tmpfs/data".as_ptr() as usize;
    let fifo = c"/tmp/c-tmpfs/fifo".as_ptr() as usize;
    let outside = c"/tmp/c-outside".as_ptr() as usize;
    expect(syscall(34, [cwd, target, 0o700, 0, 0]), 0, 150);
    let original = syscall(56, [cwd, covered, 0o102, 0o600, 0]);
    if original < 0 {
        finish(151);
    }
    expect(syscall(57, [original as usize, 0, 0, 0, 0]), 0, 152);
    expect(syscall(40, [0, target, kind, 0, 0]), 0, 153);
    check_proc(
        cwd,
        c"/proc/self/mounts",
        b"tmpfs /tmp/c-tmpfs tmpfs rw",
        true,
        200,
    );
    expect(syscall(56, [cwd, covered, 0, 0, 0]), -2, 154);
    let fd = syscall(56, [cwd, inside, 0o102, 0o600, 0]);
    if fd < 0 {
        finish(155);
    }
    let fd = fd as usize;
    expect(syscall(64, [fd, b"mount".as_ptr() as usize, 5, 0, 0]), 5, 156);
    expect(syscall(40, [0, target, 0, 33, 0]), -16, 157);
    expect(syscall(37, [cwd, inside, cwd, outside, 0]), -18, 158);
    expect(syscall(38, [cwd, inside, cwd, outside, 0]), -18, 159);
    expect(syscall(57, [fd, 0, 0, 0, 0]), 0, 160);
    expect(syscall(40, [0, target, 0, 33, 0]), 0, 161);
    check_proc(
        cwd,
        c"/proc/self/mounts",
        b"tmpfs /tmp/c-tmpfs tmpfs ro",
        true,
        201,
    );
    expect(syscall(48, [cwd, target, 2, 0, 0]), -30, 162);
    expect(syscall(56, [cwd, inside, 1, 0, 0]), -30, 163);
    expect(syscall(56, [cwd, covered, 0o102, 0o600, 0]), -30, 164);
    expect(syscall(35, [cwd, inside, 0, 0, 0]), -30, 165);
    expect(syscall(45, [inside, 1, 0, 0, 0]), -30, 166);
    expect(syscall(53, [cwd, inside, 0o777, 0, 0]), -30, 167);
    expect(syscall(33, [cwd, fifo, 0o010600, 0, 0]), -30, 168);
    let mut statfs = [0u64; 15];
    expect(syscall(43, [inside, statfs.as_mut_ptr() as usize, 0, 0, 0]), 0, 169);
    if statfs[0] != 0x0102_1994 || statfs[10] & 1 == 0 {
        finish(170);
    }
    let read = syscall(56, [cwd, inside, 0, 0, 0]);
    if read < 0 {
        finish(171);
    }
    let mut data = [0; 5];
    expect(syscall(63, [read as usize, data.as_mut_ptr() as usize, 5, 0, 0]), 5, 172);
    if &data != b"mount" {
        finish(173);
    }
    expect(syscall(39, [target, 0, 0, 0, 0]), -16, 174);
    expect(syscall(57, [read as usize, 0, 0, 0, 0]), 0, 175);
    expect(syscall(49, [target, 0, 0, 0, 0]), 0, 176);
    let mut path = [0u8; 32];
    expect(syscall(17, [path.as_mut_ptr() as usize, path.len(), 0, 0, 0]), 13, 177);
    if &path[..13] != b"/tmp/c-tmpfs\0" {
        finish(178);
    }
    expect(syscall(49, [c"..".as_ptr() as usize, 0, 0, 0, 0]), 0, 179);
    expect(syscall(17, [path.as_mut_ptr() as usize, path.len(), 0, 0, 0]), 5, 180);
    if &path[..5] != b"/tmp\0" {
        finish(181);
    }
    expect(syscall(40, [0, target, 0, 32, 0]), 0, 182);
    check_proc(
        cwd,
        c"/proc/self/mounts",
        b"tmpfs /tmp/c-tmpfs tmpfs rw",
        true,
        202,
    );

    // A blocking opener must stay associated with the original FIFO across
    // wakeup, even if the peer has already written, unlinked and closed it.
    expect(syscall(33, [cwd, fifo, 0o010640, 0, 0]), 0, 183);
    expect(syscall(56, [cwd, fifo, 0o4001, 0, 0]), -6, 184);
    let child = syscall(220, [17, 0, 0, 0, 0]);
    if child < 0 {
        finish(185);
    }
    if child == 0 {
        let writer = syscall(56, [cwd, fifo, 1, 0, 0]);
        if writer < 0 {
            finish(1);
        }
        expect(syscall(35, [cwd, fifo, 0, 0, 0]), 0, 2);
        expect(syscall(64, [writer as usize, b"pipe!".as_ptr() as usize, 5, 0, 0]), 5, 3);
        finish(0);
    }
    let reader = syscall(56, [cwd, fifo, 0, 0, 0]);
    if reader < 0 {
        finish(186);
    }
    let reader = reader as usize;
    expect(syscall(63, [reader, data.as_mut_ptr() as usize, 5, 0, 0]), 5, 187);
    if &data != b"pipe!" {
        finish(188);
    }
    let mut status = -1i32;
    expect(syscall(260, [child as usize, &mut status as *mut i32 as usize, 0, 0, 0]), child, 189);
    expect(status as isize, 0, 190);
    expect(syscall(63, [reader, data.as_mut_ptr() as usize, 5, 0, 0]), 0, 191);
    let mut stat = [0u64; 16];
    expect(syscall(80, [reader, stat.as_mut_ptr() as usize, 0, 0, 0]), 0, 192);
    if stat[2] as u32 != 0o010640 || stat[2] >> 32 != 0 {
        finish(193);
    }
    expect(syscall(56, [cwd, fifo, 0o4000, 0, 0]), -2, 194);
    expect(syscall(57, [reader, 0, 0, 0, 0]), 0, 195);
    expect(syscall(39, [target, 0, 0, 0, 0]), 0, 196);
    check_proc(
        cwd,
        c"/proc/self/mounts",
        b"tmpfs /tmp/c-tmpfs tmpfs rw",
        false,
        203,
    );
    expect(syscall(56, [cwd, inside, 0, 0, 0]), -2, 197);
    expect(syscall(48, [cwd, covered, 2, 0, 0]), 0, 198);
    expect(syscall(49, [c"/".as_ptr() as usize, 0, 0, 0, 0]), 0, 199);
}

#[unsafe(no_mangle)]
extern "C" fn _start() -> ! {
    let cwd = -100isize as usize;
    #[cfg(target_arch = "riscv64")]
    let cpu = b"architecture\t: riscv64".as_slice();
    #[cfg(target_arch = "loongarch64")]
    let cpu = b"CPU Family\t\t: LoongArch".as_slice();
    check_proc(cwd, c"/proc/cpuinfo", cpu, true, 204);
    check_proc(cwd, c"/proc/self/status", b"Threads:\t1\n", true, 205);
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
    // The preallocation probe uses the full page pool, so all earlier file
    // descriptions must be closed and their temporary entries removed.
    preallocation(cwd);
    mount_and_fifo(cwd);
    vector_offsets(cwd);
    permissions(cwd);
    creation_mode(cwd);
    exchange(cwd);
    kernel_sysctls(cwd);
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
