// SPDX-License-Identifier: GPL-3.0-only
//! Check repeated LA fork, ELF protection changes and kernel copyout COW.
//! Syscall helpers adapted from b_la_process_probe.rs in this repository.
#![no_main]
#![no_std]

use core::arch::asm;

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
static mut COPYOUT_PAGE: ImagePage = ImagePage([0; PAGE]);
static mut STORE_PAGE: ImagePage = ImagePage([0; PAGE]);
static mut IMAGE_PAGE: ImagePage = ImagePage([0; PAGE]);

fn protect(addr: usize, bytes: usize, prot: usize) -> isize {
    sys(226, [addr, bytes, prot, 0, 0, 0])
}

fn now() -> u64 {
    let mut ts = [u64::MAX; 2];
    check(sys(113, [1, ts.as_mut_ptr() as usize, 0, 0, 0, 0]) == 0, 40);
    check(ts[1] < 1_000_000_000, 41);
    ts[0] * 1_000_000_000 + ts[1]
}

fn check_deadlines() {
    let fd = sys(20, [0; 6]);
    check(fd >= 0, 42);
    let mut event = [0u64; 2];
    for timeout in [0, 1, 2, 5].into_iter().cycle().take(24) {
        let start = now();
        let events = event.as_mut_ptr() as usize;
        check(sys(22, [fd as usize, events, 1, timeout, 0, 8]) == 0, 43);
        check(now() >= start + timeout as u64 * 1_000_000, 44);
    }
    check(sys(57, [fd as usize, 0, 0, 0, 0, 0]) == 0, 45);
    check(sys(113, [1, usize::MAX, 0, 0, 0, 0]) == -14, 46);
}

// Exercise the direct child return and its fallback on nested fork, mprotect
// and reuse of a formerly private address for shared anonymous memory.
fn check_fork_paths() {
    let va = sys(222, [0, PAGE, 3, 0x22, usize::MAX, 0]);
    check(va > 0, 51);
    let byte = va as *mut u8;
    unsafe { byte.write_volatile(12) };
    for step in 0..6 {
        let child = sys(220, [17, 0, 0, 0, 0, 0]);
        if child == 0 {
            check(unsafe { byte.read_volatile() } == 12, 52);
            unsafe { byte.write_volatile(53) };
            if step == 3 {
                let grandchild = sys(220, [17, 0, 0, 0, 0, 0]);
                if grandchild == 0 {
                    check(unsafe { byte.read_volatile() } == 53, 54);
                    unsafe { byte.write_volatile(55) };
                    exit(0);
                }
                wait_for(grandchild, 0);
                check(unsafe { byte.read_volatile() } == 53, 56);
            }
            if step == 4 {
                check(protect(va as usize, PAGE, 0) == 0, 57);
            }
            exit(0);
        }
        wait_for(child, 0);
        check(unsafe { byte.read_volatile() } == 12, 58);
        unsafe { byte.write_volatile(12) };
    }
    check(
        sys(222, [va as usize, PAGE, 3, 0x31, usize::MAX, 0]) == va,
        59,
    );
    unsafe { byte.write_volatile(61) };
    let child = sys(220, [17, 0, 0, 0, 0, 0]);
    if child == 0 {
        check(unsafe { byte.read_volatile() } == 61, 62);
        unsafe { byte.write_volatile(63) };
        exit(0);
    }
    wait_for(child, 0);
    check(unsafe { byte.read_volatile() } == 63, 64);
    check(sys(215, [va as usize, PAGE, 0, 0, 0, 0]) == 0, 65);
}

fn check_masks(readonly: usize) {
    let set = 1u64 << 9;
    let ptr = (&raw const set) as usize;
    let mut old = 0u64;
    let out = (&raw mut old) as usize;
    check(sys(135, [2, ptr, out, 8, 0, 0]) == 0, 66);
    let mut seen = 0u64;
    let dst = (&raw mut seen) as usize;
    check(sys(135, [1, ptr, readonly, 8, 0, 0]) == -14, 67);
    check(sys(135, [1, ptr, out, 7, 0, 0]) == -22, 68);
    check(sys(135, [2, out, dst, 8, 0, 0]) == 0 && seen == set, 69);
}

// Reserve the LA low mmap window without touching its frames. A second
// private allocation must still work, including COW and reuse after unmap.
fn check_sparse_heap() {
    const WINDOW: usize = 48 << 20;
    let base = sys(222, [0, WINDOW, 3, 0x22, usize::MAX, 0]);
    check(base > 0, 70);
    let request = [0, PAGE * 4, 3, 0x22, usize::MAX, 0];
    let va = sys(222, request);
    check(va >= base + WINDOW as isize, 71);
    let last = (va as usize + 4 * PAGE - 1) as *mut u8;
    unsafe { last.write_volatile(23) };
    let child = sys(220, [17, 0, 0, 0, 0, 0]);
    if child == 0 {
        check(unsafe { last.read_volatile() } == 23, 72);
        unsafe { last.write_volatile(42) };
        exit(0);
    }
    wait_for(child, 0);
    check(unsafe { last.read_volatile() } == 23, 73);
    check(protect(va as usize, PAGE, 1) == 0, 74);
    check(sys(113, [1, va as usize, 0, 0, 0, 0]) == -14, 75);
    let drop_high = [va as usize, PAGE * 4, 0, 0, 0, 0];
    check(sys(215, drop_high) == 0, 76);
    check(sys(222, request) == va, 77);
    check(unsafe { last.read_volatile() } == 0, 78);
    check(sys(215, drop_high) == 0, 79);
    check(sys(215, [base as usize, WINDOW, 0, 0, 0, 0]) == 0, 80);
    check(sys(222, request) == base, 81);
    check(sys(215, [base as usize, PAGE * 4, 0, 0, 0, 0]) == 0, 82);
}

// Repeated child slots must not keep either PLV3 stores or kernel copyout.
fn check_clean_image() {
    let store = unsafe { (&raw mut STORE_PAGE.0).cast::<u64>() };
    let out = unsafe { (&raw mut COPYOUT_PAGE.0).cast::<u64>() };
    for turn in 0..5 {
        let child = sys(220, [17, 0, 0, 0, 0, 0]);
        if child == 0 {
            check(unsafe { store.read_volatile() } == turn, 83);
            check(unsafe { out.read_volatile() } == 0, 84);
            unsafe { store.write_volatile(99) };
            check(sys(113, [1, out as usize, 0, 0, 0, 0]) == 0, 85);
            if turn == 1 {
                unsafe { out.write_volatile(123) };
                check(unsafe { out.read_volatile() } == 123, 86);
            }
            exit(0);
        }
        wait_for(child, 0);
        check(unsafe { out.read_volatile() } == 0, 87);
        check(unsafe { store.read_volatile() } == turn, 88);
        unsafe { store.write_volatile(turn + 1) };
    }
}

#[unsafe(no_mangle)]
extern "C" fn _start() -> ! {
    check_clean_image();
    check_deadlines();
    check_sparse_heap();
    check_fork_paths();
    let image = unsafe { (&raw mut IMAGE_PAGE.0).cast::<u8>() };
    unsafe { image.write_volatile(73) };
    check(protect(image as usize, PAGE, 1) == 0, 20);
    check(sys(113, [1, image as usize, 0, 0, 0, 0]) == -14, 47);
    check(unsafe { image.read_volatile() } == 73, 48);
    check_masks(image as usize);
    let va = sys(222, [0, PAGE, 3, 0x22, usize::MAX, 0]);
    check(va > 0, 21);
    let anon = va as *mut u8;
    unsafe {
        anon.write_volatile(27);
        anon.add(8).cast::<u64>().write_volatile(u64::MAX)
    };
    for i in 0..8 {
        if i == 5 {
            check(protect(image as usize, PAGE, 3) == 0, 22);
            unsafe { image.write_volatile(81) };
            check(protect(image as usize, PAGE, 1) == 0, 23);
        }
        let value = if i < 5 { 73 } else { 81 };
        let child = sys(220, [17, 0, 0, 0, 0, 0]);
        if child == 0 {
            check(unsafe { image.read_volatile() } == value, 24);
            check(unsafe { anon.read_volatile() } == 27, 25);
            // Kernel write via clock_gettime COWs the page. Read it immediately.
            check(sys(113, [1, va as usize, 0, 0, 0, 0]) == 0, 26);
            check(
                unsafe { anon.add(8).cast::<u64>().read_volatile() } < 1_000_000_000,
                27,
            );
            unsafe { anon.write_volatile(46) };
            if i == 2 {
                check(protect(image as usize, PAGE, 3) == 0, 28);
                unsafe { image.write_volatile(66) };
            }
            if i == 6 {
                unsafe { image.write_volatile(3) };
                exit(29);
            }
            exit(0);
        }
        wait_for(child, if i == 6 { 11 } else { 0 });
        check(
            unsafe {
                anon.read_volatile() == 27 && anon.add(8).cast::<u64>().read_volatile() == u64::MAX
            } && unsafe { image.read_volatile() } == value,
            30,
        );
    }
    let msg = b"LA repeated fork, private ELF and clock copyout COW verified\n";
    sys(64, [1, msg.as_ptr() as usize, msg.len(), 0, 0, 0]);
    exit(0)
}
#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    exit(99)
}
