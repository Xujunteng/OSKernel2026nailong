// SPDX-License-Identifier: GPL-3.0-only
//! Run the same socketpair ABI and blocking probe in both Linux guest profiles.
#![no_std]
#![no_main]

use core::arch::asm;

const NONBLOCK: usize = 0o4000;
const CLOEXEC: usize = 0o2000000;

fn sys(id: usize, [a, b, c, d, e, f]: [usize; 6]) -> isize {
    let result;
    // SAFETY: arguments are passed through the target's Linux syscall ABI.
    unsafe {
        #[cfg(target_arch = "riscv64")]
        asm!("ecall", in("a7") id, inlateout("a0") a => result,
            in("a1") b, in("a2") c, in("a3") d, in("a4") e, in("a5") f, options(nostack));
        #[cfg(target_arch = "loongarch64")]
        asm!("syscall 0", in("$a7") id, inlateout("$a0") a => result,
            in("$a1") b, in("$a2") c, in("$a3") d, in("$a4") e, in("$a5") f, options(nostack));
    }
    result
}

fn finish(code: usize) -> ! {
    sys(93, [code, 0, 0, 0, 0, 0]);
    loop {
        core::hint::spin_loop();
    }
}

fn expect(actual: isize, wanted: isize, step: usize) {
    if actual != wanted {
        finish(step);
    }
}

fn close(fd: usize, step: usize) {
    expect(sys(57, [fd, 0, 0, 0, 0, 0]), 0, step);
}

fn pair(flags: usize, step: usize) -> [usize; 2] {
    let mut fds = [-1i32; 2];
    expect(
        sys(199, [1, 1 | flags, 0, fds.as_mut_ptr() as usize, 0, 0]),
        0,
        step,
    );
    fds.map(|fd| fd as usize)
}

fn write(fd: usize, data: &[u8], step: usize) {
    expect(
        sys(64, [fd, data.as_ptr() as usize, data.len(), 0, 0, 0]),
        data.len() as isize,
        step,
    );
}

fn read(fd: usize, data: &mut [u8]) -> isize {
    sys(63, [fd, data.as_mut_ptr() as usize, data.len(), 0, 0, 0])
}

fn poll(fd: usize, events: u16, block: bool, count: isize, step: usize) -> u16 {
    let mut pollfd = [fd as u32, u32::from(events)];
    let mut timeout = [0i64; 2];
    let time = if block {
        0
    } else {
        timeout.as_mut_ptr() as usize
    };
    expect(
        sys(73, [pollfd.as_mut_ptr() as usize, 1, time, 0, 0, 0]),
        count,
        step,
    );
    (pollfd[1] >> 16) as u16
}

fn sleep() {
    let time = [0i64, 10_000_000];
    expect(sys(101, [time.as_ptr() as usize, 0, 0, 0, 0, 0]), 0, 1);
}

fn blocking() {
    let [parent, peer] = pair(0, 2);
    let pid = sys(220, [17, 0, 0, 0, 0, 0]);
    if pid < 0 {
        finish(3);
    }
    let mut data = [0; 2];
    if pid == 0 {
        close(parent, 4);
        sleep();
        write(peer, b"ab", 5);
        expect(read(peer, &mut data), 2, 6);
        if &data != b"cd" {
            finish(7);
        }
        sleep();
        write(peer, b"ef", 8);
        close(peer, 9);
        finish(0);
    }
    close(peer, 10);
    expect(poll(parent, 1, true, 1, 11) as isize, 1, 12);
    expect(read(parent, &mut data), 2, 13);
    if &data != b"ab" {
        finish(14);
    }
    write(parent, b"cd", 15);
    expect(read(parent, &mut data), 2, 16);
    if &data != b"ef" {
        finish(17);
    }
    expect(read(parent, &mut data), 0, 18);
    let mut status = -1i32;
    expect(
        sys(
            260,
            [pid as usize, &mut status as *mut i32 as usize, 0, 0, 0, 0],
        ),
        pid,
        19,
    );
    expect(status as isize, 0, 20);
    expect(poll(parent, 0x2001, false, 1, 21) as isize, 0x2011, 22);
    expect(
        sys(206, [parent, data.as_ptr() as usize, 1, 0x4000, 0, 0]),
        -32,
        23,
    );
    close(parent, 24);
}

fn nonblocking() {
    expect(sys(199, [1, 1, 0, 0, 0, 0]), -14, 25);
    let [a, b] = pair(NONBLOCK | CLOEXEC, 26);
    expect(a as isize, 3, 27);
    expect(sys(25, [a, 1, 0, 0, 0, 0]), 1, 28);
    expect(sys(25, [a, 3, 0, 0, 0, 0]), (2 | NONBLOCK) as isize, 29);
    let dup = sys(23, [b, 0, 0, 0, 0, 0]);
    if dup < 0 {
        finish(30);
    }
    close(b, 31);
    let b = dup as usize;
    let mut data = [0; 2];
    expect(read(a, &mut data), -11, 32);
    expect(poll(a, 5, false, 1, 33) as isize, 4, 34);
    let input = [[b"x".as_ptr() as usize, 1], [b"y".as_ptr() as usize, 1]];
    expect(sys(66, [b, input.as_ptr() as usize, 2, 0, 0, 0]), 2, 35);
    expect(sys(207, [a, data.as_mut_ptr() as usize, 2, 2, 0, 0]), 2, 36);
    if &data != b"xy" {
        finish(37);
    }
    expect(read(a, &mut data), 2, 38);
    expect(sys(210, [b, 1, 0, 0, 0, 0]), 0, 39);
    expect(poll(a, 0x2001, false, 1, 40) as isize, 0x2001, 41);
    expect(read(a, &mut data), 0, 42);
    write(a, b"ok", 43);
    expect(read(b, &mut data), 2, 44);
    if &data != b"ok" {
        finish(45);
    }
    close(a, 46);
    close(b, 47);
}

fn socket_error(fd: usize, wanted: i32, step: usize) {
    let mut option = -1i32;
    let mut len = 4u32;
    expect(
        sys(209, [fd, 1, 4, &mut option as *mut i32 as usize, &mut len as *mut u32 as usize, 0]),
        0,
        step,
    );
    if option != wanted || len != 4 {
        finish(step);
    }
}

fn abnormal_close() {
    let [a, b] = pair(NONBLOCK, 60);
    let dup = sys(23, [b, 0, 0, 0, 0, 0]);
    if dup < 0 {
        finish(61);
    }
    let mut data = [0; 2];
    write(a, b"x", 62);
    close(b, 63);
    expect(read(a, &mut data), -11, 64);
    expect(poll(a, 0, false, 0, 65) as isize, 0, 66);

    let b = dup as usize;
    write(b, b"y", 67);
    expect(sys(210, [b, 1, 0, 0, 0, 0]), 0, 68);
    socket_error(a, 0, 69);
    close(b, 70);
    expect(poll(a, 0, false, 1, 71) as isize, 0x18, 72);
    expect(read(a, &mut data), 1, 73);
    expect(data[0] as isize, b'y' as isize, 74);
    expect(read(a, &mut data), -104, 75);
    expect(poll(a, 0, false, 1, 76) as isize, 0x10, 77);
    expect(read(a, &mut data), 0, 78);
    socket_error(a, 0, 79);
    close(a, 80);

    let [a, b] = pair(0, 81);
    write(a, b"x", 82);
    close(b, 83);
    let recv = [a, data.as_mut_ptr() as usize, data.len(), 2, 0, 0];
    expect(sys(207, recv), -104, 84);
    expect(sys(207, recv), 0, 85);
    close(a, 86);

    let [a, b] = pair(0, 87);
    write(a, b"x", 88);
    close(b, 89);
    socket_error(a, 104, 90);
    socket_error(a, 0, 91);
    expect(read(a, &mut data), 0, 92);
    close(a, 93);

    let [a, b] = pair(0, 94);
    write(a, b"x", 95);
    close(b, 96);
    close(a, 97); // Leave the reset unconsumed and reuse both channels.
    let [a, b] = pair(NONBLOCK, 98);
    socket_error(a, 0, 99);
    socket_error(b, 0, 100);
    expect(read(a, &mut data), -11, 101);
    expect(poll(a, 0, false, 0, 102) as isize, 0, 103);
    close(a, 104);
    close(b, 105);
}

fn stat_socket(fd: usize, buf: &mut [u8; 128], step: usize) -> u64 {
    expect(sys(80, [fd, buf.as_mut_ptr() as usize, 0, 0, 0, 0]), 0, step);
    let mode = u32::from_ne_bytes(buf[16..20].try_into().unwrap());
    let links = u32::from_ne_bytes(buf[20..24].try_into().unwrap());
    expect((mode & 0o170000) as isize, 0o140000, step);
    expect(links as isize, 1, step);
    u64::from_ne_bytes(buf[8..16].try_into().unwrap())
}

fn metadata() {
    let [a, b] = pair(0, 106);
    let mut buf = [0; 128];
    let inode = stat_socket(a, &mut buf, 107);
    if inode == 0 || stat_socket(b, &mut buf, 108) == inode {
        finish(109);
    }
    let dup = sys(23, [a, 0, 0, 0, 0, 0]);
    if dup < 0 {
        finish(110);
    }
    close(a, 111);
    expect(sys(80, [a, buf.as_mut_ptr() as usize, 0, 0, 0, 0]), -9, 112);
    let dup = dup as usize;
    if stat_socket(dup, &mut buf, 113) != inode {
        finish(114);
    }
    expect(sys(80, [dup, usize::MAX, 0, 0, 0, 0]), -14, 115);
    close(dup, 116);
    close(b, 117);
}

fn capacity() {
    let pipes = core::array::from_fn::<_, 96, _>(|_| {
        let mut fds = [-1i32; 2];
        expect(sys(59, [fds.as_mut_ptr() as usize, 0, 0, 0, 0, 0]), 0, 55);
        fds.map(|fd| fd as usize)
    });
    for [reader, writer] in pipes {
        close(reader, 56);
        close(writer, 57);
    }
    for _ in 0..2 {
        let pairs = core::array::from_fn::<_, 126, _>(|_| pair(0, 48));
        let mut unchanged = [-1i32, -2];
        expect(
            sys(199, [1, 1, 0, unchanged.as_mut_ptr() as usize, 0, 0]),
            -24,
            49,
        );
        if unchanged != [-1, -2] {
            finish(50);
        }
        for [a, b] in pairs {
            close(a, 51);
            close(b, 52);
        }
    }
}

#[unsafe(no_mangle)]
extern "C" fn _start() -> ! {
    blocking();
    nonblocking();
    abnormal_close();
    metadata();
    capacity();
    write(
        1,
        b"C Unix socketpair verified I/O, readiness and capacity\n",
        53,
    );
    finish(0)
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo<'_>) -> ! {
    finish(54)
}
