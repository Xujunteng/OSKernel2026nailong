// SPDX-License-Identifier: GPL-3.0-only
//! Linux VM and SysV IPC ABI checks on a separate disk.
#![no_std]
#![no_main]

use core::arch::{asm, global_asm};
use core::ptr::{read_volatile, write_volatile};

const PAGE: usize = 4096;
const PRIVATE_ANON: usize = 0x22;
const MAP_FIXED: usize = 0x10;
const SIGCHLD: usize = 17;
const CHILD_SETTID: usize = 0x0100_0000;
const PATH: &[u8] = b"/vm-shm-probe\0";
#[cfg(target_arch = "riscv64")]
const PASS: &[u8] = b"RV private mmap, COW copyout and SysV shm lifetime verified\n";
#[cfg(target_arch = "loongarch64")]
const PASS: &[u8] = b"LA private mmap, fork copyout and SysV shm lifetime verified\n";

#[cfg(target_arch = "riscv64")]
global_asm!(".global _start", "_start:", "mv a0, sp", "tail run");
#[cfg(target_arch = "loongarch64")]
global_asm!(
    ".section .text.entry",
    ".global _start",
    "_start:",
    "move $a0, $sp",
    "b run"
);

fn sys(number: usize, [a, b, c, d, e, f]: [usize; 6]) -> isize {
    let result;
    // SAFETY: direct register ABI. All pointed-to data remain live during the syscall.
    unsafe {
        #[cfg(target_arch = "loongarch64")]
        asm!("syscall 0", in("$a7") number, inlateout("$a0") a => result,
             in("$a1") b, in("$a2") c, in("$a3") d, in("$a4") e, in("$a5") f, options(nostack));
        #[cfg(target_arch = "riscv64")]
        asm!("ecall", in("a7") number, inlateout("a0") a => result,
             in("a1") b, in("a2") c, in("a3") d, in("a4") e, in("a5") f, options(nostack));
    }
    result
}

fn finish(code: usize) -> ! {
    sys(93, [code, 0, 0, 0, 0, 0]);
    loop {
        core::hint::spin_loop();
    }
}

fn check(ok: bool, step: usize) {
    if !ok {
        finish(step);
    }
}

fn read_word(address: usize) -> usize {
    // SAFETY: callers use aligned words in live readable mappings.
    unsafe { read_volatile(address as *const usize) }
}

fn write_word(address: usize, value: usize) {
    // SAFETY: callers use aligned words in live writable mappings.
    unsafe { write_volatile(address as *mut usize, value) };
}

fn wait_child(child: isize) {
    check(child > 0, 2);
    let mut status = -1i32;
    check(
        sys(
            260,
            [
                child as usize,
                (&mut status as *mut i32) as usize,
                0,
                0,
                0,
                0,
            ],
        ) == child,
        3,
    );
    if status != 0 {
        finish(if status & 0x7f != 0 {
            128 + (status as usize & 0x7f)
        } else {
            (status as usize >> 8) & 0xff
        });
    }
}

fn protect(page: usize, prot: usize) {
    check(sys(226, [page, PAGE, prot, 0, 0, 0]) == 0, 4);
}

fn copyout_rlimit(address: usize) {
    check(sys(163, [7, address, 0, 0, 0, 0]) == 0, 5);
    check(
        read_word(address) > 0 && read_word(address) <= read_word(address + 8),
        6,
    );
}

// Reuse a child slot, including a child which changes an inherited
// page's protection. Let the child fault the executable file in first.
fn inherited_text() {
    #[repr(C, align(4096))]
    struct Data([usize; PAGE / 8]);
    static mut DATA: Data = Data([17; PAGE / 8]);
    let image = (&raw mut DATA) as usize;
    let fd = sys(
        56,
        [(-100isize) as usize, PATH.as_ptr() as usize, 0, 0, 0, 0],
    );
    check(fd >= 0, 141);
    let mapped = sys(222, [0, PAGE, 5, 2, fd as usize, 0]);
    check(
        mapped > 0 && sys(57, [fd as usize, 0, 0, 0, 0, 0]) == 0,
        142,
    );
    let file = mapped as usize;
    protect(image, 1);
    for attempt in 0..5 {
        let want = if attempt < 4 { 17 } else { 19 };
        let pid = sys(220, [SIGCHLD, 0, 0, 0, 0, 0]);
        if pid == 0 {
            check(
                read_word(image) == want && read_word(file) as u32 == 0x464c457f,
                143,
            );
            if attempt == 2 {
                protect(image, 3);
                write_word(image, 23);
                protect(image, 1);
                protect(file, 3);
                write_word(file, 29);
                check(read_word(image) == 23 && read_word(file) == 29, 144);
            }
            finish(0);
        }
        wait_child(pid);
        check(
            read_word(image) == want && read_word(file) as u32 == 0x464c457f,
            145,
        );
        if attempt == 3 {
            protect(image, 3);
            write_word(image, 19);
            protect(image, 1);
        }
    }
    protect(image, 3);
    check(sys(215, [file, PAGE, 0, 0, 0, 0]) == 0, 146);
}

// A full page so changing its protection never affects unrelated statics.
#[cfg(target_arch = "riscv64")]
fn image_fork() {
    #[repr(C, align(4096))]
    struct Data([usize; PAGE / 8]);
    static mut DATA: Data = Data([123; PAGE / 8]);
    let image = (&raw mut DATA) as usize;
    let fd = sys(
        56,
        [(-100isize) as usize, PATH.as_ptr() as usize, 0, 0, 0, 0],
    );
    check(fd >= 0, 81);
    let file = sys(222, [0, PAGE, 1, 2, fd as usize, 0]);
    check(file > 0, 82);
    check(sys(57, [fd as usize, 0, 0, 0, 0, 0]) == 0, 83);
    let file = file as usize;
    let header = read_word(file);
    check(header as u32 == 0x464c457f, 84);
    for prot in [3, 0] {
        protect(image, prot);
        let child = sys(220, [SIGCHLD, 0, 0, 0, 0, 0]);
        if child == 0 {
            if prot == 0 {
                protect(image, 3);
            }
            check(read_word(image) == 123, 85);
            write_word(image, 456);
            check(read_word(image) == 456, 86);
            protect(file, 3);
            check(read_word(file) == header, 87);
            // A kernel copyout must split the resident read-only snapshot too.
            copyout_rlimit(file);
            finish(0);
        }
        wait_child(child);
        protect(image, 3);
        check(read_word(image) == 123 && read_word(file) == header, 88);
    }
    write_word(image, 789);
    check(read_word(image) == 789, 89);
    check(sys(215, [file, PAGE, 0, 0, 0, 0]) == 0, 90);
}

// Reserve more virtual memory than physical frames, trim it and activate only
// selected pages. Repeated unmap must not leak intervals or retain stale PTEs.
fn large_reservations() {
    const BLOCK: usize = 64 << 20;
    for flags in [PRIVATE_ANON, PRIVATE_ANON | 0x4000] {
        let mut arenas = [0usize; 4];
        for a in &mut arenas {
            let addr = sys(222, [0, 2 * BLOCK, 0, flags, usize::MAX, 0]);
            check(addr > 0, 101);
            *a = addr as usize;
            check(sys(215, [*a + BLOCK, BLOCK, 0, 0, 0, 0]) == 0, 102);
        }
        let a = arenas[0];
        check(sys(163, [7, a, 0, 0, 0, 0]) == -14, 103);
        check(sys(226, [a, 4 * PAGE, 3, 0, 0, 0]) == 0, 104);
        let tail = a + BLOCK - PAGE;
        protect(tail, 3);
        check(read_word(a) == 0 && read_word(tail) == 0, 105);
        write_word(a, 17);
        write_word(tail, 21);
        copyout_rlimit(a + PAGE);
        protect(a, 0);
        check(sys(163, [7, a, 0, 0, 0, 0]) == -14, 106);
        let tid = a + 2 * PAGE;
        write_word(tid, 0);
        let mut args = [SIGCHLD | CHILD_SETTID, 0, 0, 0, 0, 0];
        args[if cfg!(target_arch = "riscv64") { 4 } else { 3 }] = tid;
        let pid = sys(220, args);
        if pid == 0 {
            check(read_word(tid) == sys(178, [0; 6]) as usize, 107);
            protect(a, 3);
            check(read_word(a) == 17 && read_word(tail) == 21, 108);
            write_word(a, 99);
            copyout_rlimit(tail);
            finish(0);
        }
        wait_child(pid);
        protect(a, 3);
        check(
            read_word(a) == 17 && read_word(tail) == 21 && read_word(tid) == 0,
            109,
        );
        check(sys(222, [a, PAGE, 3, flags | 0x100000, 0, 0]) == -17, 110);
        check(
            sys(222, [a, PAGE, 3, flags | MAP_FIXED, 0, 0]) == a as isize,
            111,
        );
        check(read_word(a) == 0, 112);
        check(sys(215, [a + PAGE, PAGE, 0, 0, 0, 0]) == 0, 113);
        check(sys(226, [a, 3 * PAGE, 1, 0, 0, 0]) == -12, 114);
        write_word(a, 11);
        check(
            sys(222, [a, PAGE, 0, flags | MAP_FIXED, 0, 0]) == a as isize,
            118,
        );
        protect(a, 3);
        check(read_word(a) == 0, 119);
        check(sys(227, [a, PAGE, 4, 0, 0, 0]) == 0, 120);
        check(sys(227, [a, 2 * PAGE, 4, 0, 0, 0]) == -12, 121);
        check(sys(228, [a, PAGE, 0, 0, 0, 0]) == 0, 122);
        check(sys(229, [a, PAGE, 0, 0, 0, 0]) == 0, 123);
        check(sys(163, [7, a + PAGE, 0, 0, 0, 0]) == -14, 115);
        for base in arenas {
            check(sys(215, [base, BLOCK, 0, 0, 0, 0]) == 0, 116);
        }
        check(sys(163, [7, a, 0, 0, 0, 0]) == -14, 117);
    }
}

fn prefault_anonymous() {
    const POPULATE: usize = 0x8000;
    const NONBLOCK: usize = 0x10000;
    let len = 16 << 20;
    let flags = PRIVATE_ANON | POPULATE;
    let addr = sys(222, [0, len, 1, flags, usize::MAX, 0]);
    check(addr > 0, 121);
    let a = addr as usize;
    for offset in (0..len).step_by(PAGE) {
        check(read_word(a + offset) == 0, 122);
    }
    protect(a, 3);
    write_word(a, 71);
    check(read_word(a + PAGE) == 0 && read_word(a) == 71, 123);
    check(sys(215, [a, len, 0, 0, 0, 0]) == 0, 124);
    for option in [0, NONBLOCK] {
        let addr = sys(222, [0, 2 * PAGE, 3, flags | option, usize::MAX, 0]);
        check(addr > 0, 125);
        let a = addr as usize;
        write_word(a + PAGE, 42);
        check(read_word(a) == 0 && read_word(a + PAGE) == 42, 126);
        check(sys(215, [a, 2 * PAGE, 0, 0, 0, 0]) == 0, 127);
    }
}

// Cross both ordinary arenas, release a sparse mapping, then check
// first-fit reuse, zero fill and the still-live neighbouring mapping.
fn sparse_reuse() {
    const SIZE: usize = 16 << 20;
    let mut regions = [0usize; 6];
    for flags in [PRIVATE_ANON, PRIVATE_ANON | 0x8000] {
        let args = [0, SIZE, 1, flags, usize::MAX, 0];
        for (i, addr) in regions.iter_mut().enumerate() {
            let mapped = sys(222, args);
            check(mapped > 0, 128);
            *addr = mapped as usize;
            check(
                read_word(*addr) == 0 && read_word(*addr + SIZE - 8) == 0,
                129,
            );
            protect(*addr, 3);
            write_word(*addr, i + 1);
        }
        check(sys(215, [regions[4], SIZE, 0, 0, 0, 0]) == 0, 130);
        check(sys(222, args) == regions[4] as isize, 131);
        check(
            read_word(regions[4]) == 0 && read_word(regions[5]) == 6,
            132,
        );
        for addr in regions {
            check(sys(215, [addr, SIZE, 0, 0, 0, 0]) == 0, 133);
        }
    }
}

fn private_mapping() {
    let bytes = 40 << 20;
    let base = sys(222, [0, bytes, 3, PRIVATE_ANON, usize::MAX, 0]);
    check(base > 0, 10);
    let base = base as usize;
    check(read_word(base) == 0 && read_word(base + bytes - 8) == 0, 11);
    // Let the kernel be the first writer of a fresh anonymous page.
    copyout_rlimit(base + PAGE);
    let data = base + 2 * PAGE;
    let protected = base + 3 * PAGE;
    let tid = base + 4 * PAGE;
    write_word(data, 123);
    write_word(protected, 456);
    write_word(tid, 0);
    protect(protected, 0);
    // CHILD_SETTID writes into the child's address space even while the
    // parent's page table is active on the hart.
    let mut clone_args = [SIGCHLD | CHILD_SETTID, 0, 0, 0, 0, 0];
    #[cfg(target_arch = "riscv64")]
    {
        clone_args[4] = tid;
    }
    #[cfg(target_arch = "loongarch64")]
    {
        clone_args[3] = tid;
    }
    let child = sys(220, clone_args);
    if child == 0 {
        check(read_word(tid) == sys(178, [0; 6]) as usize, 12);
        copyout_rlimit(data);
        copyout_rlimit(base + 6 * PAGE);
        protect(protected, 3);
        check(read_word(protected) == 456, 13);
        write_word(protected, 789);
        write_word(base + bytes - 8, 42);
        finish(0);
    }
    wait_child(child);
    protect(protected, 3);
    check(read_word(data) == 123 && read_word(protected) == 456, 14);
    check(read_word(tid) == 0 && read_word(base + 6 * PAGE) == 0, 15);
    check(read_word(base + bytes - 8) == 0, 16);
    #[cfg(target_arch = "loongarch64")]
    {
        // A single process can also populate the entire admitted range.
        for offset in (0..bytes).step_by(PAGE) {
            write_word(base + offset, offset + 1);
        }
        for offset in (0..bytes).step_by(PAGE) {
            check(read_word(base + offset) == offset + 1, 18);
        }
    }
    check(sys(215, [base, bytes, 0, 0, 0, 0]) == 0, 17);
}

fn segment() -> usize {
    // IPC_PRIVATE with user read/write mode creates an independent segment.
    let id = sys(194, [0, 2 * PAGE, 0o600, 0, 0, 0]);
    check(id >= 0, 20);
    id as usize
}

fn attach(id: usize) -> usize {
    let addr = sys(196, [id, 0, 0, 0, 0, 0]);
    check(addr > 0, 21);
    addr as usize
}

fn remove(id: usize) {
    check(sys(195, [id, 0, 0, 0, 0, 0]) == 0, 22);
}

fn detach(addr: usize) {
    check(sys(197, [addr, 0, 0, 0, 0, 0]) == 0, 23);
}

fn check_gone(id: usize) {
    let result = sys(196, [id, 0, 0, 0, 0, 0]);
    check(matches!(result, -22 | -43), 24); // EINVAL / EIDRM
}

fn shared_mapping() {
    let id = segment();
    let a = attach(id);
    let b = attach(id);
    check(a != b && read_word(a) == 0, 25);
    write_word(a, 71);
    check(read_word(b) == 71, 26);
    let readonly = sys(196, [id, 0, 0o10000, 0, 0, 0]); // SHM_RDONLY
    check(readonly > 0 && read_word(readonly as usize) == 71, 35);
    check(sys(226, [readonly as usize, PAGE, 3, 0, 0, 0]) == -13, 36);
    check(sys(163, [7, readonly as usize, 0, 0, 0, 0]) == -14, 37);
    check(read_word(a) == 71, 38);
    detach(readonly as usize);
    remove(id);
    let child = sys(220, [SIGCHLD, 0, 0, 0, 0, 0]);
    if child == 0 {
        check(read_word(a) == 71, 27);
        detach(a);
        write_word(b + PAGE, 92);
        // exit() drops the child's remaining attachment.
        finish(0);
    }
    wait_child(child);
    // The child detached one alias explicitly and the other on exit.
    // Only the parent's two attachments remain on the marked segment.
    let mut info = [0u8; 112];
    check(
        sys(195, [id, 2, info.as_mut_ptr() as usize, 0, 0, 0]) == 0,
        53,
    );
    check(
        i32::from_ne_bytes(info[84..88].try_into().unwrap()) == child as i32,
        54,
    );
    check(
        usize::from_ne_bytes(info[88..96].try_into().unwrap()) == 2,
        55,
    );
    check(read_word(a + PAGE) == 92, 28);
    detach(b);
    // Detaching a partially replaced segment must preserve the unrelated
    // MAP_FIXED page at its former address.
    let replacement = a + PAGE;
    check(
        sys(
            222,
            [
                replacement,
                PAGE,
                3,
                PRIVATE_ANON | MAP_FIXED,
                usize::MAX,
                0,
            ],
        ) == replacement as isize,
        29,
    );
    write_word(replacement, 111);
    detach(a);
    check(read_word(replacement) == 111, 30);
    check_gone(id);
    check(sys(215, [replacement, PAGE, 0, 0, 0, 0]) == 0, 31);
}

fn keyed_permissions() {
    const KEY: usize = 0x517;
    const CREATE_EXCLUSIVE: usize = 0o3000;
    let size = PAGE + 73;
    let id = sys(194, [KEY, size, CREATE_EXCLUSIVE | 0o400, 0, 0, 0]);
    check(id >= 0, 40);
    let id = id as usize;
    check(sys(194, [KEY, 0, 0, 0, 0, 0]) == id as isize, 41);
    check(
        sys(194, [KEY, size, CREATE_EXCLUSIVE | 0o400, 0, 0, 0]) == -17,
        42,
    );
    check(sys(196, [id, 0, 0, 0, 0, 0]) == -13, 43);
    let ro = sys(196, [id, 0, 0o10000, 0, 0, 0]);
    check(ro > 0, 44);
    // 64-bit asm-generic shmid_ds as returned by IPC_STAT. shmid_ds.shm_segsz
    // reports the byte length requested by shmget, prior to page rounding.
    let mut info = [0u8; 112];
    let buffer = info.as_mut_ptr() as usize;
    check(sys(195, [id, 2, buffer, 0, 0, 0]) == 0, 45);
    check(
        u32::from_ne_bytes(info[4..8].try_into().unwrap()) == sys(175, [0; 6]) as u32,
        46,
    );
    check(
        u32::from_ne_bytes(info[20..24].try_into().unwrap()) & 0o777 == 0o400,
        47,
    );
    check(
        usize::from_ne_bytes(info[48..56].try_into().unwrap()) == size,
        48,
    );
    check(
        usize::from_ne_bytes(info[88..96].try_into().unwrap()) == 1,
        49,
    );
    info[20..24].copy_from_slice(&0o600u32.to_ne_bytes());
    check(sys(195, [id, 1, buffer, 0, 0, 0]) == 0, 50); // IPC_SET
    let rw = attach(id);
    write_word(rw, 177);
    remove(id);
    let new_id = sys(194, [KEY, size, CREATE_EXCLUSIVE | 0o600, 0, 0, 0]);
    check(new_id >= 0 && new_id != id as isize, 51);
    let new_page = attach(new_id as usize);
    check(
        read_word(new_page) == 0 && read_word(ro as usize) == 177,
        52,
    );
    detach(ro as usize);
    detach(rw);
    check_gone(id);
    remove(new_id as usize);
    detach(new_page);
}

/// A futex waiter may outlive all mappings of a System V segment. Requeue
/// moves a child waiting on an anonymous page onto a segment that only its
/// parent attached, so the parent's final detach really releases the segment.
#[cfg(target_arch = "loongarch64")]
fn shared_futex_identity() {
    const FUTEX: usize = 98;
    const REQUEUE: usize = 3;
    const WAKE: usize = 1;
    let gate = sys(222, [0, PAGE, 3, 0x21, usize::MAX, 0]); // MAP_SHARED | MAP_ANONYMOUS
    check(gate > 0, 60);
    let gate = gate as usize;
    let child = sys(220, [SIGCHLD, 0, 0, 0, 0, 0]);
    check(child >= 0, 61);
    if child == 0 {
        sys(FUTEX, [gate, 0, 0, 0, 0, 0]);
        finish(62)
    }
    let id = sys(194, [0, PAGE, 0o600, 0, 0, 0]);
    check(id >= 0, 63);
    let id = id as usize;
    let a = attach(id);
    let b = attach(id);
    let mut moved = 0;
    for _ in 0..256 {
        moved = sys(FUTEX, [gate, REQUEUE, 0, 1, a, 0]);
        if moved != 0 {
            break;
        }
        sys(124, [0; 6]);
    }
    check(moved == 1, 64);
    check(sys(FUTEX, [b + 4, WAKE, 1, 0, 0, 0]) == 0, 65);
    check(sys(FUTEX, [b, REQUEUE, 0, 1, gate, 0]) == 1, 66);
    check(sys(FUTEX, [gate, REQUEUE, 0, 1, a, 0]) == 1, 67);
    remove(id);
    detach(a);
    detach(b);
    let new = sys(194, [0, PAGE, 0o600, 0, 0, 0]);
    check(new >= 0 && new as usize != id, 68);
    let page = attach(new as usize);
    check(sys(FUTEX, [page, WAKE, 1, 0, 0, 0]) == 0, 69);
    check(sys(129, [child as usize, 15, 0, 0, 0, 0]) == 0, 70);
    let mut status = -1i32;
    check(
        sys(
            260,
            [child as usize, (&raw mut status) as usize, 0, 0, 0, 0],
        ) == child
            && status == 15,
        71,
    );
    remove(new as usize);
    detach(page);
    check(sys(215, [gate, PAGE, 0, 0, 0, 0]) == 0, 72);
}

// Inspect contents and access after the syscall. A successful return alone
// cannot prove COW isolation, zero-fill, or file and shared alias coherence.
fn advice() {
    let advise = |addr, len, op| sys(233, [addr, len, op, 0, 0, 0]);
    let anon = sys(222, [0, 4 * PAGE, 3, PRIVATE_ANON, usize::MAX, 0]);
    let shared = sys(222, [0, PAGE, 3, 0x21, usize::MAX, 0]);
    check(anon > 0 && shared > 0, 151);
    let (a, shared) = (anon as usize, shared as usize);
    let (b, c, d) = (a + PAGE, a + 2 * PAGE, a + 3 * PAGE);
    for (page, value) in [(a, 11), (b, 22), (c, 33), (d, 44), (shared, 55)] {
        write_word(page, value);
    }
    check(
        advise(a + 1, PAGE, 0) == -22 && advise(a, 0, 1234) == -22,
        152,
    );
    check(
        sys(228, [a, PAGE, 0, 0, 0, 0]) == 0 && advise(a, PAGE, 4) == -22,
        153,
    );
    check(sys(229, [a, PAGE, 0, 0, 0, 0]) == 0, 154);
    check(
        advise(shared, PAGE, 18) == -22 && advise(shared, PAGE, 8) == -22,
        155,
    );
    check(advise(shared, PAGE, 4) == 0 && read_word(shared) == 55, 156);
    check(advise(a, 2 * PAGE, 18) == 0 && advise(b, 1, 19) == 0, 157);
    check(advise(c, 0, 18) == 0 && advise(d, 1, 10) == 0, 158);
    let child = sys(220, [SIGCHLD, 0, 0, 0, 0, 0]);
    if child == 0 {
        check(
            read_word(a) == 0 && read_word(b) == 22 && read_word(c) == 33,
            159,
        );
        check(advise(d, 1, 0) == -12, 160);
        write_word(a, 77);
        protect(c, 0);
        check(
            advise(c, 1, 4) == 0 && sys(163, [7, c, 0, 0, 0, 0]) == -14,
            161,
        );
        protect(c, 3);
        check(read_word(c) == 0, 162);
        write_word(c, 88);
        let grandchild = sys(220, [SIGCHLD, 0, 0, 0, 0, 0]);
        if grandchild == 0 {
            check(read_word(a) == 0 && read_word(c) == 88, 163);
            write_word(shared, 66);
            finish(0);
        }
        wait_child(grandchild);
        check(read_word(a) == 77, 164);
        finish(0);
    }
    wait_child(child);
    check(
        read_word(a) == 11 && read_word(c) == 33 && read_word(d) == 44 && read_word(shared) == 66,
        165,
    );
    check(advise(b, PAGE + 1, 4) == 0, 166);
    check(
        read_word(a) == 11 && read_word(b) == 0 && read_word(c) == 0 && read_word(d) == 44,
        167,
    );
    check(sys(215, [a, 4 * PAGE, 0, 0, 0, 0]) == 0, 168);
    check(sys(215, [shared, PAGE, 0, 0, 0, 0]) == 0, 169);

    let path = c"/tmp/adv-file".as_ptr() as usize;
    let fd = sys(56, [(-100isize) as usize, path, 0o102, 0o600, 0, 0]);
    check(
        fd >= 0 && sys(46, [fd as usize, PAGE, 0, 0, 0, 0]) == 0,
        170,
    );
    let map = |flags| sys(222, [0, PAGE, 3, flags, fd as usize, 0]);
    let (file, alias, private) = (map(1), map(1), map(2));
    check(file > 0 && alias > 0 && private > 0, 171);
    check(sys(57, [fd as usize, 0, 0, 0, 0, 0]) == 0, 172);
    let (file, alias, private) = (file as usize, alias as usize, private as usize);
    write_word(file, 90);
    write_word(private, 91);
    check(
        advise(private, PAGE, 4) == 0 && read_word(private) == 90,
        173,
    );
    check(advise(file, PAGE, 4) == 0 && read_word(alias) == 90, 174);
    write_word(private, 92);
    check(
        advise(private, PAGE, 9) == -13 && advise(file, PAGE, 9) == 0,
        175,
    );
    check(
        read_word(alias) == 0 && read_word(file) == 0 && read_word(private) == 92,
        176,
    );
    for addr in [file, alias, private] {
        check(sys(215, [addr, PAGE, 0, 0, 0, 0]) == 0, 177);
    }
}

fn exec_attachment() {
    let id = segment();
    let child = sys(220, [SIGCHLD, 0, 0, 0, 0, 0]);
    if child == 0 {
        let page = attach(id);
        remove(id);
        write_word(page, 244);
        let missing = c"/missing-exec-target".as_ptr() as usize;
        let bad_argv = [missing, 0];
        check(
            sys(221, [missing, bad_argv.as_ptr() as usize, 0, 0, 0, 0]) == -2,
            32,
        );
        check(read_word(page) == 244, 33);
        // Pass the old ID to a new image, which checks that exec released
        // the final attachment before it started running.
        let mut digits = [0u8; 24];
        let mut start = digits.len() - 1;
        let mut n = id;
        loop {
            start -= 1;
            digits[start] = b'0' + (n % 10) as u8;
            n /= 10;
            if n == 0 {
                break;
            }
        }
        let argv = [PATH.as_ptr() as usize, digits[start..].as_ptr() as usize, 0];
        sys(221, [argv[0], argv.as_ptr() as usize, 0, 0, 0, 0]);
        finish(34);
    }
    wait_child(child);
    check_gone(id);
}

#[unsafe(no_mangle)]
extern "C" fn run(stack: *const usize) -> ! {
    // SAFETY: _start passed the untouched Linux initial stack. The probe
    // is the only caller of its two-argument exec mode and supplies digits.
    unsafe {
        if stack.read() == 2 {
            let mut ptr = stack.add(2).read() as *const u8;
            let mut id = 0usize;
            while ptr.read().is_ascii_digit() {
                id = id * 10 + (ptr.read() - b'0') as usize;
                ptr = ptr.add(1);
            }
            check_gone(id);
            finish(0);
        }
    }
    #[cfg(target_arch = "riscv64")]
    image_fork();
    inherited_text();
    advice();
    prefault_anonymous();
    sparse_reuse();
    large_reservations();
    private_mapping();
    shared_mapping();
    keyed_permissions();
    #[cfg(target_arch = "loongarch64")]
    shared_futex_identity();
    exec_attachment();
    sys(64, [1, PASS.as_ptr() as usize, PASS.len(), 0, 0, 0]);
    finish(0);
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo<'_>) -> ! {
    finish(126)
}
