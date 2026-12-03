// SPDX-License-Identifier: GPL-3.0-only
//! Validate clock_getres and single-hart affinity from LoongArch PLV3.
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

fn platform_queries() {
    let resolution = |clock| {
        let mut value = [u64::MAX; 2];
        check(
            sys(114, [clock, value.as_mut_ptr() as usize, 0, 0, 0, 0]) == 0,
            180,
        );
        value
    };
    let monotonic = resolution(1);
    check(
        monotonic[0] == 0 && (1..1_000_000_000).contains(&monotonic[1]),
        181,
    );
    for clock in [2, 3, 4, 6, 7] {
        check(resolution(clock) == monotonic, 195);
    }
    let realtime = resolution(0);
    check(realtime == [0, 30_518] || realtime == [1, 0], 196);
    check(resolution(5) == realtime, 197);
    check(sys(114, [1, 0, 0, 0, 0, 0]) == 0, 182);
    check(sys(114, [1, 1, 0, 0, 0, 0]) == -14, 183);
    check(sys(114, [99, 0, 0, 0, 0, 0]) == -22, 184);

    let tid = sys(178, [0; 6]) as usize;
    let mut mask = [usize::MAX; 2];
    let address = mask.as_mut_ptr() as usize;
    check(sys(123, [tid, 16, address, 0, 0, 0]) == 8, 185);
    check(mask == [1, usize::MAX], 186);
    check(sys(123, [1, 8, address, 0, 0, 0]) == 8 && mask[0] == 1, 198);
    check(sys(123, [0, 7, address, 0, 0, 0]) == -22, 187);
    check(sys(123, [0, 1 << 29, address, 0, 0, 0]) == -22, 194);
    check(sys(123, [0, 8, 1, 0, 0, 0]) == -14, 188);
    check(sys(123, [2_000_000, 8, address, 0, 0, 0]) == -3, 189);
    check(sys(122, [0, 1, address, 0, 0, 0]) == 0, 190);
    check(sys(122, [0, 0, address, 0, 0, 0]) == -22, 191);
    check(sys(122, [0, 8, 1, 0, 0, 0]) == -14, 192);
    let unavailable = 2usize;
    check(
        sys(122, [0, 8, (&raw const unavailable) as usize, 0, 0, 0]) == -22,
        193,
    );
    let marker = b"LA clock resolution and single-hart affinity verified\n";
    sys(64, [1, marker.as_ptr() as usize, marker.len(), 0, 0, 0]);
}

#[unsafe(no_mangle)]
extern "C" fn _start() -> ! {
    platform_queries();
    exit(0);
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo<'_>) -> ! {
    exit(100)
}
