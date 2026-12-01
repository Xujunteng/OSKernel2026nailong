// SPDX-License-Identifier: GPL-3.0-only
//! RISC-V Linux pipe and ppoll regression.
#![no_std]
#![no_main]

use core::{
    arch::asm,
    sync::atomic::{AtomicBool, Ordering},
};

fn syscall(id: usize, [a, b, c, d, e]: [usize; 5]) -> isize {
    let result;
    // SAFETY: the probe uses the Linux userspace syscall ABI. The five
    // arguments, including any user pointers, are validated by the guest.
    unsafe {
        asm!("ecall", in("a7") id, inlateout("a0") a => result,
             in("a1") b, in("a2") c, in("a3") d, in("a4") e, options(nostack));
    }
    result
}

fn finish(code: usize) -> ! {
    syscall(93, [code, 0, 0, 0, 0]);
    loop {
        core::hint::spin_loop();
    }
}

fn expect(actual: isize, wanted: isize, step: usize) {
    if actual != wanted {
        finish(step);
    }
}

#[repr(C)]
struct PollFd {
    fd: i32,
    events: u16,
    revents: u16,
}

fn poll(fd: &mut PollFd, timeout: Option<&mut [i64; 2]>) -> isize {
    let ptr = timeout.map_or(0, |time| time.as_mut_ptr() as usize);
    syscall(73, [fd as *mut PollFd as usize, 1, ptr, 0, 0])
}

fn pipe(flags: usize, step: usize) -> [usize; 2] {
    let mut fds = [0i32; 2];
    expect(
        syscall(59, [fds.as_mut_ptr() as usize, flags, 0, 0, 0]),
        0,
        step,
    );
    fds.map(|fd| fd as usize)
}

fn close(fd: usize, step: usize) {
    expect(syscall(57, [fd, 0, 0, 0, 0]), 0, step);
}

fn read(fd: usize, byte: &mut u8) -> isize {
    syscall(63, [fd, byte as *mut u8 as usize, 1, 0, 0])
}

fn write(fd: usize) -> isize {
    syscall(64, [fd, b"x".as_ptr() as usize, 1, 0, 0])
}

fn now_ms() -> i64 {
    let mut time = [0i64; 2];
    expect(syscall(169, [time.as_mut_ptr() as usize, 0, 0, 0, 0]), 0, 1);
    time[0] * 1_000 + time[1] / 1_000
}

static DELIVERED: AtomicBool = AtomicBool::new(false);

extern "C" fn fp_signal_handler(_: usize) {
    DELIVERED.store(true, Ordering::Relaxed);
    // SAFETY: both FP temporaries and the user FP control CSR may be changed
    // in the handler. The kernel must restore the interrupted context.
    unsafe {
        asm!("fmv.d.x f0, zero", "fmv.d.x f31, zero", "fscsr zero",
             out("f0") _, out("f31") _, options(nostack));
    }
}

fn check_signal_fp_state() {
    let action = [fp_signal_handler as *const () as usize, 0, 0];
    expect(syscall(134, [10, action.as_ptr() as usize, 0, 8, 0]), 0, 53);
    let tid = syscall(178, [0; 5]);
    let mut result = tid;
    let mut first: u64;
    let mut last: u64;
    let mut fcsr: usize;
    const FIRST: u64 = 0x3ff8_0000_0000_0000;
    const LAST: u64 = 0xc005_0000_0000_0000;
    // SAFETY: the ecall targets the installed handler on the current thread.
    // All caller-visible register outputs are declared.
    unsafe {
        asm!(
            "fmv.d.x f0, {first_value}", "fmv.d.x f31, {last_value}",
            "fscsr {control}", "ecall",
            "fmv.x.d {first}, f0", "fmv.x.d {last}, f31", "frcsr {fcsr}",
            inlateout("a0") result, in("a1") 10usize, in("a7") 130usize,
            first_value = in(reg) FIRST, last_value = in(reg) LAST, control = in(reg) 0x51usize,
            first = lateout(reg) first, last = lateout(reg) last, fcsr = lateout(reg) fcsr,
            out("f0") _, out("f31") _, options(nostack),
        );
    }
    expect(result, 0, 54);
    if !DELIVERED.load(Ordering::Relaxed) || (first, last, fcsr) != (FIRST, LAST, 0x51) {
        finish(55);
    }
    let marker = b"C RV rt_sigreturn restored f0, f31 and fcsr\n";
    expect(
        syscall(64, [1, marker.as_ptr() as usize, marker.len(), 0, 0]),
        marker.len() as isize,
        56,
    );
}

#[unsafe(no_mangle)]
extern "C" fn _start() -> ! {
    let [reader, writer] = pipe(0o4000, 2);
    let mut byte = 0;
    expect(read(reader, &mut byte), -11, 3);
    let mut pfd = PollFd {
        fd: reader as i32,
        events: 1,
        revents: !0,
    };
    expect(poll(&mut pfd, Some(&mut [0, 0])), 0, 4);
    expect(pfd.revents as isize, 0, 5);
    expect(poll(&mut pfd, Some(&mut [0, 1_000_000_000])), -22, 6);
    let start = now_ms();
    let mut limit = [0, 20_000_000];
    expect(poll(&mut pfd, Some(&mut limit)), 0, 7);
    if limit != [0, 0] {
        finish(49);
    }
    if now_ms() - start < 19 {
        finish(8);
    }
    expect(pfd.revents as isize, 0, 9);
    expect(write(writer), 1, 10);
    close(writer, 11);
    expect(poll(&mut pfd, None), 1, 12);
    expect(pfd.revents as isize, 0x11, 13); // POLLIN and POLLHUP
    expect(read(reader, &mut byte), 1, 14);
    expect(byte as isize, b'x' as isize, 15);
    expect(poll(&mut pfd, None), 1, 16);
    expect(pfd.revents as isize, 0x10, 17);
    expect(read(reader, &mut byte), 0, 18);
    close(reader, 19);

    let [reader, writer] = pipe(0, 20);
    let [ack_read, ack_write] = pipe(0, 21);
    let child = syscall(220, [17, 0, 0, 0, 0]);
    if child < 0 {
        finish(22);
    }
    if child == 0 {
        close(reader, 23);
        close(ack_write, 24);
        let time = [0i64, 30_000_000];
        expect(syscall(101, [time.as_ptr() as usize, 0, 0, 0, 0]), 0, 25);
        expect(write(writer), 1, 26);
        expect(read(ack_read, &mut byte), 1, 27);
        // Leaving writer open tests final close at process exit.
        finish(0);
    }
    close(writer, 28);
    close(ack_read, 29);
    pfd.fd = reader as i32;
    let start = now_ms();
    let mut limit = [2, 0];
    expect(poll(&mut pfd, Some(&mut limit)), 1, 30);
    if !(limit > [0, 0] && limit < [2, 0]) {
        finish(50);
    }
    if !(20..1_500).contains(&(now_ms() - start)) {
        finish(31);
    }
    expect(pfd.revents as isize, 1, 32); // peer still holds the writer
    expect(read(reader, &mut byte), 1, 33);
    expect(write(ack_write), 1, 34);
    expect(poll(&mut pfd, None), 1, 35);
    expect(pfd.revents as isize, 0x10, 36);
    expect(read(reader, &mut byte), 0, 37);
    let mut status = -1i32;
    expect(
        syscall(
            260,
            [child as usize, &mut status as *mut i32 as usize, 0, 0, 0],
        ),
        child,
        38,
    );
    expect(status as isize, 0, 39);
    close(ack_write, 40);
    close(reader, 41);
    // Keep SIGPIPE pending so this process can observe EPIPE repeatedly
    // while checking the pipe slots can be reused.
    let sigpipe_mask = 1u64 << (13 - 1);
    expect(
        syscall(135, [0, &sigpipe_mask as *const u64 as usize, 0, 8, 0]),
        0,
        48,
    );
    for _ in 0..9 {
        let [reader, writer] = pipe(0, 42);
        close(reader, 43);
        expect(write(writer), -32, 44);
        close(writer, 45);
    }
    let mut pending = 0u64;
    expect(
        syscall(136, [&mut pending as *mut u64 as usize, 8, 0, 0, 0]),
        0,
        51,
    );
    if pending & sigpipe_mask == 0 {
        finish(52);
    }
    check_signal_fp_state();
    let marker = b"C RV pipe verified wake, timeout, and EOF\n";
    expect(
        syscall(64, [1, marker.as_ptr() as usize, marker.len(), 0, 0]),
        marker.len() as isize,
        46,
    );
    finish(0)
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo<'_>) -> ! {
    finish(47)
}
