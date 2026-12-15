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
static mut IMAGE_PAGE: ImagePage = ImagePage([0; PAGE]);

fn protect(addr: usize, bytes: usize, prot: usize) -> isize {
    sys(226, [addr, bytes, prot, 0, 0, 0])
}

#[unsafe(no_mangle)]
extern "C" fn _start() -> ! {
    let image = unsafe { (&raw mut IMAGE_PAGE.0).cast::<u8>() };
    unsafe { image.write_volatile(73) };
    check(protect(image as usize, PAGE, 1) == 0, 20);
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
