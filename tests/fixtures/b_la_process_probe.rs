// SPDX-License-Identifier: GPL-3.0-only
//! Check LoongArch fork TIDs and process-local page protections from PLV3.
#![no_main]
#![no_std]

use core::arch::asm;

const SET_TID: usize = 0x0100_0000;
const CLEAR_TID: usize = 0x0020_0000;
const SIGCHLD: usize = 17;

fn sys(id: usize, [a, b, c, d, e, f]: [usize; 6]) -> isize {
    let result;
    unsafe {
        asm!("syscall 0", in("$a7") id, inlateout("$a0") a => result,
             in("$a1") b, in("$a2") c, in("$a3") d, in("$a4") e, in("$a5") f,
             options(nostack));
    }
    result
}

fn exit(status: usize) -> ! {
    sys(93, [status, 0, 0, 0, 0, 0]);
    loop {
        core::hint::spin_loop();
    }
}

fn check(condition: bool, step: usize) {
    if !condition {
        exit(step)
    }
}

fn wait_for(child: isize, expected_status: i32) {
    let mut status = -1;
    check(child > 0, 3);
    check(
        sys(
            260,
            [child as usize, (&raw mut status) as usize, 0, 0, 0, 0],
        ) == child,
        4,
    );
    check(status == expected_status, 5);
}

const PAGE: usize = 4096;

#[repr(align(4096))]
struct ImagePage([u8; PAGE]);
static mut IMAGE_PAGE: ImagePage = ImagePage([0; PAGE]);

fn protect(addr: usize, bytes: usize, prot: usize) -> isize {
    sys(226, [addr, bytes, prot, 0, 0, 0])
}

fn mapping_permissions() {
    let image = unsafe { (&raw mut IMAGE_PAGE.0).cast::<u8>() };
    unsafe { image.write_volatile(73) };
    check(protect(image as usize, PAGE, 1) == 0, 20);
    check(sys(17, [image as usize, 64, 0, 0, 0, 0]) == -14, 21);
    let child = sys(220, [SIGCHLD, 0, 0, 0, 0, 0]);
    if child == 0 {
        // The forked page is still read-only in the hardware page table.
        unsafe { image.write_volatile(37) };
        exit(22);
    }
    wait_for(child, 11);
    check(unsafe { image.read_volatile() } == 73, 23);
    let child = sys(220, [SIGCHLD, 0, 0, 0, 0, 0]);
    if child == 0 {
        check(protect(image as usize, 1, 3) == 0, 24);
        unsafe { image.write_volatile(37) };
        exit(0);
    }
    wait_for(child, 0);
    check(sys(17, [image as usize, 64, 0, 0, 0, 0]) == -14, 25);

    // A shared PROT_NONE reservation must retain its backing across fork.
    let va = sys(222, [0, PAGE, 0, 0x21, usize::MAX, 0]);
    check(va > 0, 26);
    let va = va as usize;
    let child = sys(220, [SIGCHLD, 0, 0, 0, 0, 0]);
    if child == 0 {
        check(protect(va, PAGE, 3) == 0, 27);
        unsafe { (va as *mut u8).write_volatile(92) };
        exit(0);
    }
    wait_for(child, 0);
    check(
        protect(va + 1, 1, 1) == -22 && protect(va, PAGE, 1) == 0,
        28,
    );
    check(unsafe { (va as *const u8).read_volatile() } == 92, 29);
    check(sys(215, [va, PAGE, 0, 0, 0, 0]) == 0, 30);

    // A shared file mapping keeps its original access rights after close.
    let fd = sys(
        56,
        [
            (-100isize) as usize,
            c"/process-probe".as_ptr() as usize,
            0,
            0,
            0,
            0,
        ],
    );
    check(fd >= 0, 31);
    let file = sys(222, [0, PAGE, 1, 1, fd as usize, 0]);
    check(file > 0 && sys(57, [fd as usize, 0, 0, 0, 0, 0]) == 0, 32);
    check(protect(file as usize, PAGE, 3) == -13, 33);
    check(unsafe { (file as *const u8).read_volatile() } == 0x7f, 34);
}

#[unsafe(no_mangle)]
extern "C" fn _start() -> ! {
    let pid = sys(172, [0; 6]);
    let mut private = -1i32;
    let local = &raw mut private;
    check(
        pid > 0 && sys(96, [local as usize, 0, 0, 0, 0, 0]) == pid,
        1,
    );
    check(unsafe { local.read_volatile() } == -1, 2);
    let child = sys(
        220,
        [SIGCHLD | SET_TID | CLEAR_TID, 0, 0, local as usize, 0, 0],
    );
    if child == 0 {
        check(
            unsafe { local.read_volatile() } as isize == sys(172, [0; 6]),
            6,
        );
        exit(0);
    }
    wait_for(child, 0);
    check(unsafe { local.read_volatile() } == -1, 7);

    let mapping = sys(222, [0, 4096, 3, 0x21, usize::MAX, 0]); // MAP_SHARED | MAP_ANONYMOUS
    check(mapping > 0, 8);
    let shared = mapping as *mut i32;
    let child = sys(
        220,
        [SIGCHLD | SET_TID | CLEAR_TID, 0, 0, shared as usize, 0, 0],
    );
    if child == 0 {
        check(
            unsafe { shared.read_volatile() } as isize == sys(172, [0; 6]),
            9,
        );
        exit(0);
    }
    wait_for(child, 0);
    // Even a shared page does not make a fork share the mm itself.
    check(unsafe { shared.read_volatile() } as isize == child, 10);
    check(sys(215, [shared as usize, 4096, 0, 0, 0, 0]) == 0, 11);
    mapping_permissions();
    let marker = b"LA fork TIDs and image, anonymous and file page protections verified\n";
    check(
        sys(64, [1, marker.as_ptr() as usize, marker.len(), 0, 0, 0]) == marker.len() as isize,
        12,
    );
    exit(0);
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo<'_>) -> ! {
    exit(13)
}
