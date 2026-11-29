// SPDX-License-Identifier: GPL-3.0-only
//! Verify option state, overlapping binds, listening and connected UDP delivery.
#![no_std]
#![no_main]

use core::arch::asm;

fn sys(id: usize, [a, b, c, d, e, f]: [usize; 6]) -> isize {
    let result;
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

fn finish(step: usize) -> ! {
    sys(93, [step, 0, 0, 0, 0, 0]);
    loop {
        core::hint::spin_loop();
    }
}

fn expect(got: isize, want: isize, step: usize) {
    if got != want {
        finish(step);
    }
}

const SOCK_STREAM: usize = 1;
const SOCK_DGRAM: usize = 2;
const SOL_SOCKET: usize = 1;
const REUSE: usize = 2;
const TCP: usize = 6;
const NODELAY: usize = 1;

fn socket(kind: usize) -> usize {
    let fd = sys(198, [2, kind, 0, 0, 0, 0]);
    if fd < 0 {
        finish(1)
    }
    fd as usize
}

fn set(fd: usize, level: usize, opt: usize, value: i32) -> isize {
    sys(208, [fd, level, opt, (&raw const value) as usize, 4, 0])
}

fn get(fd: usize, level: usize, opt: usize) -> isize {
    let mut value = -1i32;
    let mut len = 4u32;
    let rc = sys(
        209,
        [
            fd,
            level,
            opt,
            (&raw mut value) as usize,
            (&raw mut len) as usize,
            0,
        ],
    );
    if rc < 0 {
        return rc;
    }
    expect(len as isize, 4, 2);
    value as isize
}

fn addr(port: u16) -> [u8; 16] {
    let mut a = [0; 16];
    a[..2].copy_from_slice(&2u16.to_ne_bytes());
    a[2..4].copy_from_slice(&port.to_be_bytes());
    a[4..8].copy_from_slice(&[127, 0, 0, 1]);
    a
}

fn addr_call(call: usize, fd: usize, port: u16) -> isize {
    let a = addr(port);
    sys(call, [fd, a.as_ptr() as usize, a.len(), 0, 0, 0])
}

fn close(fd: usize) {
    expect(sys(57, [fd, 0, 0, 0, 0, 0]), 0, 3);
}

fn tcp_options() {
    let a = socket(SOCK_STREAM);
    let b = socket(SOCK_STREAM);
    expect(get(a, SOL_SOCKET, REUSE), 0, 4);
    expect(set(a, SOL_SOCKET, REUSE, 1), 0, 5);
    expect(get(a, SOL_SOCKET, REUSE), 1, 6);
    expect(addr_call(200, a, 23230), 0, 7);
    expect(addr_call(200, b, 23230), -98, 8);
    expect(set(b, SOL_SOCKET, REUSE, 1), 0, 9);
    expect(addr_call(200, b, 23230), 0, 10);
    expect(sys(201, [a, 4, 0, 0, 0, 0]), 0, 11);
    expect(sys(201, [b, 4, 0, 0, 0, 0]), -98, 12);
    expect(sys(208, [a, SOL_SOCKET, REUSE, 0, 3, 0]), -22, 13);
    expect(sys(208, [a, SOL_SOCKET, REUSE, 0, 4, 0]), -14, 14);
    expect(set(a, SOL_SOCKET, 123456, 1), -92, 15);
    expect(get(a, TCP, NODELAY), 0, 16);
    expect(set(a, TCP, NODELAY, 1), 0, 17);
    close(b);
    let client = socket(SOCK_STREAM);
    expect(addr_call(203, client, 23230), 0, 18);
    let incoming = sys(202, [a, 0, 0, 0, 0, 0]);
    if incoming < 0 {
        finish(19)
    }
    let accepted = incoming as usize;
    expect(get(accepted, TCP, NODELAY), 1, 20);
    expect(get(accepted, SOL_SOCKET, REUSE), 1, 21);
    expect(set(accepted, TCP, NODELAY, 0), 0, 22);
    expect(get(a, TCP, NODELAY), 1, 23);
    if get(accepted, SOL_SOCKET, 7) <= 0 || get(accepted, SOL_SOCKET, 8) <= 0 {
        finish(24)
    }
    close(client);
    close(accepted);
    close(a);
}

// The connected receiver and wildcard peer receiver share one local port.
// Queue both packets, then read in the opposite order. MSG_DONTWAIT detects
// lost peer demultiplexing without letting the probe hang.
fn udp_peer_routing() {
    let a = socket(SOCK_DGRAM);
    let b = socket(SOCK_DGRAM);
    let c = socket(SOCK_DGRAM);
    let d = socket(SOCK_DGRAM);
    expect(set(a, SOL_SOCKET, REUSE, 1), 0, 25);
    expect(set(b, SOL_SOCKET, REUSE, 1), 0, 26);
    expect(addr_call(200, a, 23231), 0, 27);
    expect(addr_call(200, b, 23231), 0, 28);
    expect(addr_call(200, c, 23232), 0, 29);
    expect(addr_call(200, d, 23233), 0, 30);
    expect(addr_call(203, a, 23232), 0, 31);
    expect(addr_call(203, c, 23231), 0, 32);
    expect(addr_call(203, d, 23231), 0, 33);
    expect(sys(64, [c, b"C".as_ptr() as usize, 1, 0, 0, 0]), 1, 34);
    expect(sys(64, [d, b"D".as_ptr() as usize, 1, 0, 0, 0]), 1, 35);
    let mut buf = 0u8;
    for (fd, tag) in [(b, b'D'), (a, b'C')] {
        expect(
            sys(207, [fd, (&raw mut buf) as usize, 1, 0x40, 0, 0]),
            1,
            36,
        );
        expect(buf as isize, tag as isize, 37);
    }
    for fd in [a, b, c, d] {
        close(fd);
    }
}

#[unsafe(no_mangle)]
extern "C" fn _start() -> ! {
    tcp_options();
    udp_peer_routing();
    let pass = b"Socket options, bind conflicts and UDP peer selection verified\n";
    expect(
        sys(64, [1, pass.as_ptr() as usize, pass.len(), 0, 0, 0]),
        pass.len() as isize,
        38,
    );
    finish(0)
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo<'_>) -> ! {
    finish(99)
}
