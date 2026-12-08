// SPDX-License-Identifier: GPL-3.0-only
#![no_std]
#![no_main]
#![allow(dead_code)]
use core::arch::asm;
use core::ptr::read_volatile;
#[cfg(not(any(exec_parent, exec_child)))]
use core::ptr::write_volatile;

const CWD: usize = (-100isize) as usize;
const PAGE: usize = 4096;

fn sys(id: usize, [a, b, c, d, e, f]: [usize; 6]) -> isize {
    let result;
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

fn finish(step: usize) -> ! {
    sys(93, [step, 0, 0, 0, 0, 0]);
    loop {
        core::hint::spin_loop();
    }
}

fn expect(got: isize, want: isize, step: usize) {
    if got != want {
        finish(step);
    }
}

fn open(path: &core::ffi::CStr, flags: usize) -> isize {
    sys(56, [CWD, path.as_ptr() as usize, flags, 0o600, 0, 0])
}

fn file(path: &core::ffi::CStr, flags: usize, step: usize) -> usize {
    let fd = open(path, flags);
    if fd < 0 {
        finish(step);
    }
    fd as usize
}

fn getcwd(want: &[u8], step: usize) {
    let mut data = [0; 32];
    expect(
        sys(17, [data.as_mut_ptr() as usize, data.len(), 0, 0, 0, 0]),
        want.len() as isize,
        step,
    );
    if &data[..want.len()] != want {
        finish(step);
    }
}

fn chdir(path: &core::ffi::CStr, step: usize) {
    expect(sys(49, [path.as_ptr() as usize, 0, 0, 0, 0, 0]), 0, step);
}

fn truncate(fd: usize, size: usize, step: usize) {
    expect(sys(46, [fd, size, 0, 0, 0, 0]), 0, step);
}

fn map(fd: usize, length: usize, step: usize) -> usize {
    let va = sys(222, [0, length, 3, 1, fd, 0]);
    if va <= 0 {
        finish(step);
    }
    va as usize
}

fn unmap(va: usize, len: usize, step: usize) {
    expect(sys(215, [va, len, 0, 0, 0, 0]), 0, step);
}

fn close(fd: usize, step: usize) {
    expect(sys(57, [fd, 0, 0, 0, 0, 0]), 0, step);
}

fn read(fd: usize, want: u8, step: usize) {
    let mut byte = 0u8;
    expect(
        sys(63, [fd, &mut byte as *mut u8 as usize, 1, 0, 0, 0]),
        1,
        step,
    );
    if byte != want {
        finish(step);
    }
}

fn byte(va: usize, want: u8, step: usize) {
    if unsafe { read_volatile(va as *const u8) } != want {
        finish(step);
    }
}

fn marker(marker: &[u8]) {
    expect(
        sys(64, [1, marker.as_ptr() as usize, marker.len(), 0, 0, 0]),
        marker.len() as isize,
        99,
    );
}

#[cfg(not(any(exec_parent, exec_child)))]
fn proc_stat(path: &core::ffi::CStr, comm: &str, ids: [isize; 4], step: usize) {
    let fd = file(path, 0, step);
    let mut buffer = [0; 512];
    let n = sys(
        63,
        [fd, buffer.as_mut_ptr() as usize, buffer.len(), 0, 0, 0],
    );
    if n < 1 {
        finish(step);
    }
    close(fd, step);
    let Some(text) = buffer.get(..n as usize) else {
        finish(step)
    };
    let Some(open) = text.iter().position(|&b| b == b'(') else {
        finish(step)
    };
    let Some(end) = text.iter().rposition(|&b| b == b')') else {
        finish(step)
    };
    if text.get(open + 1..end) != Some(comm.as_bytes()) {
        finish(step);
    }
    let number = |field: &[u8]| -> isize {
        let mut value = 0isize;
        for &b in field {
            if !b.is_ascii_digit() {
                finish(step)
            }
            value = value
                .wrapping_mul(10)
                .wrapping_add(isize::from(b.wrapping_sub(b'0')));
        }
        value
    };
    let Some(pid) = text.get(..open.wrapping_sub(1)) else {
        finish(step)
    };
    let Some(rest) = text.get(end + 4..) else {
        finish(step)
    };
    let [pid_id, ppid, pgid, sid] = ids;
    expect(number(pid), pid_id, step);
    let mut fields = rest.split(|&b| b == b' ');
    for want in [ppid, pgid, sid] {
        let Some(field) = fields.next() else {
            finish(step)
        };
        expect(number(field), want, step);
    }
    if fields.count() != 46 {
        finish(step);
    }
}

#[cfg(not(any(exec_parent, exec_child)))]
fn check_flock() {
    const LOCK_SH: usize = 1;
    const LOCK_EX: usize = 2;
    const LOCK_NB: usize = 4;
    let first = file(c"/lock-file", 0o102, 184);
    let independent = file(c"/lock-file", 2, 185);
    expect(sys(32, [first, LOCK_SH, 0, 0, 0, 0]), 0, 186);
    expect(sys(32, [independent, LOCK_SH, 0, 0, 0, 0]), 0, 187);
    expect(sys(32, [first, LOCK_EX | LOCK_NB, 0, 0, 0, 0]), -11, 188);
    expect(
        sys(32, [independent, LOCK_EX | LOCK_NB, 0, 0, 0, 0]),
        0,
        189,
    );
    close(first, 190);
    let duplicated = sys(23, [independent, 0, 0, 0, 0, 0]);
    if duplicated < 0 {
        finish(191);
    }
    let duplicate = duplicated as usize;
    let mut pipe = [0i32; 2];
    expect(sys(59, [pipe.as_mut_ptr() as usize, 0, 0, 0, 0, 0]), 0, 192);
    let [rx, tx] = pipe.map(|fd| fd as usize);
    let child = sys(220, [17, 0, 0, 0, 0, 0]);
    if child < 0 {
        finish(193);
    }
    if child == 0 {
        close(independent, 194);
        close(duplicate, 195);
        let competing = file(c"/lock-file", 2, 196);
        expect(
            sys(32, [competing, LOCK_EX | LOCK_NB, 0, 0, 0, 0]),
            -11,
            197,
        );
        expect(sys(64, [tx, b"R".as_ptr() as usize, 1, 0, 0, 0]), 1, 198);
        expect(sys(32, [competing, LOCK_EX, 0, 0, 0, 0]), 0, 199);
        close(competing, 200);
        finish(0);
    }
    read(rx, b'R', 201);
    sys(124, [0; 6]);
    close(independent, 202);
    let probe = file(c"/lock-file", 0, 203);
    expect(sys(32, [probe, LOCK_SH | LOCK_NB, 0, 0, 0, 0]), -11, 204);
    close(duplicate, 205);
    let mut status = -1i32;
    expect(
        sys(
            260,
            [child as usize, &mut status as *mut i32 as usize, 0, 0, 0, 0],
        ),
        child,
        206,
    );
    expect(status as isize, 0, 207);
    expect(sys(32, [probe, LOCK_EX | LOCK_NB, 0, 0, 0, 0]), 0, 208);
    close(probe, 209);
    close(rx, 210);
    close(tx, 211);
}

#[cfg(not(any(exec_parent, exec_child)))]
fn large_transfer() {
    let fd = file(c"large", 0o102, 100);
    let scratch = sys(222, [0, 4 * PAGE, 3, 0x22, usize::MAX, 0]);
    if scratch <= 0 {
        finish(101);
    }
    let scratch = scratch as usize;
    let size = 2 * PAGE + 509;
    for (offset, value) in [(0, b'a'), (PAGE, b'b'), (2 * PAGE, b'c'), (size - 1, b'd')] {
        unsafe { write_volatile((scratch + offset) as *mut u8, value) };
    }
    expect(sys(64, [fd, scratch, size, 0, 0, 0]), size as isize, 102);
    expect(sys(62, [fd, 0, 2, 0, 0, 0]), size as isize, 103);
    let mapped = map(fd, size, 104);
    byte(mapped + 2 * PAGE, b'c', 105);
    byte(mapped + size - 1, b'd', 106);
    unsafe { write_volatile((mapped + 2 * PAGE) as *mut u8, b'x') };
    expect(
        sys(67, [fd, scratch, 3 * PAGE, 0, 0, 0]),
        size as isize,
        107,
    );
    byte(scratch, b'a', 108);
    byte(scratch + PAGE, b'b', 109);
    byte(scratch + 2 * PAGE, b'x', 110);
    byte(scratch + size - 1, b'd', 111);
    expect(sys(62, [fd, 0, 1, 0, 0, 0]), size as isize, 112);

    expect(sys(226, [scratch + PAGE, PAGE, 0, 0, 0, 0]), 0, 113);
    expect(
        sys(67, [fd, scratch, 2 * PAGE, 0, 0, 0]),
        PAGE as isize,
        114,
    );
    expect(
        sys(64, [fd, scratch, 2 * PAGE, 0, 0, 0]),
        PAGE as isize,
        115,
    );
    expect(sys(64, [fd, scratch + PAGE, 1, 0, 0, 0]), -14, 116);
    expect(sys(62, [fd, 0, 1, 0, 0, 0]), (size + PAGE) as isize, 117);
    expect(sys(62, [fd, 0, 2, 0, 0, 0]), (size + PAGE) as isize, 118);
    let limit = i64::MAX as usize;
    expect(sys(68, [fd, scratch, 2, limit - 1, 0, 0]), 1, 119);
    expect(sys(68, [fd, scratch, 1, limit, 0, 0]), -27, 120);
    expect(sys(62, [fd, 0, 2, 0, 0, 0]), limit as isize, 121);
    unmap(mapped, size, 122);
    unmap(scratch, 4 * PAGE, 123);
    close(fd, 124);
    expect(
        sys(35, [CWD, c"large".as_ptr() as usize, 0, 0, 0, 0]),
        0,
        125,
    );
}

#[cfg(all(target_arch = "riscv64", not(any(exec_parent, exec_child))))]
fn locked_mapping() {
    let map = sys(222, [0, 3 * PAGE, 3, 0x22, usize::MAX, 0]);
    if map <= 0 {
        finish(137);
    }
    let base = map as usize;
    let middle = base + PAGE;
    expect(sys(228, [base, 3 * PAGE, 0, 0, 0, 0]), 0, 138);
    expect(sys(227, [base, 3 * PAGE, 6, 0, 0, 0]), -16, 139);
    expect(sys(227, [base, 3 * PAGE, 4, 0, 0, 0]), 0, 140);
    expect(sys(229, [middle + 1, 1, 0, 0, 0, 0]), 0, 141);
    expect(sys(227, [middle, PAGE, 6, 0, 0, 0]), 0, 142);
    expect(sys(227, [middle, PAGE + 1, 2, 0, 0, 0]), -16, 143);
    expect(sys(226, [base, PAGE, 0, 0, 0, 0]), 0, 144);
    expect(sys(227, [base, PAGE, 6, 0, 0, 0]), -16, 145);
    unmap(base, PAGE, 146);
    let tail = base + 2 * PAGE;
    expect(
        sys(222, [tail, PAGE, 3, 0x32, usize::MAX, 0]),
        tail as isize,
        147,
    );
    expect(sys(227, [middle, 2 * PAGE, 6, 0, 0, 0]), 0, 148);
    expect(sys(222, [base, PAGE, 3, 0x100022, usize::MAX, 0]), map, 149);
    expect(sys(227, [base, PAGE, 6, 0, 0, 0]), 0, 150);
    unmap(base, 3 * PAGE, 151);
}

#[cfg(not(any(exec_parent, exec_child)))]
#[unsafe(no_mangle)]
extern "C" fn _start() -> ! {
    chdir(c"/parent", 1);
    large_transfer();
    #[cfg(hard_links)]
    check_hard_links();
    check_flock();
    #[cfg(record_locks)]
    check_record_locks();
    #[cfg(file_leases)]
    check_file_leases();
    #[cfg(target_arch = "riscv64")]
    locked_mapping();
    let fd = file(c"data", 0o102, 2);
    expect(sys(64, [fd, b"abc".as_ptr() as usize, 3, 0, 0, 0]), 3, 3);
    truncate(fd, 3 * PAGE, 4);
    expect(sys(62, [fd, 0, 0, 0, 0, 0]), 0, 5);
    let other = file(c"data", 2, 6);
    let first = map(fd, 3 * PAGE, 7);
    let second = map(other, 3 * PAGE, 8);
    byte(first, b'a', 9);
    unsafe {
        write_volatile((first + PAGE) as *mut u8, b'x');
    }
    expect(sys(227, [first, PAGE + 1, 4, 0, 0, 0]), 0, 126);
    expect(sys(227, [second, PAGE, 3, 0, 0, 0]), 0, 127);
    expect(sys(227, [first, PAGE, 5, 0, 0, 0]), -22, 128);
    expect(sys(227, [first, PAGE, 8, 0, 0, 0]), -22, 129);
    expect(sys(227, [first + 1, 0, 4, 0, 0, 0]), -22, 130);
    expect(sys(227, [first, usize::MAX, 4, 0, 0, 0]), -12, 131);
    byte(second + PAGE, b'x', 10);
    let mut value = 0u8;
    expect(
        sys(67, [other, &mut value as *mut u8 as usize, 1, PAGE, 0, 0]),
        1,
        11,
    );
    if value != b'x' {
        finish(12);
    }
    expect(
        sys(68, [other, b"z".as_ptr() as usize, 1, 2 * PAGE, 0, 0]),
        1,
        13,
    );
    byte(first + 2 * PAGE, b'z', 14);
    read(fd, b'a', 15);
    #[cfg(target_arch = "riscv64")]
    {
        expect(sys(228, [first, PAGE, 0, 0, 0, 0]), 0, 152);
        expect(sys(227, [first, PAGE, 6, 0, 0, 0]), -16, 153);
        expect(sys(227, [second, PAGE, 6, 0, 0, 0]), 0, 154);
    }

    let pid = sys(172, [0; 6]);
    let supervisor = sys(173, [0; 6]);
    let group = |p| sys(155, [p as usize, 0, 0, 0, 0, 0]);
    let session = |p| sys(156, [p as usize, 0, 0, 0, 0, 0]);
    proc_stat(
        c"/proc/1/stat",
        "suite-init",
        [supervisor, 0, group(supervisor), session(supervisor)],
        181,
    );
    proc_stat(
        c"/proc/self/stat",
        "vfs-review",
        [pid, supervisor, group(pid), session(pid)],
        182,
    );

    let child = sys(220, [17, 0, 0, 0, 0, 0]);
    if child < 0 {
        finish(16);
    }
    if child == 0 {
        let child_pid = sys(172, [0; 6]);
        proc_stat(
            c"/proc/self/stat",
            "vfs-review",
            [child_pid, pid, group(child_pid), session(child_pid)],
            183,
        );
        #[cfg(target_arch = "riscv64")]
        expect(sys(227, [first, PAGE, 6, 0, 0, 0]), 0, 155);
        getcwd(b"/parent\0", 17);
        read(fd, b'b', 18);
        chdir(c"/child", 19);
        getcwd(b"/child\0", 20);
        unsafe {
            write_volatile(second as *mut u8, b'm');
        }
        close(fd, 21);
        close(other, 22);
        // Both mappings remain intentionally installed at process exit.
        finish(0);
    }
    let mut status = -1i32;
    let status_ptr = &mut status as *mut i32 as usize;
    expect(
        sys(260, [child as usize, status_ptr, 0, 0, 0, 0]),
        child,
        23,
    );
    expect(status as isize, 0, 24);
    getcwd(b"/parent\0", 25);
    read(fd, b'c', 26);
    byte(first, b'm', 27);
    #[cfg(target_arch = "riscv64")]
    {
        expect(sys(227, [first, PAGE, 6, 0, 0, 0]), -16, 156);
        expect(sys(229, [first, PAGE, 0, 0, 0, 0]), 0, 157);
        expect(sys(227, [first, PAGE, 6, 0, 0, 0]), 0, 158);
    }

    expect(sys(226, [first + PAGE, PAGE, 0, 0, 0, 0]), 0, 132);
    expect(sys(227, [first + PAGE, PAGE, 4, 0, 0, 0]), 0, 133);
    unmap(first + PAGE, PAGE, 28);
    expect(sys(227, [first, 3 * PAGE, 4, 0, 0, 0]), -12, 134);
    expect(sys(227, [first + PAGE, 0, 0, 0, 0, 0]), 0, 135);
    let middle = sys(222, [first + PAGE, PAGE, 3, 0x100022, usize::MAX, 0]);
    expect(middle, (first + PAGE) as isize, 29);
    byte(middle as usize, 0, 30);
    byte(first + 2 * PAGE, b'z', 31);
    byte(second + PAGE, b'x', 32);
    unmap(middle as usize, PAGE, 33);
    expect(
        sys(
            38,
            [
                CWD,
                c"data".as_ptr() as usize,
                CWD,
                c"renamed".as_ptr() as usize,
                0,
                0,
            ],
        ),
        0,
        34,
    );
    expect(open(c"data", 0), -2, 35);
    expect(
        sys(35, [CWD, c"renamed".as_ptr() as usize, 0, 0, 0, 0]),
        0,
        36,
    );
    expect(open(c"renamed", 0), -2, 37);
    expect(sys(62, [fd, 0, 0, 0, 0, 0]), 0, 38);
    read(fd, b'm', 39);
    close(fd, 40);
    expect(sys(227, [first, PAGE, 4, 0, 0, 0]), 0, 136);
    byte(first, b'm', 41);
    unmap(first, PAGE, 42);
    unmap(first + 2 * PAGE, PAGE, 43);
    unmap(second, 3 * PAGE, 44);
    // A leaked child pin makes this operation return EBUSY.
    truncate(other, 0, 45);
    close(other, 46);
    marker(b"VFS review shared offsets cwd mappings and exit verified\n");
    finish(0)
}

#[cfg(exec_parent)]
#[unsafe(no_mangle)]
extern "C" fn _start() -> ! {
    chdir(c"/parent", 51);
    let fd = file(c"exec-data", 0o102, 52);
    expect(fd as isize, 3, 53);
    expect(sys(64, [fd, b"q".as_ptr() as usize, 1, 0, 0, 0]), 1, 54);
    expect(sys(62, [fd, 0, 0, 0, 0, 0]), 0, 55);
    expect(file(c"exec-data", 0o2000000, 56) as isize, 4, 57);
    #[cfg(record_locks)]
    expect(file(c"exec-kept", 0o102, 212) as isize, 5, 212);
    let path = c"/exec-child";
    let argv = [path.as_ptr() as usize, 0];
    let envp = [0usize];
    let failed = sys(
        221,
        [
            c"/does-not-exist".as_ptr() as usize,
            argv.as_ptr() as usize,
            envp.as_ptr() as usize,
            0,
            0,
            0,
        ],
    );
    if failed == -38 {
        marker(b"VFS review execve unavailable at this commit\n");
        finish(0);
    }
    expect(failed, -2, 58);
    expect(sys(25, [4, 1, 0, 0, 0, 0]), 1, 59);
    getcwd(b"/parent\0", 60);
    // Exec the immutable image twice from separate children in one case.
    // The second child may reuse the staging bytes, but still gets a fresh
    // address space and the same close-on-exec behavior.
    for _ in 0..2 {
        expect(sys(62, [fd, 0, 0, 0, 0, 0]), 0, 65);
        let child = sys(220, [17, 0, 0, 0, 0, 0]);
        if child < 0 {
            finish(66);
        }
        if child == 0 {
            #[cfg(record_locks)]
            for lock_fd in [fd, 5] {
                expect(record(lock_fd, 6, &mut Record::new(1, 0, 0, 0)), 0, 213);
            }
            sys(
                221,
                [
                    path.as_ptr() as usize,
                    argv.as_ptr() as usize,
                    envp.as_ptr() as usize,
                    0,
                    0,
                    0,
                ],
            );
            finish(61);
        }
        let mut status = -1i32;
        expect(
            sys(
                260,
                [child as usize, &mut status as *mut i32 as usize, 0, 0, 0, 0],
            ),
            child,
            67,
        );
        expect(status as isize, 0, 68);
        expect(sys(25, [4, 1, 0, 0, 0, 0]), 1, 69);
    }
    finish(0)
}

#[cfg(exec_child)]
#[unsafe(no_mangle)]
extern "C" fn _start() -> ! {
    getcwd(b"/parent\0", 62);
    read(3, b'q', 63);
    expect(sys(25, [4, 1, 0, 0, 0, 0]), -9, 64);
    #[cfg(record_locks)]
    {
        let child = sys(220, [17, 0, 0, 0, 0, 0]);
        if child == 0 {
            expect(record(3, 6, &mut Record::new(1, 0, 0, 0)), 0, 214);
            expect(record(5, 6, &mut Record::new(1, 0, 0, 0)), -11, 215);
            finish(0);
        }
        reap(child, 216);
    }
    marker(b"VFS review execve retained cwd and ordinary fd and closed CLOEXEC\n");
    finish(0)
}

#[cfg(all(hard_links, not(any(exec_parent, exec_child))))]
fn check_hard_links() {
    let original = c"link-original";
    let alias = c"link-alias";
    let moved = c"/child/link-moved";
    let symbolic = c"link-symbolic";
    let copied_link = c"link-symbolic-copy";
    let followed = c"link-followed";

    let at = |path: &core::ffi::CStr| path.as_ptr() as usize;
    let link = |old, new, flags| sys(37, [CWD, at(old), CWD, at(new), flags, 0]);
    let unlink = |path| sys(35, [CWD, at(path), 0, 0, 0, 0]);
    let stat = |fd| {
        let mut stat = [0u8; 128];
        expect(
            sys(80, [fd, stat.as_mut_ptr() as usize, 0, 0, 0, 0]),
            0,
            212,
        );
        (
            u64::from_le_bytes(stat[8..16].try_into().unwrap()),
            u32::from_le_bytes(stat[20..24].try_into().unwrap()),
        )
    };

    let fd = file(original, 0o102, 212);
    expect(link(original, alias, 0), 0, 213);
    let other = file(alias, 2, 213);
    if stat(fd) != stat(other) || stat(fd).1 != 2 {
        finish(214);
    }
    expect(sys(64, [fd, b"R".as_ptr() as usize, 1, 0, 0, 0]), 1, 215);
    read(other, b'R', 215);
    expect(sys(38, [CWD, at(alias), CWD, at(moved), 0, 0]), 0, 216);
    expect(open(alias, 0), -2, 216);
    expect(sys(38, [CWD, at(original), CWD, at(moved), 0, 0]), 0, 217);
    if stat(fd).1 != 2 {
        finish(217);
    }
    expect(sys(36, [at(original), CWD, at(symbolic), 0, 0, 0]), 0, 218);
    expect(link(symbolic, followed, 0x400), 0, 218);
    expect(link(symbolic, copied_link, 0), 0, 219);
    let mut data = [0u8; 32];
    expect(
        sys(
            78,
            [
                CWD,
                at(copied_link),
                data.as_mut_ptr() as usize,
                data.len(),
                0,
                0,
            ],
        ),
        original.to_bytes().len() as isize,
        219,
    );
    if &data[..original.to_bytes().len()] != original.to_bytes() || stat(fd).1 != 3 {
        finish(219);
    }
    expect(unlink(original), 0, 220);
    expect(unlink(moved), 0, 220);
    if stat(other).1 != 1 {
        finish(220);
    }
    expect(unlink(followed), 0, 221);
    if stat(fd).1 != 0 || stat(fd).0 != stat(other).0 {
        finish(221);
    }
    expect(sys(62, [other, 0, 0, 0, 0, 0]), 0, 222);
    read(other, b'R', 222);
    close(fd, 222);
    close(other, 222);
}

#[cfg(record_locks)]
#[repr(C)]
struct Record {
    kind: i16,
    whence: i16,
    pad: i32,
    start: i64,
    len: i64,
    pid: i32,
    tail: i32,
}

#[cfg(record_locks)]
impl Record {
    fn new(kind: i16, whence: i16, start: i64, len: i64) -> Self {
        Self {
            kind,
            whence,
            pad: 0,
            start,
            len,
            pid: 0,
            tail: 0,
        }
    }
}

#[cfg(record_locks)]
fn record(fd: usize, cmd: usize, lock: &mut Record) -> isize {
    sys(25, [fd, cmd, lock as *mut Record as usize, 0, 0, 0])
}

#[cfg(any(record_locks, file_leases))]
fn reap(child: isize, step: usize) {
    if child <= 0 {
        finish(step);
    }
    let mut status = -1i32;
    expect(
        sys(
            260,
            [child as usize, &mut status as *mut i32 as usize, 0, 0, 0, 0],
        ),
        child,
        step,
    );
    if status != 0 {
        finish((status as usize >> 8).clamp(1, 255));
    }
}

#[cfg(all(record_locks, not(any(exec_parent, exec_child))))]
extern "C" fn lock_signal(_: usize) {}

#[cfg(all(record_locks, not(any(exec_parent, exec_child))))]
fn check_record_locks() {
    let fd = file(c"record-data", 0o102, 220);
    let other = file(c"record-data", 2, 221);
    let read_only = file(c"record-data", 0, 222);
    let dup = sys(23, [fd, 0, 0, 0, 0, 0]);
    if dup < 0 {
        finish(223);
    }
    close(read_only, 224);

    truncate(fd, 64, 225);
    expect(sys(62, [fd, 16, 0, 0, 0, 0]), 16, 226);
    expect(record(fd, 6, &mut Record::new(0, 1, -16, 16)), 0, 227);
    expect(record(fd, 6, &mut Record::new(0, 1, 0, 16)), 0, 228);
    expect(record(fd, 6, &mut Record::new(2, 0, 20, -12)), 0, 229);
    expect(record(fd, 6, &mut Record::new(1, 2, -16, 0)), 0, 230);
    expect(record(fd, 6, &mut Record::new(1, 0, i64::MAX, 2)), -75, 231);
    expect(record(fd, 6, &mut Record::new(1, 0, 0, -1)), -22, 232);
    expect(sys(25, [fd, 5, usize::MAX, 0, 0, 0]), -14, 233);
    expect(sys(25, [usize::MAX, 6, usize::MAX, 0, 0, 0]), -9, 234);
    let owner = sys(172, [0; 6]) as i32;
    let child = sys(220, [17, 0, 0, 0, 0, 0]);
    if child == 0 {
        close(dup as usize, 235);
        for (at, start, len, kind) in [(0, 0, 8, 0), (20, 20, 12, 0), (72, 48, 0, 1)] {
            let mut query = Record::new(1, 0, at, 1);
            expect(record(other, 5, &mut query), 0, 236);
            if (query.start, query.len, query.kind, query.pid) != (start, len, kind, owner) {
                finish(237);
            }
        }
        expect(record(other, 6, &mut Record::new(0, 0, 0, 8)), 0, 238);
        expect(record(other, 6, &mut Record::new(1, 0, 8, 12)), 0, 239);
        expect(record(other, 6, &mut Record::new(1, 0, 0, 1)), -11, 240);
        finish(0);
    }
    reap(child, 241);
    expect(record(fd, 6, &mut Record::new(1, 0, 8, 12)), 0, 242);
    expect(record(fd, 6, &mut Record::new(1, 0, 0, 0)), 0, 243);
    let read_only = file(c"record-data", 0, 244);
    expect(record(read_only, 6, &mut Record::new(1, 0, 0, 0)), -9, 245);
    let mut pipe = [0i32; 2];
    expect(sys(59, [pipe.as_mut_ptr() as usize, 0, 0, 0, 0, 0]), 0, 246);
    let [rx, tx] = pipe.map(|fd| fd as usize);

    // The parent retains its write lock through the child's EINTR, then
    // drops it by closing a separate read-only opening of the same inode.
    for interrupt in [true, false] {
        let child = sys(220, [17, 0, 0, 0, 0, 0]);
        if child == 0 {
            let action = [lock_signal as *const () as usize, 0, 0, 0];
            expect(sys(134, [10, action.as_ptr() as usize, 0, 8, 0, 0]), 0, 247);
            let mut lock = Record::new(1, 0, 0, 0);
            expect(record(other, 6, &mut lock), -11, 248);
            expect(sys(64, [tx, b"R".as_ptr() as usize, 1, 0, 0, 0]), 1, 249);
            expect(
                record(other, 7, &mut lock),
                if interrupt { -4 } else { 0 },
                250,
            );
            finish(0);
        }
        read(rx, b'R', 251);
        let delay = [0i64, 20_000_000];
        expect(sys(101, [delay.as_ptr() as usize, 0, 0, 0, 0, 0]), 0, 252);
        if interrupt {
            expect(sys(129, [child as usize, 10, 0, 0, 0, 0]), 0, 253);
        } else {
            close(read_only, 254);
        }
        reap(child, 255);
    }
    close(dup as usize, 224);
    close(fd, 224);
    close(other, 224);
    close(rx, 224);
    close(tx, 224);
}

#[cfg(all(file_leases, not(any(exec_parent, exec_child))))]
fn check_file_leases() {
    const SIGIO: usize = 29;
    const SIGIO_MASK: u64 = 1 << (SIGIO - 1);
    const F_SETLEASE: usize = 1024;
    let path = c"lease-notifications";
    close(file(path, 0o102, 175), 175);
    let mut pipe = [0i32; 2];
    expect(sys(59, [pipe.as_mut_ptr() as usize, 0, 0, 0, 0, 0]), 0, 176);
    let [rx, tx] = pipe.map(|fd| fd as usize);
    let mask = SIGIO_MASK;
    expect(
        sys(135, [0, &mask as *const u64 as usize, 0, 8, 0, 0]),
        0,
        177,
    );

    let mut holders = [0; 12];
    for holder in &mut holders {
        *holder = sys(220, [17, 0, 0, 0, 0, 0]);
        if *holder == 0 {
            let fd = file(path, 0, 178);
            expect(sys(25, [fd, F_SETLEASE, 0, 0, 0, 0]), 0, 179);
            expect(sys(64, [tx, b"R".as_ptr() as usize, 1, 0, 0, 0]), 1, 180);
            let timeout = [2i64, 0];
            expect(
                sys(
                    137,
                    [
                        &mask as *const u64 as usize,
                        0,
                        timeout.as_ptr() as usize,
                        8,
                        0,
                        0,
                    ],
                ),
                SIGIO as isize,
                181,
            );
            // Exit releases the lease. Avoid fd syscalls after the writer's
            // single open attempt so a later syscall cannot deliver leftovers.
            finish(0);
        }
        if *holder < 0 {
            finish(182);
        }
    }
    for _ in holders {
        read(rx, b'R', 183);
    }
    expect(open(path, 0o4001), -11, 184);
    for holder in holders {
        reap(holder, 185);
    }
    close(file(path, 1, 186), 186);
    close(rx, 187);
    close(tx, 187);
    expect(
        sys(135, [1, &mask as *const u64 as usize, 0, 8, 0, 0]),
        0,
        188,
    );
    marker(b"VFS file lease break delivered SIGIO to twelve holders\n");
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo<'_>) -> ! {
    finish(98)
}
