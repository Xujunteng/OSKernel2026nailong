// SPDX-License-Identifier: GPL-3.0-only
//! File-backed fault, copyout and alias lifetime regression on RV and LA.
#![no_main]
#![no_std]

use core::arch::asm;

const PAGE: usize = 4096;
const READ: usize = 1;
const RW: usize = 3;
const SHARED: usize = 1;
const PRIVATE: usize = 2;
const FIXED_ANON_PRIVATE: usize = PRIVATE | 0x10 | 0x20;
const CWD: usize = (-100isize) as usize;

fn syscall(id: usize, [a, b, c, d, e, f]: [usize; 6]) -> isize {
    let result;
    // SAFETY: both targets use the Linux six-argument userspace ABI.
    unsafe {
        #[cfg(target_arch = "riscv64")]
        asm!("ecall", in("a7") id, inlateout("a0") a => result, in("a1") b,
             in("a2") c, in("a3") d, in("a4") e, in("a5") f, options(nostack));
        #[cfg(target_arch = "loongarch64")]
        asm!("syscall 0", in("$a7") id, inlateout("$a0") a => result, in("$a1") b,
             in("$a2") c, in("$a3") d, in("$a4") e, in("$a5") f, options(nostack));
    }
    result
}

fn finish(code: usize) -> ! {
    syscall(93, [code, 0, 0, 0, 0, 0]);
    loop {
        core::hint::spin_loop();
    }
}

fn expect(actual: isize, want: isize, step: usize) {
    if actual != want {
        finish(step);
    }
}

fn checked(value: isize, step: usize) -> usize {
    if value < 0 {
        finish(step);
    }
    value as usize
}

fn map(fd: usize, len: usize, prot: usize, flags: usize, step: usize) -> usize {
    checked(syscall(222, [0, len, prot, flags, fd, 0]), step)
}

fn byte(address: usize) -> isize {
    // SAFETY: intentional userspace memory access, including the signal probes.
    unsafe { (address as *const u8).read_volatile().into() }
}

fn store(address: usize, value: u8) {
    // SAFETY: intentional userspace store. A child exercises the read-only fault.
    unsafe { (address as *mut u8).write_volatile(value) };
}

fn child_status(step: usize, operation: impl FnOnce(), signal: i32) {
    let pid = checked(syscall(220, [17, 0, 0, 0, 0, 0]), step);
    if pid == 0 {
        operation();
        finish(0);
    }
    let mut status = -1i32;
    expect(
        syscall(260, [pid, &mut status as *mut i32 as usize, 0, 0, 0, 0]),
        pid as isize,
        step,
    );
    expect((status & !0x80) as isize, signal as isize, step);
}

fn ext4_byte(offset: usize) -> isize {
    ((37 * (offset / PAGE) + offset % PAGE) % 251) as isize
}

fn check_ext4_mapping() {
    const LENGTH: usize = 130 * PAGE;
    let fd = checked(
        syscall(
            56,
            [
                CWD,
                c"/immutable-mapping-data".as_ptr() as usize,
                0,
                0,
                0,
                0,
            ],
        ),
        40,
    );
    let untouched = map(fd, LENGTH, READ, PRIVATE, 41);
    expect(syscall(215, [untouched, LENGTH, 0, 0, 0, 0]), 0, 42);

    let shared_unused = map(fd, LENGTH, READ, SHARED, 68);
    expect(syscall(215, [shared_unused, LENGTH, 0, 0, 0, 0]), 0, 69);
    let shared = map(fd, 3 * PAGE, READ, SHARED, 70);
    let alias = map(fd, 3 * PAGE, READ, 3, 71);
    expect(byte(shared + PAGE), ext4_byte(PAGE), 72);
    expect(byte(alias + PAGE), ext4_byte(PAGE), 73);
    expect(syscall(215, [shared, 3 * PAGE, 0, 0, 0, 0]), 0, 74);
    expect(syscall(215, [alias, 3 * PAGE, 0, 0, 0, 0]), 0, 75);

    let image = map(fd, LENGTH, RW, PRIVATE, 43);
    let target = checked(syscall(222, [0, 2 * PAGE, RW, PRIVATE, fd, 3 * PAGE]), 44);
    // An unaligned disk read that hits a guard must commit the first user
    // page and report a one-byte short read.
    expect(syscall(226, [target + PAGE, PAGE, 0, 0, 0, 0]), 0, 165);
    expect(syscall(67, [fd, target + PAGE - 1, 2, 23, 0, 0]), 1, 166);
    expect(byte(target + PAGE - 1), ext4_byte(23), 167);
    expect(syscall(226, [target + PAGE, PAGE, RW, 0, 0, 0]), 0, 168);
    // Populate a file-backed copyout buffer while a VFS read is in progress.
    expect(syscall(67, [fd, target + PAGE - 1, 2, 23, 0, 0]), 2, 45);
    expect(byte(target + PAGE - 1), ext4_byte(23), 46);
    expect(byte(target + PAGE), ext4_byte(24), 47);
    expect(syscall(57, [fd, 0, 0, 0, 0, 0]), 0, 48);

    expect(syscall(226, [image + PAGE, PAGE, 0, 0, 0, 0]), 0, 49);
    expect(syscall(226, [image + PAGE, PAGE, RW, 0, 0, 0]), 0, 50);
    expect(syscall(228, [image + PAGE, PAGE, 0, 0, 0, 0]), 0, 51);
    expect(syscall(227, [image + PAGE, PAGE, 6, 0, 0, 0]), -16, 52);
    expect(syscall(229, [image + PAGE, PAGE, 0, 0, 0, 0]), 0, 53);
    expect(byte(image + PAGE), ext4_byte(PAGE), 54);
    child_status(
        55,
        || {
            expect(byte(image + 2 * PAGE), ext4_byte(2 * PAGE), 56);
            store(image + PAGE, 17);
            store(image + 2 * PAGE, 18);
        },
        0,
    );
    expect(byte(image + PAGE), ext4_byte(PAGE), 57);
    expect(byte(image + 2 * PAGE), ext4_byte(2 * PAGE), 58);
    expect(byte(image + 128 * PAGE + 1), ext4_byte(128 * PAGE + 1), 59);
    expect(byte(image + 128 * PAGE + 2), 0, 60);
    child_status(
        61,
        || {
            byte(image + 129 * PAGE);
        },
        7,
    );
    expect(
        syscall(
            222,
            [image + 3 * PAGE, PAGE, RW, PRIVATE | 0x10, usize::MAX, 0],
        ),
        -9,
        62,
    );
    expect(byte(image + 3 * PAGE), ext4_byte(3 * PAGE), 63);
    expect(
        syscall(
            222,
            [
                image + 4 * PAGE,
                PAGE,
                RW,
                FIXED_ANON_PRIVATE,
                usize::MAX,
                0,
            ],
        ),
        (image + 4 * PAGE) as isize,
        64,
    );
    expect(byte(image + 4 * PAGE), 0, 65);
    expect(syscall(215, [image, LENGTH, 0, 0, 0, 0]), 0, 66);
    expect(syscall(215, [target, 2 * PAGE, 0, 0, 0, 0]), 0, 67);
}

fn blocks(fd: usize, step: usize) -> isize {
    // Linux asm-generic LP64 struct stat has st_blocks at offset 64.
    let mut words = [0i64; 16];
    expect(
        syscall(80, [fd, words.as_mut_ptr() as usize, 0, 0, 0, 0]),
        0,
        step,
    );
    words[8] as isize
}

fn check_sparse_mapping() {
    const LENGTH: usize = 64 * PAGE;
    let path = c"/sparse-map".as_ptr() as usize;
    let fd = checked(syscall(56, [CWD, path, 0o302, 0o600, 0, 0]), 76);
    expect(syscall(46, [fd, LENGTH, 0, 0, 0, 0]), 0, 77);
    let shared = map(fd, LENGTH, RW, SHARED, 78);
    let private = map(fd, LENGTH, RW, PRIVATE, 79);
    expect(blocks(fd, 80), 0, 81);
    expect(byte(private + PAGE), 0, 82);
    store(shared + PAGE, 15);
    expect(byte(private + PAGE), 15, 83);
    store(private + PAGE, 20);
    store(shared + PAGE, 25);
    expect(byte(private + PAGE), 20, 84);
    expect(blocks(fd, 85), 8, 86);
    let locked = private + 3 * PAGE;
    expect(byte(locked), 0, 169);
    expect(syscall(228, [locked, PAGE, 0, 0, 0, 0]), 0, 170);
    store(shared + 3 * PAGE, 27);
    expect(byte(locked), 0, 171);
    expect(syscall(229, [locked, PAGE, 0, 0, 0, 0]), 0, 172);
    expect(
        syscall(
            38,
            [CWD, path, CWD, c"/sparse-renamed".as_ptr() as usize, 0, 0],
        ),
        0,
        87,
    );
    expect(syscall(57, [fd, 0, 0, 0, 0, 0]), 0, 88);
    expect(
        syscall(35, [CWD, c"/sparse-renamed".as_ptr() as usize, 0, 0, 0, 0]),
        0,
        89,
    );
    expect(byte(shared + 2 * PAGE), 0, 90);
    expect(byte(shared + PAGE), 25, 91);
    expect(syscall(215, [shared, LENGTH, 0, 0, 0, 0]), 0, 92);
    expect(syscall(215, [private, LENGTH, 0, 0, 0, 0]), 0, 93);
}

// Exceed both ordinary mmap arenas without depending on a fixed VA.
// Count allocated blocks independently from the size of the reservation.
fn check_large_shared_mapping() {
    const LEN: usize = 100 << 20;
    const OFFSET: usize = 5 * PAGE;
    let path = c"/large-map".as_ptr() as usize;
    let fd = checked(syscall(56, [CWD, path, 0o302, 0o600, 0, 0]), 195);
    expect(syscall(46, [fd, LEN + OFFSET, 0, 0, 0, 0]), 0, 196);
    let view = checked(syscall(222, [0, LEN, 0, SHARED, fd, OFFSET]), 197);
    expect(blocks(fd, 198), 0, 199);
    expect(syscall(226, [view, LEN, RW, 0, 0, 0]), 0, 200);
    expect(blocks(fd, 201), 0, 202);
    let end = view + LEN - PAGE;
    store(end, 42);
    expect(blocks(fd, 203), 8, 204);
    let alias = checked(
        syscall(222, [0, PAGE, READ, SHARED, fd, OFFSET + LEN - PAGE]),
        205,
    );
    expect(byte(alias), 42, 206);
    child_status(
        207,
        || {
            store(end, 43);
            store(view, 17);
        },
        0,
    );
    expect(byte(alias), 43, 208);
    expect(byte(view), 17, 209);
    expect(blocks(fd, 210), 16, 211);
    expect(syscall(226, [end, PAGE, READ, 0, 0, 0]), 0, 212);
    child_status(213, || store(end, 44), 11);
    expect(syscall(46, [fd, LEN + OFFSET - PAGE, 0, 0, 0, 0]), 0, 214);
    child_status(
        215,
        || {
            byte(end);
        },
        7,
    );
    expect(syscall(46, [fd, LEN + OFFSET, 0, 0, 0, 0]), 0, 216);
    expect(byte(end), 0, 217);
    expect(syscall(215, [alias, PAGE, 0, 0, 0, 0]), 0, 218);
    expect(syscall(226, [end, PAGE, RW, 0, 0, 0]), 0, 219);
    // Compile this probe with --cfg sparse_full on a large-memory guest.
    // The default RV probe also runs under 128 MiB with a smaller page pool.
    if cfg!(sparse_full) {
        for i in 0..LEN / PAGE {
            store(view + i * PAGE, i as u8);
        }
        expect(blocks(fd, 220), (LEN / 512) as isize, 221);
    } else {
        store(end, (LEN / PAGE - 1) as u8);
    }
    expect(syscall(227, [view, LEN, 4, 0, 0, 0]), 0, 222);
    expect(syscall(215, [view + PAGE, PAGE, 0, 0, 0, 0]), 0, 223);
    expect(syscall(226, [view, LEN, READ, 0, 0, 0]), -12, 224);
    expect(byte(end), (LEN / PAGE - 1) as u8 as isize, 225);
    expect(syscall(215, [view, LEN, 0, 0, 0, 0]), 0, 226);
    expect(syscall(46, [fd, 0, 0, 0, 0, 0]), 0, 227);
    expect(blocks(fd, 228), 0, 229);
    expect(syscall(57, [fd, 0, 0, 0, 0, 0]), 0, 230);
    expect(syscall(35, [CWD, path, 0, 0, 0, 0]), 0, 231);
}

fn check_truncate_mapping() {
    const LEN: usize = 4 * PAGE;
    let path = c"/truncate-map".as_ptr() as usize;
    let fd = checked(syscall(56, [CWD, path, 0o302, 0o600, 0, 0]), 100);
    expect(syscall(46, [fd, LEN, 0, 0, 0, 0]), 0, 101);
    let shared = map(fd, LEN, RW, SHARED, 102);
    let clean = map(fd, LEN, RW, PRIVATE, 103);
    let dirty = map(fd, LEN, RW, PRIVATE, 104);
    let untouched = map(fd, LEN, READ, SHARED, 105);
    store(shared + PAGE + 24, 18);
    store(shared + 2 * PAGE, 19);
    expect(byte(clean + PAGE + 24), 18, 106);
    store(dirty + PAGE + 24, 20);
    store(dirty + 2 * PAGE, 21);
    expect(syscall(228, [shared + 2 * PAGE, PAGE, 0, 0, 0, 0]), 0, 107);
    // First process stays alive with a populated PTE while the parent shrinks.
    let mut ready = [0i32; 2];
    let mut go = [0i32; 2];
    expect(
        syscall(59, [ready.as_mut_ptr() as usize, 0, 0, 0, 0, 0]),
        0,
        108,
    );
    expect(
        syscall(59, [go.as_mut_ptr() as usize, 0, 0, 0, 0, 0]),
        0,
        109,
    );
    let [ready_rx, ready_tx] = ready.map(|n| n as usize);
    let [go_rx, go_tx] = go.map(|n| n as usize);
    let child = checked(syscall(220, [17, 0, 0, 0, 0, 0]), 110);
    let mut token = 0u8;
    let ptr = &mut token as *mut u8 as usize;
    if child == 0 {
        expect(byte(shared + 2 * PAGE), 19, 111);
        expect(syscall(64, [ready_tx, ptr, 1, 0, 0, 0]), 1, 112);
        expect(syscall(63, [go_rx, ptr, 1, 0, 0, 0]), 1, 113);
        expect(byte(shared + PAGE + 24), 0, 114);
        byte(shared + 2 * PAGE);
        finish(115);
    }
    expect(syscall(63, [ready_rx, ptr, 1, 0, 0, 0]), 1, 116);
    expect(syscall(45, [path, PAGE + 1, 0, 0, 0, 0]), 0, 117);
    expect(byte(shared + PAGE + 24), 0, 118);
    expect(byte(clean + PAGE + 24), 0, 119);
    expect(byte(dirty + PAGE + 24), 20, 120);
    expect(syscall(64, [go_tx, ptr, 1, 0, 0, 0]), 1, 121);
    let mut status = -1i32;
    expect(
        syscall(260, [child, &mut status as *mut i32 as usize, 0, 0, 0, 0]),
        child as isize,
        122,
    );
    expect((status & !0x80) as isize, 7, 123);
    child_status(
        124,
        || {
            byte(dirty + 2 * PAGE);
        },
        7,
    );
    child_status(
        125,
        || {
            byte(untouched + 3 * PAGE);
        },
        7,
    );
    expect(syscall(67, [fd, shared + 2 * PAGE, 1, 0, 0, 0]), -14, 126);
    expect(syscall(46, [fd, LEN, 0, 0, 0, 0]), 0, 127);
    expect(byte(shared + 2 * PAGE), 0, 128);
    expect(byte(dirty + 2 * PAGE), 0, 129);
    expect(byte(untouched + 3 * PAGE), 0, 130);
    expect(
        syscall(227, [shared + 2 * PAGE, PAGE, 6, 0, 0, 0]),
        -16,
        131,
    );
    expect(syscall(229, [shared + 2 * PAGE, PAGE, 0, 0, 0, 0]), 0, 132);

    // A waiter holds the same inode and offset across shrink and regrowth.
    store(shared + 2 * PAGE, 17);
    let waiter = checked(syscall(220, [17, 0, 0, 0, 0, 0]), 133);
    if waiter == 0 {
        expect(syscall(64, [ready_tx, ptr, 1, 0, 0, 0]), 1, 134);
        let timeout = [3i64, 0];
        expect(
            syscall(
                98,
                [shared + 2 * PAGE, 0, 17, timeout.as_ptr() as usize, 0, 0],
            ),
            0,
            135,
        );
        finish(0);
    }
    expect(syscall(63, [ready_rx, ptr, 1, 0, 0, 0]), 1, 136);
    syscall(124, [0; 6]);
    expect(syscall(46, [fd, 0, 0, 0, 0, 0]), 0, 137);
    expect(syscall(46, [fd, LEN, 0, 0, 0, 0]), 0, 138);
    let new_alias = map(fd, LEN, RW, SHARED, 139);
    expect(syscall(98, [new_alias + 2 * PAGE, 1, 1, 0, 0, 0]), 1, 140);
    expect(
        syscall(260, [waiter, &mut status as *mut i32 as usize, 0, 0, 0, 0]),
        waiter as isize,
        141,
    );
    expect(status as isize, 0, 142);
    for view in [shared, clean, dirty, untouched, new_alias] {
        expect(syscall(215, [view, LEN, 0, 0, 0, 0]), 0, 143);
    }
    for end in [ready_rx, ready_tx, go_rx, go_tx] {
        expect(syscall(57, [end, 0, 0, 0, 0, 0]), 0, 144);
    }
    expect(syscall(57, [fd, 0, 0, 0, 0, 0]), 0, 145);
}

fn check_truncate_reuse() {
    const PAGES: usize = 96;
    const LEN: usize = PAGES * PAGE;
    let name = c"/reused-pages".as_ptr() as usize;
    let guard_path = c"/guard-pages".as_ptr() as usize;
    let fd = checked(syscall(56, [CWD, name, 0o302, 0o600, 0, 0]), 146);
    let guard_fd = checked(syscall(56, [CWD, guard_path, 0o302, 0o600, 0, 0]), 147);
    for _ in 0..32 {
        expect(syscall(46, [fd, LEN, 0, 0, 0, 0]), 0, 148);
        let shared = map(fd, LEN, RW, SHARED, 149);
        for page in 0..PAGES {
            store(shared + page * PAGE, 51);
        }
        // A different open description uses the same invalidation on O_TRUNC.
        let truncate_fd = checked(syscall(56, [CWD, name, 0o1002, 0, 0, 0]), 150);
        expect(syscall(57, [truncate_fd, 0, 0, 0, 0, 0]), 0, 151);
        expect(syscall(46, [guard_fd, LEN, 0, 0, 0, 0]), 0, 152);
        let guard = map(guard_fd, LEN, RW, SHARED, 153);
        for page in 0..PAGES {
            store(guard + page * PAGE, 80);
        }
        expect(syscall(46, [fd, LEN, 0, 0, 0, 0]), 0, 154);
        expect(blocks(fd, 155), 0, 156);
        for page in 0..PAGES {
            expect(byte(shared + page * PAGE), 0, 157);
            expect(byte(guard + page * PAGE), 80, 158);
        }
        expect(syscall(215, [shared, LEN, 0, 0, 0, 0]), 0, 159);
        expect(syscall(215, [guard, LEN, 0, 0, 0, 0]), 0, 160);
        expect(syscall(46, [guard_fd, 0, 0, 0, 0, 0]), 0, 161);
        expect(syscall(46, [fd, 0, 0, 0, 0, 0]), 0, 162);
    }
    expect(syscall(57, [fd, 0, 0, 0, 0, 0]), 0, 163);
    expect(syscall(57, [guard_fd, 0, 0, 0, 0, 0]), 0, 164);
}

fn exec(path: usize) -> isize {
    let argv = [path, 0];
    syscall(221, [path, argv.as_ptr() as usize, 0, 0, 0, 0])
}

// The file is executable but contains no ELF header. ENOEXEC proves the
// loader reached the bytes, ETXTBSY means a writable description is live.
fn check_mapping_exec() {
    let path = c"/mapped-writer".as_ptr() as usize;
    if syscall(79, [CWD, path, [0u64; 32].as_mut_ptr() as usize, 0, 0, 0]) == 0 {
        // Re-entry in the child after successful address-space replacement.
        expect(exec(path), -8, 180);
        finish(0);
    }
    child_status(
        181,
        || {
            let fd = checked(syscall(56, [CWD, path, 0o302, 0o755, 0, 0]), 182);
            expect(syscall(46, [fd, 3 * PAGE, 0, 0, 0, 0]), 0, 183);
            let view = map(fd, 3 * PAGE, RW, SHARED, 184);
            expect(syscall(57, [fd, 0, 0, 0, 0, 0]), 0, 185);
            store(view, 42);
            expect(syscall(215, [view + PAGE, PAGE, 0, 0, 0, 0]), 0, 186);
            child_status(
                187,
                || {
                    store(view, 43);
                    expect(exec(path), -26, 188);
                },
                0,
            );
            expect(byte(view), 43, 189);
            expect(syscall(215, [view, PAGE, 0, 0, 0, 0]), 0, 190);
            // The last leaf is still deferred and must retain the file.
            expect(exec(path), -26, 191);
            exec(c"/c-file-mapping-probe".as_ptr() as usize);
            finish(192);
        },
        0,
    );
    expect(exec(path), -8, 193);
    expect(syscall(35, [CWD, path, 0, 0, 0, 0]), 0, 194);
}

#[unsafe(no_mangle)]
extern "C" fn _start() -> ! {
    check_mapping_exec();
    check_ext4_mapping();
    check_sparse_mapping();
    check_large_shared_mapping();
    check_truncate_mapping();
    check_truncate_reuse();
    let path = c"/mapping-data".as_ptr() as usize;
    let fd = checked(syscall(56, [CWD, path, 0o302, 0o600, 0, 0]), 1);
    expect(
        syscall(68, [fd, b"AB".as_ptr() as usize, 2, PAGE, 0, 0]),
        2,
        2,
    );
    let ro = checked(syscall(56, [CWD, path, 0, 0, 0, 0]), 3);
    let shared = map(fd, 3 * PAGE, RW, SHARED, 4);
    let readonly = map(ro, 3 * PAGE, READ, SHARED, 5);
    let private = map(ro, 3 * PAGE, RW, PRIVATE, 6);
    let untouched = map(fd, PAGE, RW, SHARED, 7);
    let guard = map(ro, PAGE, 0, PRIVATE, 8);
    expect(syscall(57, [fd, 0, 0, 0, 0, 0]), 0, 9);
    expect(syscall(57, [ro, 0, 0, 0, 0, 0]), 0, 10);
    expect(syscall(35, [CWD, path, 0, 0, 0, 0]), 0, 11);
    expect(
        syscall(226, [readonly + 2 * PAGE, PAGE, RW, 0, 0, 0]),
        -13,
        12,
    );
    expect(syscall(226, [guard, PAGE, READ, 0, 0, 0]), 0, 13);
    expect(byte(guard), 0, 14);
    expect(syscall(227, [untouched, PAGE, 4, 0, 0, 0]), 0, 15);

    expect(syscall(228, [untouched, PAGE, 0, 0, 0, 0]), 0, 16);
    expect(syscall(227, [untouched, PAGE, 6, 0, 0, 0]), -16, 17);
    expect(syscall(227, [shared, PAGE, 6, 0, 0, 0]), 0, 35);
    child_status(
        36,
        || expect(syscall(227, [untouched, PAGE, 6, 0, 0, 0]), 0, 37),
        0,
    );
    expect(syscall(229, [untouched, PAGE, 0, 0, 0, 0]), 0, 18);
    expect(syscall(227, [untouched, PAGE, 6, 0, 0, 0]), 0, 19);
    expect(syscall(228, [untouched, PAGE, 0, 0, 0, 0]), 0, 38);

    let mut pipe = [0i32; 2];
    expect(
        syscall(59, [pipe.as_mut_ptr() as usize, 0, 0, 0, 0, 0]),
        0,
        20,
    );
    let [rx, tx] = pipe.map(|fd| fd as usize);
    // Copy from an untouched two-page file mapping and into another untouched leaf.
    expect(syscall(64, [tx, private + PAGE - 1, 3, 0, 0, 0]), 3, 21);
    expect(syscall(63, [rx, shared + PAGE - 1, 3, 0, 0, 0]), 3, 22);
    expect(byte(readonly + PAGE), b'A'.into(), 23);
    expect(byte(readonly + PAGE + 2), 0, 24);
    store(shared + PAGE, b'Z');
    expect(byte(readonly + PAGE), b'Z'.into(), 25);
    child_status(26, || store(private + PAGE + 1, b'C'), 0);
    expect(byte(private + PAGE + 1), b'B'.into(), 27);
    expect(byte(shared + PAGE + 1), b'B'.into(), 28);
    child_status(
        29,
        || {
            byte(shared + 2 * PAGE);
        },
        7,
    );
    child_status(
        30,
        || {
            byte(private + 2 * PAGE);
        },
        7,
    );
    child_status(31, || store(readonly, 1), 11);
    expect(
        syscall(
            222,
            [untouched, PAGE, RW, FIXED_ANON_PRIVATE, usize::MAX, 0],
        ),
        untouched as isize,
        32,
    );
    expect(syscall(227, [untouched, PAGE, 6, 0, 0, 0]), 0, 39);
    store(untouched, 9);
    expect(byte(shared), 0, 33);
    for (address, length) in [
        (shared, 3 * PAGE),
        (readonly, 3 * PAGE),
        (private, 3 * PAGE),
        (guard, PAGE),
        (untouched, PAGE),
    ] {
        expect(syscall(215, [address, length, 0, 0, 0, 0]), 0, 34);
    }
    let message = b"C file-backed faults, copyout, EOF and alias lifetime verified\n";
    syscall(64, [1, message.as_ptr() as usize, message.len(), 0, 0, 0]);
    finish(0);
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    finish(99)
}
