// SPDX-License-Identifier: GPL-3.0-only
//! RV Linux ABI probe on a separate, synthetic disk.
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
const PASS: &[u8] = b"RV private mmap, COW copyout and SysV shm lifetime verified\n";

global_asm!(".global _start", "_start:", "mv a0, sp", "tail run");

fn sys(number: usize, [a, b, c, d, e, f]: [usize; 6]) -> isize {
    let result;
    // SAFETY: direct register ABI. All pointed-to data remain live during the syscall.
    unsafe {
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
    let child = sys(220, [SIGCHLD | CHILD_SETTID, 0, 0, 0, tid, 0]);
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
    // RV64 shmid_ds as returned by IPC_STAT. shmid_ds.shm_segsz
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
    private_mapping();
    shared_mapping();
    keyed_permissions();
    exec_attachment();
    sys(64, [1, PASS.as_ptr() as usize, PASS.len(), 0, 0, 0]);
    finish(0);
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo<'_>) -> ! {
    finish(126)
}
