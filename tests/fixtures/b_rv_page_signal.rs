// SPDX-License-Identifier: GPL-3.0-only
//! Check synchronous RV fault delivery, address reporting and wait status.
#![no_std]
#![no_main]

use core::arch::asm;
use core::sync::atomic::{AtomicUsize, Ordering::SeqCst};

static ADDRESS: AtomicUsize = AtomicUsize::new(0);
static CALLS: AtomicUsize = AtomicUsize::new(0);

fn sys(id: usize, a: [usize; 6]) -> isize {
    let rc;
    // SAFETY: RV64 syscall ABI, pointers either refer to a live object or
    // intentionally exercise a user fault in this single-hart guest.
    unsafe {
        asm!("ecall", in("a7") id, inlateout("a0") a[0] => rc, in("a1") a[1],
             in("a2") a[2], in("a3") a[3], in("a4") a[4], in("a5") a[5], options(nostack));
    }
    rc
}

fn finish(code: usize) -> ! {
    sys(94, [code, 0, 0, 0, 0, 0]);
    loop {
        core::hint::spin_loop();
    }
}

fn check(ok: bool, code: usize) {
    if !ok {
        finish(code);
    }
}

extern "C" fn handler(signo: usize, info: &[u8; 128], _: usize) {
    let addr = usize::from_ne_bytes(info[16..24].try_into().unwrap());
    let code = i32::from_ne_bytes(info[8..12].try_into().unwrap());
    check(
        i32::from_ne_bytes(info[..4].try_into().unwrap()) == signo as i32,
        10,
    );
    check(addr == ADDRESS.load(SeqCst), 11);
    match (signo, code) {
        (11, 1) | (7, 2) => finish(41), // MAPERR or SIGBUS from accessing a page past EOF
        (11, 2) => {
            check(CALLS.fetch_add(1, SeqCst) == 0, 12);
            check(sys(226, [addr & !4095, 4096, 3, 0, 0, 0]) == 0, 13);
        }
        _ => finish(14),
    }
}

fn action(signo: usize, handler: usize) {
    let wire = [handler, 4, 0]; // SA_SIGINFO
    check(
        sys(134, [signo, wire.as_ptr() as usize, 0, 8, 0, 0]) == 0,
        15,
    );
}

fn store(address: usize) {
    // SAFETY: this U-mode instruction is deliberately retried after sigreturn.
    unsafe {
        asm!("sb {byte}, 0({addr})", byte = in(reg) 93usize, addr = in(reg) address, options(nostack));
    }
}

fn child(f: impl FnOnce(), status: i32) {
    let pid = sys(220, [17, 0, 0, 0, 0, 0]);
    if pid == 0 {
        f();
        finish(16);
    }
    let mut observed = -1i32;
    check(
        pid > 0
            && sys(
                260,
                [pid as usize, (&raw mut observed) as usize, 0, 0, 0, 0],
            ) == pid,
        17,
    );
    check(status == observed, 18);
}

// The synthetic image has a writable executable load segment. A pread
// replaces a previously executed addi without a user fence.i.
static mut CODE: [u32; 2] = [0x00100513, 0x00008067];

fn resident_retry() {
    let fd = sys(
        56,
        [
            (-100isize) as usize,
            c"/tmp/retry".as_ptr() as usize,
            0x242,
            0o600,
            0,
            0,
        ],
    );
    let base = sys(222, [0, 4 * 4096, 3, 0x22, usize::MAX, 0]);
    check(fd >= 0 && base > 0, 30);
    let fd = fd as usize;
    let p = base as usize + 4096;
    // Prime both the fd and the zero-page read translation.
    for _ in 0..2 {
        check(sys(64, [fd, p, 8, 0, 0, 0]) == 8, 31);
    }
    let (mut value, mut sentinel, mut call) = (0x12345678usize, 0x76543210usize, 64usize);
    // SAFETY: writable private zero leaf. a7 deliberately looks like write.
    unsafe {
        asm!("sd a0, 0(a1)", inout("a0") value, in("a1") p, inout("a7") call,
             inout("t2") sentinel, options(nostack));
    }
    check((value, sentinel, call) == (0x12345678, 0x76543210, 64), 32);
    check(sys(64, [fd, p, 8, 0, 0, 0]) == 8, 33);
    check(sys(62, [fd, 0, 1, 0, 0, 0]) == 24, 34);
    let dst = p + 8192 - 3;
    // SAFETY: materialize both writable destination pages before copyout.
    unsafe {
        (dst as *mut u8).write_volatile(1);
        ((dst + 23) as *mut u8).write_volatile(1);
    }
    check(sys(67, [fd, dst, 24, 0, 0, 0]) == 24, 35);
    // SAFETY: the entire unaligned range is in the live mapping.
    check(
        unsafe { (dst as *const [usize; 3]).read_unaligned() } == [0, 0, value],
        36,
    );
    check(sys(64, [fd, dst, 24, 0, 0, 0]) == 24, 37);
    check(sys(62, [fd, 0, 1, 0, 0, 0]) == 48, 38);
    let code = (&raw mut CODE) as usize;
    // SAFETY: both instruction sequences return a small integer in a0.
    let execute: unsafe extern "C" fn() -> usize = unsafe { core::mem::transmute(code) };
    check(unsafe { execute() } == 1, 39);
    let patch = 0x02a00513u32;
    check(
        sys(68, [fd, (&raw const patch) as usize, 4, 0, 0, 0]) == 4,
        40,
    );
    check(
        sys(67, [fd, code, 4, 0, 0, 0]) == 4 && unsafe { execute() } == 42,
        42,
    );
    check(sys(62, [fd, 0, 1, 0, 0, 0]) == 48, 43);
    check(sys(57, [fd, 0, 0, 0, 0, 0]) == 0, 44);
    check(sys(215, [base as usize, 4 * 4096, 0, 0, 0, 0]) == 0, 45);
}

#[unsafe(no_mangle)]
extern "C" fn _start() -> ! {
    resident_retry();
    let page = sys(222, [0, 4096, 1, 0x22, usize::MAX, 0]);
    check(page > 0, 19);
    let addr = page as usize + 9;
    let catch = handler as *const () as usize;
    action(11, catch);
    ADDRESS.store(addr, SeqCst);
    store(addr);
    // SAFETY: the signal handler upgraded the anonymous page to RW.
    check(
        CALLS.load(SeqCst) == 1 && unsafe { (addr as *const u8).read_volatile() } == 93,
        20,
    );

    check(sys(215, [page as usize, 4096, 0, 0, 0, 0]) == 0, 21);
    child(|| store(addr), 41 << 8);
    child(
        || {
            action(11, 0);
            store(addr);
        },
        11,
    );
    child(
        || {
            action(11, 1);
            store(addr);
        },
        11,
    );
    child(
        || {
            let mask = 1u64 << 10;
            check(
                sys(135, [0, (&raw const mask) as usize, 0, 8, 0, 0]) == 0,
                22,
            );
            store(addr);
        },
        11,
    );

    // Map a real file beyond EOF. A read of page two must generate SIGBUS.
    let fd = sys(
        56,
        [
            (-100isize) as usize,
            c"/short".as_ptr() as usize,
            0x42,
            0o600,
            0,
            0,
        ],
    );
    check(
        fd >= 0 && sys(64, [fd as usize, b"x".as_ptr() as usize, 1, 0, 0, 0]) == 1,
        23,
    );
    let base = sys(222, [0, 8192, 1, 2, fd as usize, 0]);
    check(base > 0, 24);
    let past = base as usize + 4097;
    ADDRESS.store(past, SeqCst);
    action(7, catch);
    child(
        || {
            // SAFETY: this deliberate user access should enter the handler.
            unsafe {
                asm!("lbu zero, 0({addr})", addr = in(reg) past, options(nostack));
            }
        },
        41 << 8,
    );

    let msg = b"RV caught page fault, resumed store, SIGBUS and fatal wait status verified\n";
    sys(64, [1, msg.as_ptr() as usize, msg.len(), 0, 0, 0]);
    finish(0)
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo<'_>) -> ! {
    finish(99)
}
