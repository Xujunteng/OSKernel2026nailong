// SPDX-License-Identifier: GPL-3.0-only
//! Check synchronous LoongArch signal delivery without a libc wrapper.
use super::{PAGE, SIGCHLD, check, exit, protect, sys, wait_for};
use core::arch::asm;
use core::sync::atomic::{AtomicUsize, Ordering::SeqCst};

static FAULT_ADDRESS: AtomicUsize = AtomicUsize::new(0);
static HANDLED: AtomicUsize = AtomicUsize::new(0);

extern "C" fn handler(signal: usize, info: &[u8; 128], _: usize) {
    let code = i32::from_ne_bytes(info[8..12].try_into().unwrap());
    let address = usize::from_ne_bytes(info[16..24].try_into().unwrap());
    check(
        i32::from_ne_bytes(info[..4].try_into().unwrap()) == signal as i32,
        201,
    );
    check(address == FAULT_ADDRESS.load(SeqCst), 202);
    match (signal, code) {
        (11, 2) => {
            check(HANDLED.fetch_add(1, SeqCst) == 0, 203);
            check(protect(address & !(PAGE - 1), PAGE, 3) == 0, 204);
        }
        (11, 1) | (7, 2) => exit(41),
        _ => exit(205),
    }
}

fn disposition(signal: usize, handler: usize) {
    let action = [handler, 4, 0]; // SA_SIGINFO, kernel asm-generic layout
    check(
        sys(134, [signal, action.as_ptr() as usize, 0, 8, 0, 0]) == 0,
        206,
    );
}

fn store(address: usize) {
    // SAFETY: this guest instruction must fault or write to its own mapping.
    unsafe {
        asm!("st.b {value}, {addr}, 0", value = in(reg) 73usize, addr = in(reg) address, options(nostack))
    };
}

fn child(f: impl FnOnce(), expected: i32) {
    let pid = sys(220, [SIGCHLD, 0, 0, 0, 0, 0]);
    if pid == 0 {
        f();
        exit(207);
    }
    wait_for(pid, expected);
}

pub(super) fn verify() {
    let page = sys(222, [0, PAGE, 1, 0x22, usize::MAX, 0]);
    check(page > 0, 208);
    let address = page as usize + 9;
    FAULT_ADDRESS.store(address, SeqCst);
    let handler = handler as *const () as usize;
    disposition(11, handler);
    store(address);
    // SAFETY: the handler changed this page to readable and writable.
    check(
        HANDLED.load(SeqCst) == 1 && unsafe { (address as *const u8).read_volatile() } == 73,
        209,
    );
    check(sys(215, [page as usize, PAGE, 0, 0, 0, 0]) == 0, 210);
    child(|| store(address), 41 << 8);
    for action in [0, 1] {
        child(
            || {
                disposition(11, action);
                store(address);
            },
            11,
        );
    }
    child(
        || {
            let blocked = 1u64 << 10;
            check(
                sys(135, [0, (&raw const blocked) as usize, 0, 8, 0, 0]) == 0,
                211,
            );
            store(address);
        },
        11,
    );

    let fd = sys(
        56,
        [
            (-100isize) as usize,
            c"/page-signal-file".as_ptr() as usize,
            0x42,
            0o600,
            0,
            0,
        ],
    );
    check(
        fd >= 0 && sys(64, [fd as usize, b"x".as_ptr() as usize, 1, 0, 0, 0]) == 1,
        212,
    );
    let file = sys(222, [0, 2 * PAGE, 1, 2, fd as usize, 0]);
    check(file > 0, 213);
    let past_eof = file as usize + PAGE + 1;
    FAULT_ADDRESS.store(past_eof, SeqCst);
    disposition(7, handler);
    child(
        || {
            // SAFETY: accessing the mapped page beyond EOF must raise SIGBUS.
            unsafe { asm!("ld.b $zero, {addr}, 0", addr = in(reg) past_eof, options(nostack)) };
        },
        41 << 8,
    );

    let msg = b"LA caught synchronous page faults, retried store, SIGBUS and fatal wait status verified\n";
    check(
        sys(64, [1, msg.as_ptr() as usize, msg.len(), 0, 0, 0]) == msg.len() as isize,
        214,
    );
}
