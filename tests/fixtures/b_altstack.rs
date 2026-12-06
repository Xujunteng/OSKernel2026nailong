// SPDX-License-Identifier: GPL-3.0-only
//! Verify stack_t and handler stack pointers across RV64 and LA64 signal delivery.
use super::{
    Stdout, check, close, finish, fork, pid, pipe, receive, start_thread, sys, sys4, wait,
};
use core::arch::asm;
use core::fmt::Write;
use core::sync::atomic::{AtomicUsize, Ordering::Relaxed};

#[cfg(target_arch = "riscv64")]
const ARCH: &str = "RV";
#[cfg(target_arch = "loongarch64")]
const ARCH: &str = "LA";

#[inline(always)]
fn stack_pointer() -> usize {
    let sp;
    // Read the active userspace stack register at this observation point.
    unsafe {
        #[cfg(target_arch = "riscv64")]
        asm!("mv {}, sp", out(reg) sp, options(nostack, nomem));
        #[cfg(target_arch = "loongarch64")]
        asm!("move {}, $sp", out(reg) sp, options(nostack, nomem));
    }
    sp
}

const DISABLE: i32 = 2;
const AUTODISARM: i32 = i32::MIN;
const SA_ONSTACK: usize = 0x0800_0000;
const BYTES: usize = 32 * 1024;

#[repr(C)]
#[derive(Clone, Copy, PartialEq, Eq)]
struct Stack {
    sp: usize,
    flags: i32,
    size: usize,
}

static BASE: AtomicUsize = AtomicUsize::new(0);
const OFF: Stack = Stack {
    sp: 0,
    flags: DISABLE,
    size: 0,
};
static OUTER: AtomicUsize = AtomicUsize::new(0);
static INNER: AtomicUsize = AtomicUsize::new(0);

fn area(flags: i32) -> Stack {
    Stack {
        sp: BASE.load(Relaxed),
        flags,
        size: BYTES,
    }
}

fn set(stack: &Stack) -> isize {
    sys(132, stack as *const Stack as isize, 0, 0)
}

fn current() -> Stack {
    let mut stack = Stack {
        sp: usize::MAX,
        flags: -1,
        size: usize::MAX,
    };
    check(sys(132, 0, (&raw mut stack) as isize, 0) == 0, 170);
    stack
}

pub(super) fn expect_disabled() {
    check(current() == OFF, 171);
}

pub(super) fn enable() {
    check(set(&area(0)) == 0, 172);
}

fn raise(number: isize) {
    check(sys(129, pid(), number, 0) == 0, 173);
}

fn action(number: isize, flags: usize) {
    let action = [handler as *const () as usize, flags | 4, 0]; // SA_SIGINFO
    check(sys4(134, number, action.as_ptr() as isize, 0, 8) == 0, 174);
}

extern "C" fn handler(number: i32, _: usize, context: *const u8) {
    let mut local = 0u8;
    // Force storage for a live handler local. Keep it across the nested delivery.
    let address = stack_pointer();
    unsafe { (&raw mut local).write_volatile(61) };
    if number == 12 {
        INNER.store(address, Relaxed);
        return;
    }
    OUTER.store(address, Relaxed);
    // uc_flags and uc_link precede uc_stack in the Linux LP64 ucontext.
    let saved = unsafe { context.add(16).cast::<Stack>().read() };
    if saved.flags == AUTODISARM {
        check(saved == area(AUTODISARM) && current() == OFF, 175);
    } else {
        let on = (area(0).sp..area(0).sp + BYTES).contains(&address);
        if on {
            check(saved == area(0) && current() == area(1), 176);
            check(set(&OFF) == -1, 177); // EPERM on the currently active stack.
        }
    }
    raise(12);
    check(
        stack_pointer() == address && unsafe { (&raw const local).read_volatile() } == 61,
        178,
    );
}

extern "C" fn worker(ready: isize) -> ! {
    // CLONE_VM without CLONE_VFORK starts this thread with no alternate stack.
    let result = if current() == OFF { b"x" } else { b"!" };
    check(sys(64, ready, result.as_ptr() as isize, 1) == 1, 179);
    finish(0)
}

pub(super) fn verify() {
    expect_disabled();
    // Use an ordinary anonymous mapping, independent of the ELF image and the main stack.
    let base = sys4(222, 0, BYTES as isize, 3, 0x22);
    check(base > 0, 180);
    BASE.store(base as usize, Relaxed);
    check(
        set(&Stack {
            flags: 7,
            ..area(0)
        }) == -22,
        180,
    );
    check(set(&Stack { size: 1, ..area(0) }) == -12, 181);
    #[cfg(target_arch = "riscv64")]
    let minimum_size = 2048;
    #[cfg(target_arch = "loongarch64")]
    let minimum_size = 4096;
    check(
        set(&Stack {
            size: minimum_size - 1,
            ..area(0)
        }) == -12,
        194,
    );
    let minimum = Stack {
        size: minimum_size,
        ..area(0)
    };
    check(set(&minimum) == 0 && current() == minimum, 195);
    enable();
    let range = area(0).sp..area(0).sp + BYTES;
    check(current() == area(0), 182);
    action(10, 0);
    action(12, 0);
    raise(10);
    let plain = OUTER.load(Relaxed);
    check(plain != 0 && !range.contains(&plain), 183);

    action(10, SA_ONSTACK);
    action(12, SA_ONSTACK);
    let before = stack_pointer();
    raise(10);
    let after = stack_pointer();
    check(before == after && !range.contains(&after), 196);
    let outer = OUTER.load(Relaxed);
    let inner = INNER.load(Relaxed);
    check(
        range.contains(&outer) && range.contains(&inner) && inner < outer,
        184,
    );
    check(current() == area(0), 185);

    let fds = pipe();
    start_thread(worker, fds[1]);
    receive(fds[0]);
    fds.into_iter().for_each(close);
    let child = fork();
    if child == 0 {
        check(current() == area(0) && set(&OFF) == 0, 186);
        finish(0)
    }
    check(wait(child, 0) == (child, 0) && current() == area(0), 187);
    check(set(&area(AUTODISARM)) == 0, 188);
    raise(10);
    check(
        range.contains(&OUTER.load(Relaxed)) && current() == area(AUTODISARM),
        189,
    );
    check(set(&OFF) == 0, 190);
    raise(10);
    check(
        !range.contains(&OUTER.load(Relaxed)) && current() == OFF,
        191,
    );

    check(
        writeln!(
            Stdout,
            "{ARCH} altstack base={:#x} end={:#x} plain={plain:#x} outer={outer:#x} nested={inner:#x} before={before:#x} after={after:#x}",
            range.start, range.end
        )
        .is_ok(),
        192,
    );
    check(
        writeln!(
            Stdout,
            "{ARCH} altstack handler addresses, nesting, autodisarm, fork and thread state verified"
        )
        .is_ok(),
        193,
    );
}
