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
const SNDBUF: usize = 7;
const RCVBUF: usize = 8;
const OOBINLINE: usize = 10;
const UDP: usize = 17;
const TCP: usize = 6;
const NODELAY: usize = 1;
const MAXSEG: usize = 2;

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

fn privileged_bind() {
    const BIND: u32 = 1 << 10;
    let header = [0x20080522u32, 0];
    let mut caps = [0u32; 6];
    let args = [
        header.as_ptr() as usize,
        caps.as_mut_ptr() as usize,
        0,
        0,
        0,
        0,
    ];
    expect(sys(90, args), 0, 170);
    expect((caps[0] & BIND) as isize, BIND as isize, 171);
    for kind in [SOCK_STREAM, SOCK_DGRAM] {
        let fd = socket(kind);
        // Being uid 0 alone must not override a dropped effective bit.
        caps[0] &= !BIND;
        expect(sys(91, args), 0, 172);
        expect(addr_call(200, fd, 1023), -13, 173);
        let auto = socket(kind);
        expect(addr_call(200, auto, 0), 0, 174);
        close(auto);
        let high = socket(kind);
        expect(addr_call(200, high, 1024), 0, 175);
        close(high);
        caps[0] |= BIND;
        expect(sys(91, args), 0, 176);
        expect(addr_call(200, fd, 1023), 0, 177);
        close(fd);
    }
}

fn buffer_limits() {
    for kind in [SOCK_STREAM, SOCK_DGRAM] {
        let fd = socket(kind);
        let limit = if kind == SOCK_STREAM { 32768 } else { 65507 };
        let initial = get(fd, SOL_SOCKET, RCVBUF);
        expect(sys(208, [fd, SOL_SOCKET, SNDBUF, 0, 3, 0]), -22, 39);
        expect(sys(208, [fd, SOL_SOCKET, RCVBUF, 0, 4, 0]), -14, 40);
        expect(set(fd, SOL_SOCKET, SNDBUF, i32::MAX), 0, 41);
        expect(get(fd, SOL_SOCKET, SNDBUF), limit, 42);
        expect(get(fd, SOL_SOCKET, RCVBUF), initial, 43);
        expect(set(fd, SOL_SOCKET, RCVBUF, 0), 0, 44);
        expect(get(fd, SOL_SOCKET, RCVBUF), 2304, 45);
        expect(set(fd, SOL_SOCKET, SNDBUF, 0), 0, 46);
        expect(get(fd, SOL_SOCKET, SNDBUF), 4608, 47);
        close(fd);
    }
}

fn option_arguments() {
    let fd = socket(SOCK_STREAM);
    let read = |value, len| sys(209, [fd, SOL_SOCKET, OOBINLINE, value, len, 0]);
    let mut bytes = [0x55u8; 4];
    let ptr = bytes.as_mut_ptr() as usize;
    let mut len = 4i32;
    let size = (&raw mut len) as usize;

    expect(get(fd, SOL_SOCKET, OOBINLINE), 0, 180);
    expect(read(0, size), -14, 181);
    expect(read(ptr, 0), -14, 182);
    len = -1;
    expect(read(ptr, size), -22, 183);
    expect(len as isize, -1, 205);
    len = 0;
    expect(read(0, size), 0, 184);
    expect(len as isize, 0, 185);

    let alias = sys(23, [fd, 0, 0, 0, 0, 0]);
    if alias < 0 {
        finish(186)
    }
    expect(set(alias as usize, SOL_SOCKET, OOBINLINE, -7), 0, 187);
    close(alias as usize);
    expect(sys(208, [fd, SOL_SOCKET, OOBINLINE, 0, 4, 0]), -14, 188);
    expect(sys(208, [fd, SOL_SOCKET, OOBINLINE, 0, 0, 0]), -22, 189);
    expect(get(fd, SOL_SOCKET, OOBINLINE), 1, 190);
    len = 1;
    expect(read(ptr, size), 0, 191);
    if len != 1 || bytes != [1, 0x55, 0x55, 0x55] {
        finish(192)
    }

    // Protocol dispatch precedes getsockopt's length load. A negative
    // setsockopt length is rejected even before protocol dispatch.
    expect(sys(209, [fd, UDP, OOBINLINE, 0, 0, 0]), -95, 206);
    expect(sys(209, [fd, TCP, usize::MAX, 0, 0, 0]), -14, 207);
    expect(sys(208, [fd, UDP, OOBINLINE, 0, usize::MAX, 0]), -22, 208);
    for level in [UDP, 500] {
        expect(get(fd, level, OOBINLINE), -95, 193);
        expect(set(fd, level, OOBINLINE, 1), -92, 194);
    }
    for level in [0, SOL_SOCKET, TCP] {
        expect(get(fd, level, usize::MAX), -92, 195);
        expect(set(fd, level, usize::MAX, 1), -92, 196);
    }
    close(fd);
    let udp = socket(SOCK_DGRAM);
    expect(get(udp, TCP, NODELAY), -95, 197);
    expect(get(udp, UDP, usize::MAX), -92, 198);
    expect(get(udp, SOL_SOCKET, OOBINLINE), 0, 199);
    close(udp);
}

// Refusal completes a blocking connect immediately. The asynchronous
// path reports its pending error exactly once through SO_ERROR.
fn tcp_handshake() {
    const NONBLOCK: usize = 0x800;
    const ERROR: usize = 4;
    let tx = socket(SOCK_STREAM);
    expect(addr_call(203, tx, 23355), -111, 247);
    expect(get(tx, SOL_SOCKET, ERROR), 0, 248);
    close(tx);
    let async_tx = socket(SOCK_STREAM | NONBLOCK);
    expect(addr_call(203, async_tx, 23355), -115, 249);
    expect(get(async_tx, SOL_SOCKET, ERROR), 111, 250);
    expect(get(async_tx, SOL_SOCKET, ERROR), 0, 251);
    close(async_tx);

    let server = socket(SOCK_STREAM);
    expect(addr_call(200, server, 23355), 0, 252);
    expect(sys(201, [server, 1, 0, 0, 0, 0]), 0, 253);
    let tx = socket(SOCK_STREAM | NONBLOCK);
    expect(addr_call(203, tx, 23355), -115, 254);
    let rx = sys(202, [server, 0, 0, 0, 0, 0]);
    if rx < 0 {
        finish(255)
    }
    expect(get(tx, SOL_SOCKET, ERROR), 0, 249);
    expect(addr_call(203, tx, 23355), -106, 250);
    close(tx);
    close(rx as usize);
    close(server);
}

// A single contiguous write may span several acknowledged segments.
// Drain exactly the prefix accepted. An inaccessible suffix may not
// undo that prefix or leave stale bytes in the user's receive buffer.
fn tcp_long_write() {
    const CHUNK: usize = 128 * 1024;
    let server = socket(SOCK_STREAM);
    expect(addr_call(200, server, 23356), 0, 250);
    expect(sys(201, [server, 1, 0, 0, 0, 0]), 0, 251);
    let tx = socket(SOCK_STREAM);
    expect(addr_call(203, tx, 23356), 0, 252);
    let peer = sys(202, [server, 0, 0, 0, 0, 0]);
    if peer < 0 {
        finish(253)
    }
    let rx = peer as usize;
    let map = sys(222, [0, 2 * CHUNK, 3, 0x22, usize::MAX, 0]);
    if map < 0 {
        finish(254)
    }
    // SAFETY: exclusive writable anonymous mapping of these two buffers.
    let area = unsafe { core::slice::from_raw_parts_mut(map as *mut u8, 2 * CHUNK) };
    let (src, dst) = area.split_at_mut(CHUNK);
    for (i, b) in src.iter_mut().enumerate() {
        *b = (i ^ (i >> 8) ^ (i >> 16)) as u8;
    }
    let first = get(tx, SOL_SOCKET, SNDBUF) as usize;
    let p = src.as_mut_ptr() as usize;
    let q = dst.as_mut_ptr() as usize;
    if first == 0 || first >= CHUNK {
        finish(255)
    }
    for fault in [false, true, false] {
        dst.fill(0xbd);
        if fault {
            expect(sys(226, [p + first, CHUNK - first, 0, 0, 0, 0]), 0, 251);
        }
        let n = sys(206, [tx, p, CHUNK, 0x40, 0, 0]);
        if fault {
            expect(sys(226, [p + first, CHUNK - first, 3, 0, 0, 0]), 0, 252);
            expect(n, first as isize, 253);
        }
        if n <= 0 || n as usize > CHUNK || (!fault && n as usize <= first) {
            finish(254)
        }
        let n = n as usize;
        let mut got = 0;
        while got < n {
            let rc = sys(207, [rx, q + got, n - got, 0x40, 0, 0]);
            if rc <= 0 || rc as usize > n - got {
                finish(255)
            }
            got += rc as usize;
        }
        if dst[..n] != src[..n] || dst[n..].iter().any(|&x| x != 0xbd) {
            finish(249)
        }
        expect(sys(207, [rx, q, 1, 0x40, 0, 0]), -11, 250);
    }
    expect(sys(215, [p, 2 * CHUNK, 0, 0, 0, 0]), 0, 251);
    close(tx);
    close(rx);
    close(server);
}

// Releasing large rings must preserve the bounded local TIME_WAIT history.
fn time_wait_ports() {
    let listener = socket(SOCK_STREAM);
    expect(addr_call(200, listener, 23800), 0, 200);
    expect(sys(201, [listener, 2, 0, 0, 0, 0]), 0, 201);
    for p in 23801..=23864 {
        let tx = socket(SOCK_STREAM);
        // Include fixed rings that together exceed the detached byte
        // budget, as well as automatically sized loopback pairs.
        if p <= 23812 {
            expect(set(tx, SOL_SOCKET, SNDBUF, 32768), 0, 206);
            expect(set(tx, SOL_SOCKET, RCVBUF, 32768), 0, 207);
        }
        expect(addr_call(200, tx, p), 0, 202);
        expect(addr_call(203, tx, 23800), 0, 203);
        let peer = sys(202, [listener, 0, 0, 0, 0, 0]);
        if peer < 0 {
            finish(204)
        }
        close(tx);
        close(peer as usize);
    }
    close(listener);
    for p in 23801..=23864 {
        let tx = socket(SOCK_STREAM);
        expect(addr_call(200, tx, p), -98, 205);
        close(tx);
    }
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
    expect(set(a, SOL_SOCKET, SNDBUF, 6000), 0, 48);
    expect(set(a, SOL_SOCKET, RCVBUF, 16000), 0, 49);
    expect(sys(201, [a, 4, 0, 0, 0, 0]), 0, 11);
    expect(sys(201, [b, 4, 0, 0, 0, 0]), -98, 12);
    expect(sys(208, [a, SOL_SOCKET, REUSE, 0, 3, 0]), -22, 13);
    expect(sys(208, [a, SOL_SOCKET, REUSE, 0, 4, 0]), -14, 14);
    expect(set(a, SOL_SOCKET, 123456, 1), -92, 15);
    expect(get(a, TCP, NODELAY), 0, 16);
    expect(get(a, TCP, MAXSEG), -92, 243);
    expect(set(a, TCP, MAXSEG, 1000), -92, 244);
    expect(set(a, TCP, NODELAY, 1), 0, 17);
    expect(set(a, SOL_SOCKET, OOBINLINE, 1), 0, 200);
    close(b);
    let client = socket(SOCK_STREAM);
    expect(addr_call(203, client, 23230), 0, 18);
    let incoming = sys(202, [a, 0, 0, 0, 0, 0]);
    if incoming < 0 {
        finish(19)
    }
    let accepted = incoming as usize;
    expect(get(accepted, SOL_SOCKET, OOBINLINE), 1, 201);
    expect(set(accepted, SOL_SOCKET, OOBINLINE, 0), 0, 202);
    expect(get(accepted, SOL_SOCKET, OOBINLINE), 0, 203);
    expect(get(a, SOL_SOCKET, OOBINLINE), 1, 204);
    expect(get(accepted, TCP, NODELAY), 1, 20);
    // With no IP options, both SYNs advertise the loopback MTU minus 40.
    expect(get(client, TCP, MAXSEG), 65535 - 40, 245);
    expect(get(accepted, TCP, MAXSEG), 65535 - 40, 246);
    expect(get(accepted, SOL_SOCKET, REUSE), 1, 21);
    expect(set(accepted, TCP, NODELAY, 0), 0, 22);
    expect(get(a, TCP, NODELAY), 1, 23);
    expect(get(accepted, SOL_SOCKET, SNDBUF), 12000, 24);
    expect(get(accepted, SOL_SOCKET, RCVBUF), 32000, 50);
    expect(get(client, SOL_SOCKET, SNDBUF), 8192, 51);
    // A single write fills the accepted TX ring before the next poll.
    static PAYLOAD: [u8; 13000] = [42; 13000];
    expect(
        sys(
            64,
            [accepted, PAYLOAD.as_ptr() as usize, PAYLOAD.len(), 0, 0, 0],
        ),
        12000,
        52,
    );
    expect(set(accepted, SOL_SOCKET, SNDBUF, 6000), 0, 53);
    expect(set(accepted, SOL_SOCKET, SNDBUF, 3000), -16, 54);
    let mut byte = 0u8;
    expect(
        sys(207, [client, (&raw mut byte) as usize, 1, 0x40, 0, 0]),
        1,
        55,
    );
    expect(byte as isize, 42, 56);
    close(client);
    close(accepted);
    close(a);
}

// Cross the end of a non-default ring in the second iovec, then retry
// the suffix. A short read must leave the rest of the destination intact.
fn tcp_vectored() {
    let listener = socket(SOCK_STREAM);
    let tx = socket(SOCK_STREAM);
    expect(set(listener, SOL_SOCKET, RCVBUF, 2500), 0, 100);
    expect(set(tx, SOL_SOCKET, SNDBUF, 2500), 0, 101);
    expect(addr_call(200, listener, 23236), 0, 102);
    expect(sys(201, [listener, 1, 0, 0, 0, 0]), 0, 103);
    expect(addr_call(203, tx, 23236), 0, 104);
    let incoming = sys(202, [listener, 0, 0, 0, 0, 0]);
    if incoming < 0 {
        finish(105)
    }
    let rx = incoming as usize;
    static HEAD: [u8; 3000] = [0x55; 3000];
    static TAIL: [u8; 3000] = [0xaa; 3000];
    let src = [HEAD.as_ptr() as usize, 3000, TAIL.as_ptr() as usize, 3000];
    expect(sys(66, [tx, src.as_ptr() as usize, 2, 0, 0, 0]), 5000, 106);
    let mut out = [0xccu8; 6000];
    let base = out.as_mut_ptr() as usize;
    let dst = [base, 2500, base + 2500, 3500];
    expect(sys(65, [rx, dst.as_ptr() as usize, 2, 0, 0, 0]), 5000, 107);
    if out[..3000] != HEAD || out[3000..5000] != TAIL[..2000] || out[5000..] != [0xcc; 1000] {
        finish(108)
    }
    expect(sys(64, [tx, src[2] + 2000, 1000, 0, 0, 0]), 1000, 109);
    expect(sys(63, [rx, base + 5000, 1000, 0, 0, 0]), 1000, 110);
    if out[3000..] != TAIL {
        finish(111)
    }

    // The next full write and read both straddle the end of the ring.
    // A fault commits no bytes. PEEK and TRUNC have independent effects.
    expect(sys(206, [tx, usize::MAX, 5000, 0x40, 0, 0]), -14, 170);
    expect(sys(207, [rx, base, 1, 0x40, 0, 0]), -11, 171);
    expect(sys(66, [tx, src.as_ptr() as usize, 2, 0, 0, 0]), 5000, 172);
    expect(sys(207, [rx, usize::MAX, 5000, 0x40, 0, 0]), -14, 173);
    out.fill(0xcc);
    expect(sys(207, [rx, base, 5000, 0x42, 0, 0]), 5000, 174);
    if out[..3000] != HEAD || out[3000..5000] != TAIL[..2000] || out[5000..] != [0xcc; 1000] {
        finish(175)
    }
    out.fill(0xcc);
    expect(sys(207, [rx, base, 1000, 0x60, 0, 0]), 1000, 176);
    if out[..1000] != [0xcc; 1000] {
        finish(177)
    }
    expect(sys(63, [rx, base, 5000, 0, 0, 0]), 4000, 178);
    if out[..2000] != HEAD[..2000] || out[2000..4000] != TAIL[..2000] || out[4000] != 0xcc {
        finish(179)
    }
    expect(sys(207, [rx, base, 1, 0x40, 0, 0]), -11, 180);
    // The wrap lies in the last slice. Skip an empty invalid vector
    // without overwriting either the gap or the unused suffix.
    expect(sys(66, [tx, src.as_ptr() as usize, 2, 0, 0, 0]), 5000, 181);
    out.fill(0xcc);
    let split = [base, 3000, usize::MAX, 0, base + 3011, 2000];
    expect(
        sys(65, [rx, split.as_ptr() as usize, 3, 0, 0, 0]),
        5000,
        182,
    );
    if out[..3000] != HEAD
        || out[3000..3011] != [0xcc; 11]
        || out[3011..5011] != TAIL[..2000]
        || out[5011..] != [0xcc; 989]
    {
        finish(183)
    }
    close(tx);
    close(rx);
    close(listener);
}

// Mix data sent before and after accept. Force a wrap in the middle
// of a non-empty iovec. A later close and fd reuse must not change it.
fn tcp_transition() {
    let listener = socket(SOCK_STREAM);
    let tx = socket(SOCK_STREAM);
    expect(set(listener, SOL_SOCKET, RCVBUF, 2500), 0, 201);
    expect(set(tx, SOL_SOCKET, SNDBUF, 2500), 0, 202);
    expect(addr_call(200, listener, 23327), 0, 203);
    expect(sys(201, [listener, 1, 0, 0, 0, 0]), 0, 204);
    expect(addr_call(203, tx, 23327), 0, 205);
    let before = b"before".as_ptr() as usize;
    let after = b"after".as_ptr() as usize;
    expect(sys(64, [tx, before, 6, 0, 0, 0]), 6, 206);
    let rx = sys(202, [listener, 0, 0, 0, 0, 0]) as usize;
    if rx >= 64 {
        finish(207);
    }
    let mut buf = [0u8; 5000];
    let out = buf.as_mut_ptr() as usize;
    expect(sys(64, [tx, after, 5, 0, 0, 0]), 5, 208);
    expect(sys(63, [rx, out, 11, 0, 0, 0]), 11, 209);
    if &buf[..11] != b"beforeafter" {
        finish(210);
    }
    static A: [u8; 5000] = [0x23; 5000];
    static B: [u8; 3000] = [0x57; 3000];
    let a = A.as_ptr() as usize;
    let b = B.as_ptr() as usize;
    expect(sys(64, [tx, a, 5000, 0, 0, 0]), 5000, 211);
    expect(sys(63, [rx, out, 3000, 0, 0, 0]), 3000, 212);
    expect(sys(64, [tx, b, 3000, 0, 0, 0]), 3000, 213);
    let src = [a, 1000, usize::MAX, 0, b, 3000];
    expect(sys(66, [tx, src.as_ptr() as usize, 3, 0, 0, 0]), 4000, 214);
    expect(sys(63, [rx, out, 5000, 0, 0, 0]), 5000, 215);
    if buf[..2000] != A[..2000] || buf[2000..] != B {
        finish(216);
    }
    expect(sys(210, [tx, 1, 0, 0, 0, 0]), 0, 217);
    expect(sys(64, [rx, before, 6, 0, 0, 0]), 6, 218);
    expect(sys(63, [tx, out, 6, 0, 0, 0]), 6, 219);
    close(tx);
    let reused = socket(SOCK_STREAM);
    for flags in [0x42, 0x40] {
        buf.fill(0);
        expect(sys(207, [rx, out, 5000, flags, 0, 0]), 4000, 220);
        if buf[..1000] != A[..1000] || buf[1000..4000] != B || buf[4000] != 0 {
            finish(221);
        }
    }
    expect(sys(63, [rx, out, 1, 0, 0, 0]), 0, 222);
    close(rx);
    // Discarding a full receive queue must also release the writer.
    expect(set(reused, SOL_SOCKET, SNDBUF, 2500), 0, 223);
    expect(addr_call(203, reused, 23327), 0, 224);
    let other = sys(202, [listener, 0, 0, 0, 0, 0]) as usize;
    for _ in 0..2 {
        expect(sys(206, [reused, a, 5000, 0x40, 0, 0]), 5000, 225);
    }
    expect(sys(206, [reused, b, 1, 0x40, 0, 0]), -11, 226);
    expect(sys(210, [other, 0, 0, 0, 0, 0]), 0, 227);
    expect(sys(207, [other, out, 1, 0x40, 0, 0]), 0, 228);
    expect(sys(206, [reused, b, 1, 0x40, 0, 0]), 1, 229);
    for fd in [reused, other, listener] {
        close(fd);
    }
}

// Keep one pair backpressured while a second stream exchanges bytes.
// No write readiness may be inferred solely from activity on another fd.
// 让一对连接先遇到发送背压，再观察另一对连接。这样能区分单条连接
// 的缓冲区耗尽与整个监听端停止收发。
fn tcp_progress() {
    let listener = socket(SOCK_STREAM);
    expect(addr_call(200, listener, 23239), 0, 151);
    expect(sys(201, [listener, 2, 0, 0, 0, 0]), 0, 152);
    let pair = || {
        let tx = socket(SOCK_STREAM);
        expect(addr_call(203, tx, 23239), 0, 153);
        let peer = sys(202, [listener, 0, 0, 0, 0, 0]);
        if peer < 0 {
            finish(154)
        }
        (tx, peer as usize)
    };
    let (tx, rx) = pair();
    let (other_tx, other_rx) = pair();
    let tx_len = get(tx, SOL_SOCKET, SNDBUF);
    let rx_len = get(rx, SOL_SOCKET, RCVBUF);
    if tx_len <= 0 || rx_len <= 0 || tx_len + rx_len > 131072 {
        finish(247)
    }
    let payload = [0x5au8; 2048];
    let ptr = payload.as_ptr() as usize;
    let mut received = [0u8; 2048];
    let out = received.as_mut_ptr() as usize;
    let mut total = 0;
    loop {
        let n = sys(206, [tx, ptr, payload.len(), 0x40, 0, 0]);
        if n == -11 {
            break;
        }
        if n <= 0 || total > 131072 {
            finish(155)
        }
        total += n as usize;
    }
    if total == 0 || total > (rx_len + tx_len) as usize {
        finish(156)
    }
    for tag in 1u8..=32 {
        let byte = (&raw const tag) as usize;
        expect(sys(64, [other_tx, byte, 1, 0, 0, 0]), 1, 157);
        expect(sys(207, [other_rx, usize::MAX, 1, 0x40, 0, 0]), -14, 158);
        expect(sys(207, [other_rx, out, 1, 0x42, 0, 0]), 1, 159);
        expect(received[0] as isize, tag as isize, 160);
        expect(sys(63, [other_rx, out, 1, 0, 0, 0]), 1, 161);
        expect(received[0] as isize, tag as isize, 162);
    }
    let tv = [0usize, 20_000];
    expect(
        sys(208, [other_rx, SOL_SOCKET, 20, tv.as_ptr() as usize, 16, 0]),
        0,
        163,
    );
    expect(sys(63, [other_rx, out, 1, 0, 0, 0]), -11, 164);
    while total > 0 {
        let n = sys(63, [rx, out, total.min(received.len()), 0, 0, 0]);
        if n <= 0 || received[..n as usize] != payload[..n as usize] {
            finish(165)
        }
        total -= n as usize;
    }
    expect(sys(206, [tx, ptr, 1, 0x40, 0, 0]), 1, 166);
    expect(sys(210, [tx, 1, 0, 0, 0, 0]), 0, 167);
    expect(sys(63, [rx, out, 1, 0, 0, 0]), 1, 168);
    expect(sys(63, [rx, out, 1, 0, 0, 0]), 0, 169);
    for fd in [tx, rx, other_tx, other_rx, listener] {
        close(fd)
    }
}

// Wait on a TCP descriptor, then block on its peer's close. The held
// descriptor must not acquire readiness from the other direction.
fn tcp_wait() {
    let listener = socket(SOCK_STREAM);
    let tx = socket(SOCK_STREAM);
    expect(addr_call(200, listener, 23240), 0, 181);
    expect(sys(201, [listener, 1, 0, 0, 0, 0]), 0, 182);
    expect(addr_call(203, tx, 23240), 0, 183);
    let rx = sys(202, [listener, 0, 0, 0, 0, 0]) as usize;
    if rx >= 64 {
        finish(184);
    }
    let child = sys(220, [17, 0, 0, 0, 0, 0]);
    if child < 0 {
        finish(185);
    }
    if child == 0 {
        close(rx);
        let delay = [0u64, 15_000_000];
        expect(sys(101, [delay.as_ptr() as usize, 0, 0, 0, 0, 0]), 0, 186);
        expect(sys(64, [tx, b"ok".as_ptr() as usize, 2, 0, 0, 0]), 2, 187);
        expect(sys(101, [delay.as_ptr() as usize, 0, 0, 0, 0, 0]), 0, 188);
        expect(sys(210, [tx, 1, 0, 0, 0, 0]), 0, 189);
        finish(0);
    }
    close(tx);
    let mut mask = 1usize << rx;
    let mut end = [1u64, 0];
    let read = (&raw mut mask) as usize;
    expect(
        sys(72, [rx + 1, read, 0, 0, end.as_mut_ptr() as usize, 0]),
        1,
        190,
    );
    if mask != 1usize << rx {
        finish(191);
    }
    let mut bytes = [0u8; 2];
    let ptr = bytes.as_mut_ptr() as usize;
    expect(sys(207, [rx, ptr, 2, 0x40, 0, 0]), 2, 192);
    if &bytes != b"ok" {
        finish(193);
    }
    let timeout = [1u64, 0];
    expect(
        sys(208, [rx, SOL_SOCKET, 20, timeout.as_ptr() as usize, 16, 0]),
        0,
        194,
    );
    expect(sys(63, [rx, ptr, 2, 0, 0, 0]), 0, 195);
    let mut status = -1i32;
    expect(
        sys(
            260,
            [child as usize, (&raw mut status) as usize, 0, 0, 0, 0],
        ),
        child,
        196,
    );
    expect(status as isize, 0, 197);
    close(rx);
    close(listener);
}

// Retired loopback connections must leave room for new handshakes, including
// the replacement listen slot. Exercise both directions on each connection.
fn repeated_connect() {
    let listener = socket(SOCK_STREAM);
    expect(set(listener, SOL_SOCKET, SNDBUF, 16000), 0, 76);
    expect(set(listener, SOL_SOCKET, RCVBUF, 16000), 0, 77);
    expect(addr_call(200, listener, 23234), 0, 78);
    expect(sys(201, [listener, 4, 0, 0, 0, 0]), 0, 79);
    for tag in 1u8..=40 {
        let client = socket(SOCK_STREAM);
        expect(set(client, SOL_SOCKET, SNDBUF, 16000), 0, 80);
        expect(set(client, SOL_SOCKET, RCVBUF, 16000), 0, 81);
        expect(addr_call(203, client, 23234), 0, 82);
        let incoming = sys(202, [listener, 0, 0, 0, 0, 0]);
        if incoming < 0 {
            finish(83)
        }
        let child = incoming as usize;
        expect(get(child, SOL_SOCKET, RCVBUF), 32000, 84);
        for (sender, receiver) in [(client, child), (child, client)] {
            let mut byte = 0u8;
            expect(
                sys(64, [sender, (&raw const tag) as usize, 1, 0, 0, 0]),
                1,
                85,
            );
            expect(
                sys(63, [receiver, (&raw mut byte) as usize, 1, 0, 0, 0]),
                1,
                86,
            );
            expect(byte as isize, tag as isize, 87);
        }
        close(client);
        close(child);
    }
    close(listener);
}

// Wildcard listeners reserve slots on both network devices. A larger
// loopback window must not be allocated to every idle backlog entry.
fn tcp_listeners() {
    let mut listeners = [0usize; 28];
    for (i, fd) in listeners.iter_mut().enumerate() {
        *fd = socket(SOCK_STREAM);
        let mut sa = addr(23300 + i as u16);
        sa[4..8].fill(0);
        expect(sys(200, [*fd, sa.as_ptr() as usize, 16, 0, 0, 0]), 0, 231);
        expect(sys(201, [*fd, 8, 0, 0, 0, 0]), 0, 232);
    }
    let mut pairs = [(0usize, 0usize); 2];
    for (tx, rx) in &mut pairs {
        *tx = socket(SOCK_STREAM);
        expect(addr_call(203, *tx, 23300), 0, 231);
        let accepted = sys(202, [listeners[0], 0, 0, 0, 0, 0]);
        if accepted < 0 {
            finish(232)
        }
        *rx = accepted as usize;
        expect(sys(64, [*tx, b"ok".as_ptr() as usize, 2, 0, 0, 0]), 2, 231);
    }
    for (tx, rx) in pairs {
        let mut data = [0; 2];
        expect(
            sys(63, [rx, data.as_mut_ptr() as usize, 2, 0, 0, 0]),
            2,
            232,
        );
        if data != *b"ok" {
            finish(231)
        }
        close(tx);
        close(rx);
    }
    for fd in listeners {
        close(fd);
    }

    // Explicitly request the default capacity. It must stay fixed even
    // when several connections arrive before the first accept.
    let listener = socket(SOCK_STREAM);
    expect(set(listener, SOL_SOCKET, RCVBUF, 4096), 0, 233);
    expect(addr_call(200, listener, 23316), 0, 234);
    expect(sys(201, [listener, 4, 0, 0, 0, 0]), 0, 235);
    let mut clients = [0usize; 4];
    for (i, fd) in clients.iter_mut().enumerate() {
        *fd = socket(SOCK_STREAM);
        expect(set(*fd, SOL_SOCKET, RCVBUF, 4096), 0, 236);
        expect(addr_call(203, *fd, 23316), 0, 237);
        expect(get(*fd, SOL_SOCKET, RCVBUF), 8192, 238);
        let tag = i as u8;
        expect(
            sys(64, [*fd, (&raw const tag) as usize, 1, 0, 0, 0]),
            1,
            239,
        );
    }
    let mut seen = 0usize;
    for _ in 0..4 {
        let fd = sys(202, [listener, 0, 0, 0, 0, 0]);
        if fd < 0 {
            finish(240)
        }
        let fd = fd as usize;
        expect(get(fd, SOL_SOCKET, RCVBUF), 8192, 241);
        let mut byte = 255u8;
        expect(sys(63, [fd, (&raw mut byte) as usize, 1, 0, 0, 0]), 1, 242);
        if byte >= 4 {
            finish(243)
        }
        seen |= 1 << byte;
        close(fd);
    }
    expect(seen as isize, 15, 244);
    for fd in clients {
        close(fd);
    }
    close(listener);
}

// Fill the common socket table twice, including the listener and an idle
// datagram endpoint. Closing the streams must release new admission slots.
fn tcp_capacity() {
    for port in [23241, 23242] {
        let listener = socket(SOCK_STREAM);
        let spare = socket(SOCK_DGRAM);
        expect(addr_call(200, listener, port), 0, 211);
        expect(sys(201, [listener, 8, 0, 0, 0, 0]), 0, 212);
        let mut pairs = [(0usize, 0usize); 15];
        for pair in &mut pairs {
            let tx = socket(SOCK_STREAM);
            expect(addr_call(203, tx, port), 0, 213);
            let rx = sys(202, [listener, 0, 0, 0, 0, 0]);
            if rx < 0 {
                finish(214)
            }
            *pair = (tx, rx as usize);
        }
        expect(sys(198, [2, SOCK_STREAM, 0, 0, 0, 0]), -23, 215);
        for (i, (tx, _)) in pairs.iter().enumerate() {
            let message = [i as u8; 1027];
            expect(
                sys(64, [*tx, message.as_ptr() as usize + 1, 1025, 0, 0, 0]),
                1025,
                216,
            );
        }
        for (i, (tx, rx)) in pairs.into_iter().enumerate() {
            let mut message = [0xffu8; 1027];
            expect(
                sys(
                    207,
                    [rx, message.as_mut_ptr() as usize + 1, 1025, 0x40, 0, 0],
                ),
                1025,
                217,
            );
            if message[0] != 0xff || message[1..1026] != [i as u8; 1025] || message[1026] != 0xff {
                finish(218)
            }
            close(tx);
            close(rx);
        }
        close(spare);
        close(listener);
    }
}

// Back-to-back short writes must remain visible to PEEK and survive
// both shutdown and close. Toggle NODELAY while data may still be queued.
fn tcp_burst() {
    let listener = socket(SOCK_STREAM);
    expect(addr_call(200, listener, 23243), 0, 219);
    expect(sys(201, [listener, 2, 0, 0, 0, 0]), 0, 220);
    for mode in 0..3 {
        let tx = socket(SOCK_STREAM);
        expect(addr_call(203, tx, 23243), 0, 221);
        let rx = sys(202, [listener, 0, 0, 0, 0, 0]);
        if rx < 0 {
            finish(222);
        }
        let rx = rx as usize;
        if mode == 0 {
            // Repeated sendto/recvfrom with no addresses. Keep the FIFO
            // nonempty over faults, a short peek and a change of direction.
            for tag in 1..=12 {
                let msg = [tag as u8; 127];
                expect(
                    sys(206, [tx, msg.as_ptr() as usize, 127, 0, 0, 0]),
                    127,
                    231,
                );
                if tag == 6 {
                    expect(sys(206, [tx, usize::MAX, 127, 0, 0, 0]), -14, 232);
                }
            }
            let mut block = [0u8; 129];
            let dst = block.as_mut_ptr() as usize + 1;
            for tag in 1..=12 {
                if tag == 7 {
                    expect(sys(207, [rx, usize::MAX, 127, 0, 0, 0]), -14, 233);
                    expect(sys(207, [rx, dst, 11, 2, 0, 0]), 11, 234);
                }
                expect(sys(207, [rx, dst, 127, 0, 0, 0]), 127, 235);
                if block[1..128] != [tag as u8; 127] || block[0] != 0 || block[128] != 0 {
                    finish(236)
                }
            }
            expect(sys(207, [rx, dst, 1, 0x40, 0, 0]), -11, 237);
        }
        let mut data = [0u8; 256];
        for i in 0..data.len() {
            data[i] = i as u8;
            expect(
                sys(64, [tx, data.as_ptr() as usize + i, 1, 0, 0, 0]),
                1,
                223,
            );
            if i == 128 && mode == 1 {
                expect(set(tx, TCP, NODELAY, 1), 0, 224);
            }
        }
        let mut out = [0u8; 256];
        let ptr = out.as_mut_ptr() as usize;
        if mode == 0 {
            expect(sys(207, [rx, ptr, 256, 0x42, 0, 0]), 256, 225);
            if data != out {
                finish(226);
            }
            out.fill(0);
        }
        if mode == 1 {
            expect(sys(210, [tx, 1, 0, 0, 0, 0]), 0, 227);
        }
        close(tx);
        let mut done = 0;
        while done < 256 {
            let n = sys(63, [rx, ptr + done, 256 - done, 0, 0, 0]);
            if n <= 0 {
                finish(228);
            }
            done += n as usize;
        }
        if data != out {
            finish(229);
        }
        expect(sys(63, [rx, ptr, 1, 0, 0, 0]), 0, 230);
        close(rx);
    }
    close(listener);
}

// The connected receiver and wildcard peer receiver share one local port.
// Queue both packets, then read in the opposite order. MSG_DONTWAIT detects
// lost peer demultiplexing without letting the probe hang.
// 同一端口存在多个候选接收者。先按对端选择接收者，再核对它的容量，
// 否则无关套接字的缓冲区也会限制这次发送。
fn udp_peer_routing() {
    let a = socket(SOCK_DGRAM);
    let b = socket(SOCK_DGRAM);
    let c = socket(SOCK_DGRAM);
    let d = socket(SOCK_DGRAM);
    expect(set(a, SOL_SOCKET, REUSE, 1), 0, 25);
    expect(set(b, SOL_SOCKET, REUSE, 1), 0, 26);
    expect(set(a, SOL_SOCKET, RCVBUF, 1500), 0, 57);
    expect(set(d, SOL_SOCKET, SNDBUF, 2500), 0, 58);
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
    expect(get(a, SOL_SOCKET, RCVBUF), 3000, 59);
    expect(get(d, SOL_SOCKET, SNDBUF), 5000, 60);
    static DATA: [u8; 5001] = [55; 5001];
    let ptr = DATA.as_ptr() as usize;
    expect(sys(64, [d, ptr, 5001, 0, 0, 0]), -90, 61);
    // A smaller connected receiver must not limit its wildcard neighbour.
    expect(sys(64, [d, ptr, 5000, 0, 0, 0]), 5000, 62);
    expect(
        sys(207, [b, (&raw mut buf) as usize, 1, 0x60, 0, 0]),
        5000,
        63,
    );
    expect(buf as isize, 55, 64);
    expect(sys(64, [c, ptr, 2000, 0, 0, 0]), 2000, 65);
    expect(sys(64, [c, ptr, 2000, 0, 0, 0]), 2000, 66);
    expect(
        sys(207, [a, (&raw mut buf) as usize, 1, 0x60, 0, 0]),
        2000,
        67,
    );
    expect(
        sys(207, [a, (&raw mut buf) as usize, 1, 0x60, 0, 0]),
        -11,
        68,
    );
    // Shrinking the queue preserves old data but limits further arrivals.
    expect(sys(64, [d, ptr, 5000, 0, 0, 0]), 5000, 69);
    expect(set(b, SOL_SOCKET, RCVBUF, 1500), 0, 70);
    expect(sys(64, [d, ptr, 1, 0, 0, 0]), 1, 71);
    expect(
        sys(207, [b, (&raw mut buf) as usize, 1, 0x60, 0, 0]),
        5000,
        72,
    );
    expect(
        sys(207, [b, (&raw mut buf) as usize, 1, 0x60, 0, 0]),
        -11,
        73,
    );
    expect(set(d, SOL_SOCKET, SNDBUF, 4000), 0, 74);
    expect(sys(64, [d, ptr, 5001, 0, 0, 0]), 5001, 75);
    for fd in [a, b, c, d] {
        close(fd);
    }
}

// Queue a burst without scheduling a receiver. Include aligned, misaligned
// and cross-page payloads, then check FIFO order and byte accounting.
fn udp_burst() {
    #[repr(align(4096))]
    struct Pages([u8; 8192]);
    let tx = socket(SOCK_DGRAM);
    let rx = socket(SOCK_DGRAM);
    expect(set(rx, SOL_SOCKET, RCVBUF, 4096), 0, 110);
    expect(addr_call(200, rx, 23237), 0, 111);
    let mut source = addr(23238);
    source[7] = 2;
    expect(
        sys(200, [tx, source.as_ptr() as usize, 16, 0, 0, 0]),
        0,
        112,
    );
    expect(addr_call(203, tx, 23237), 0, 113);

    let mut pages = Pages([0; 8192]);
    let mut send = |tag: u8| {
        let start = [0, 1, 4093][tag as usize % 3];
        let payload = &mut pages.0[start..start + 512];
        payload.fill(tag);
        expect(
            sys(64, [tx, payload.as_ptr() as usize, 512, 0, 0, 0]),
            512,
            114,
        );
    };
    for tag in 1..=16 {
        send(tag);
    }
    let mut out = [0xccu8; 514];
    let ptr = out.as_mut_ptr() as usize + 1;
    let mut from = [0u8; 16];
    let mut size = 16u32;
    // MSG_PEEK | MSG_TRUNC must not return space to a full queue.
    expect(
        sys(
            207,
            [
                rx,
                ptr,
                1,
                0x62,
                from.as_mut_ptr() as usize,
                (&raw mut size) as usize,
            ],
        ),
        512,
        115,
    );
    if from != source || size != 16 || out[1..3] != [1, 0xcc] {
        finish(116);
    }
    send(99);
    expect(sys(207, [rx, 0, 1, 0x40, 0, 0]), -14, 136);
    for tag in 1..=17 {
        expect(sys(207, [rx, ptr, 512, 0x40, 0, 0]), 512, 117);
        if out[0] != 0xcc || out[513] != 0xcc || out[1..513] != [tag; 512] {
            finish(118);
        }
        if tag == 1 {
            send(17);
        }
    }
    expect(sys(207, [rx, ptr, 1, 0x40, 0, 0]), -11, 119);
    expect(sys(206, [tx, 0, 0, 0, 0, 0]), 0, 120);
    expect(sys(207, [rx, ptr, 1, 0x42, 0, 0]), 0, 121);
    expect(sys(207, [rx, ptr, 1, 0x40, 0, 0]), 0, 122);
    // Alternate connected and explicit destinations within one burst. A
    // bad input or output in the middle must not insert or consume a packet.
    let destination = addr(23237);
    let address = destination.as_ptr() as usize;
    for tag in 1..=12u8 {
        let bytes = [tag; 64];
        let to = if tag % 2 == 0 { address } else { 0 };
        expect(
            sys(206, [tx, bytes.as_ptr() as usize, 64, 0, to, 16]),
            64,
            137,
        );
        if tag == 5 {
            expect(sys(206, [tx, usize::MAX, 64, 0, address, 16]), -14, 138);
        }
    }
    for tag in 1..=12u8 {
        size = 16;
        let size_ptr = (&raw mut size) as usize;
        if tag == 6 {
            expect(sys(207, [rx, ptr, 64, 0, usize::MAX, size_ptr]), -14, 139);
            expect(sys(207, [rx, usize::MAX, 64, 0, 0, 0]), -14, 140);
        }
        let len = if tag % 3 == 0 { 31 } else { 64 };
        from.fill(0);
        out.fill(0xcc);
        expect(
            sys(207, [rx, ptr, len, 0, from.as_mut_ptr() as usize, size_ptr]),
            len as isize,
            141,
        );
        if size != 16
            || from != source
            || out[0] != 0xcc
            || out[1 + len] != 0xcc
            || out[1..1 + len].iter().any(|b| *b != tag)
        {
            finish(142);
        }
    }
    expect(sys(207, [rx, ptr, 64, 0x40, 0, 0]), -11, 143);
    send(18);
    close(rx);
    let next = socket(SOCK_DGRAM);
    expect(addr_call(200, next, 23237), 0, 123);
    expect(sys(207, [next, ptr, 1, 0x40, 0, 0]), -11, 124);
    // A fault while filling a recycled packet must publish nothing.
    expect(sys(206, [tx, usize::MAX, 512, 0x40, 0, 0]), -14, 125);
    expect(sys(207, [next, ptr, 512, 0x40, 0, 0]), -11, 126);
    send(19);
    expect(sys(207, [next, ptr, 512, 0x42, 0, 0]), 512, 127);
    if out[1..513] != [19; 512] {
        finish(128);
    }
    expect(sys(207, [next, ptr, 512, 0x40, 0, 0]), 512, 129);
    close(next);
    close(tx);
}

// An IP-sized datagram fills the local queue in a single send. Check the
// size boundary, partial peek, complete data and guard bytes across pages.
fn udp_large() {
    const MAX: usize = 65535 - 20 - 8;
    let rx = socket(SOCK_DGRAM);
    let tx = socket(SOCK_DGRAM);
    expect(addr_call(200, rx, 23245), 0, 139);
    expect(addr_call(203, tx, 23245), 0, 140);
    const BYTES: usize = 17 * 4096; // Include both guards at offset 31.
    let map = sys(222, [0, BYTES, 3, 0x22, usize::MAX, 0]);
    if map < 0 {
        finish(141)
    }
    // SAFETY: private writable mmap of the exact slice size, released below.
    let area = unsafe { core::slice::from_raw_parts_mut(map as *mut u8, BYTES) };
    for offset in [1, 31] {
        let p = map as usize + offset;
        expect(sys(206, [tx, p, MAX + 1, 0x40, 0, 0]), -90, 142);
        for len in [65535 - 40, MAX] {
            for (i, b) in area[offset..offset + len].iter_mut().enumerate() {
                *b = (i ^ (i >> 8)) as u8;
            }
            expect(sys(206, [tx, p, len, 0x40, 0, 0]), len as isize, 143);
            area.fill(0xab);
            expect(sys(207, [rx, p, 1, 0x62, 0, 0]), len as isize, 144);
            if area[offset - 1..=offset + 1] != [0xab, 0, 0xab] {
                finish(145)
            }
            expect(sys(207, [rx, p, MAX, 0x40, 0, 0]), len as isize, 146);
            if area[offset - 1] != 0xab || area[len + offset] != 0xab {
                finish(147)
            }
            for (i, &b) in area[offset..offset + len].iter().enumerate() {
                if b != (i ^ (i >> 8)) as u8 {
                    finish(148)
                }
            }
            expect(sys(207, [rx, p, 1, 0x40, 0, 0]), -11, 149);
        }
    }
    expect(sys(215, [map as usize, BYTES, 0, 0, 0, 0]), 0, 150);
    close(tx);
    close(rx);
}

// Complete a same-size datagram on a different socket pair after a short
// consumer. Neither a bad source nor a bad destination may leak a prefix.
fn udp_fragments() {
    const N: usize = 8192;
    let a = socket(SOCK_DGRAM);
    let b = socket(SOCK_DGRAM);
    let c = socket(SOCK_DGRAM);
    let d = socket(SOCK_DGRAM);
    expect(addr_call(200, b, 23247), 0, 210);
    expect(addr_call(200, d, 23248), 0, 211);
    expect(addr_call(203, a, 23247), 0, 212);
    expect(addr_call(203, c, 23248), 0, 213);
    let map = sys(222, [0, 4 * N, 3, 0x22, usize::MAX, 0]);
    if map < 0 {
        finish(214)
    }
    let ptr = map as usize;
    // SAFETY: the private writable mapping remains live until the final munmap.
    let area = unsafe { core::slice::from_raw_parts_mut(ptr as *mut u8, 4 * N) };
    area.fill(0x51);
    expect(sys(64, [a, ptr + 7, N, 0, 0, 0]), N as isize, 215);
    expect(sys(207, [b, ptr, 1, 0x40, 0, 0]), 1, 216);
    area[..N].fill(0x36);
    area[0..257].fill(0x71);
    // The source order crosses the page boundary and has an empty entry.
    let input = [ptr + 257, N - 257, usize::MAX, 0, ptr, 257];
    expect(
        sys(66, [c, input.as_ptr() as usize, 3, 0, 0, 0]),
        N as isize,
        217,
    );
    let dst = ptr + N + 3;
    let bad = [dst, 13, usize::MAX, N - 13];
    expect(sys(65, [d, bad.as_ptr() as usize, 2, 0, 0, 0]), -14, 218);
    if area[N + 3..N + 16] != [0x51; 13] {
        finish(219)
    }
    expect(sys(207, [d, dst, N, 0x40, 0, 0]), N as isize, 220);
    if area[N + 3..2 * N + 3 - 257].iter().any(|b| *b != 0x36)
        || area[2 * N + 3 - 257..2 * N + 3].iter().any(|b| *b != 0x71)
        || area[N + 2] != 0x51
        || area[2 * N + 3] != 0x51
    {
        finish(221)
    }
    expect(sys(66, [c, bad.as_ptr() as usize, 2, 0, 0, 0]), -14, 222);
    expect(sys(207, [d, dst, N, 0x40, 0, 0]), -11, 223);
    // Force the last page to be unreadable after the first one passed.
    expect(sys(226, [ptr + 2 * N, 2 * N, 0, 0, 0, 0]), 0, 224);
    expect(sys(206, [a, dst, N, 0x40, 0, 0]), -14, 225);
    expect(sys(207, [b, ptr, N, 0x40, 0, 0]), -11, 226);
    // With other packets queued, a fault on the second page must still
    // leave the packet and the previously writable prefix untouched.
    let edge = ptr + 2 * N - 25;
    let fill = [0x9cu8; 63];
    for _ in 0..8 {
        expect(sys(206, [a, fill.as_ptr() as usize, 63, 0, 0, 0]), 63, 238);
    }
    let prefix = &mut area[2 * N - 25..2 * N];
    prefix.fill(0x7e);
    expect(sys(206, [a, edge, 63, 0, 0, 0]), -14, 239);
    expect(sys(207, [b, ptr, 63, 0, 0, 0]), 63, 240);
    expect(sys(207, [b, edge, 63, 0, 0, 0]), -14, 241);
    if *prefix != [0x7e; 25] {
        finish(242)
    }
    for _ in 0..7 {
        expect(sys(207, [b, ptr, 63, 0, 0, 0]), 63, 243);
        if area[..63] != fill {
            finish(244)
        }
    }
    expect(sys(207, [b, ptr, 63, 0x40, 0, 0]), -11, 245);
    expect(sys(215, [ptr, 4 * N, 0, 0, 0, 0]), 0, 227);
    for fd in [a, b, c, d] {
        close(fd)
    }
}

// The receiving process blocks before its child sends. Check a second
// empty read still obeys SO_RCVTIMEO after that wakeup.
fn udp_blocking() {
    let rx = socket(SOCK_DGRAM);
    let tx = socket(SOCK_DGRAM);
    expect(addr_call(200, rx, 23239), 0, 125);
    expect(addr_call(203, tx, 23239), 0, 126);
    let timeout = [1u64, 0];
    expect(
        sys(208, [rx, SOL_SOCKET, 20, timeout.as_ptr() as usize, 16, 0]),
        0,
        127,
    );
    let child = sys(220, [17, 0, 0, 0, 0, 0]);
    if child < 0 {
        finish(128);
    }
    if child == 0 {
        let delay = [0u64, 20_000_000];
        expect(sys(101, [delay.as_ptr() as usize, 0, 0, 0, 0, 0]), 0, 129);
        expect(sys(64, [tx, b"ok".as_ptr() as usize, 2, 0, 0, 0]), 2, 130);
        finish(0);
    }
    let mut bytes = [0u8; 2];
    let ptr = bytes.as_mut_ptr() as usize;
    expect(sys(207, [rx, ptr, 2, 0, 0, 0]), 2, 131);
    if &bytes != b"ok" {
        finish(132);
    }
    expect(sys(260, [child as usize, 0, 0, 0, 0, 0]), child, 133);
    let timeout = [0u64, 10_000];
    expect(
        sys(208, [rx, SOL_SOCKET, 20, timeout.as_ptr() as usize, 16, 0]),
        0,
        134,
    );
    expect(sys(207, [rx, ptr, 2, 0, 0, 0]), -11, 135);
    close(tx);
    close(rx);
}

// Delay multiple polling intervals, then replace the sleeping descriptor
// atomically in its shared fd table. Only the new socket has a datagram.
fn select_reuse() {
    let rx = socket(SOCK_DGRAM);
    let other = socket(SOCK_DGRAM);
    let tx = socket(SOCK_DGRAM);
    expect(addr_call(200, rx, 23301), 0, 230);
    expect(addr_call(200, other, 23302), 0, 231);
    expect(addr_call(203, tx, 23302), 0, 232);
    let mut mask = 1usize << rx;
    let read = (&raw mut mask) as usize;
    let mut timeout = [0u64, 12_000_000];
    let args = [rx + 1, read, 0, 0, timeout.as_mut_ptr() as usize, 0];
    expect(sys(72, args), 0, 233);
    if mask != 0 || timeout != [0; 2] {
        finish(234);
    }
    // 子进程共享描述符表，在父进程等待期间用 dup3 替换 rx。父进程醒来后
    // 必须重新解析这个编号，最终读回的内容用来确认就绪的是替换后的对象。
    let child = sys(220, [17 | 0x400, 0, 0, 0, 0, 0]); // CLONE_FILES
    if child < 0 {
        finish(235);
    }
    if child == 0 {
        let delay = [0u64, 15_000_000];
        expect(sys(101, [delay.as_ptr() as usize, 0, 0, 0, 0, 0]), 0, 236);
        expect(sys(24, [other, rx, 0, 0, 0, 0]), rx as isize, 237);
        expect(sys(64, [tx, b"fd".as_ptr() as usize, 2, 0, 0, 0]), 2, 238);
        finish(0);
    }
    mask = 1usize << rx;
    timeout = [1, 0];
    expect(sys(72, args), 1, 239);
    if mask != 1usize << rx || timeout == [0; 2] {
        finish(240);
    }
    let mut bytes = [0u8; 2];
    expect(
        sys(207, [rx, bytes.as_mut_ptr() as usize, 2, 0x40, 0, 0]),
        2,
        241,
    );
    if &bytes != b"fd" {
        finish(242);
    }
    let mut status = -1i32;
    expect(
        sys(
            260,
            [child as usize, (&raw mut status) as usize, 0, 0, 0, 0],
        ),
        child,
        243,
    );
    expect(status as isize, 0, 244);
    close(rx);
    close(other);
    close(tx);
}

// The temporary pselect mask must stay installed across idle polls.
// The mask from before the call must be restored after signal delivery.
#[cfg(target_arch = "loongarch64")]
fn select_signal() {
    use core::sync::atomic::{AtomicBool, Ordering};
    static CAUGHT: AtomicBool = AtomicBool::new(false);
    extern "C" fn caught(_: i32) {
        CAUGHT.store(true, Ordering::Relaxed);
    }
    let fd = socket(SOCK_DGRAM);
    expect(addr_call(200, fd, 23303), 0, 245);
    let action = [caught as *const () as usize, 0x2000_0000, 0];
    expect(sys(134, [14, action.as_ptr() as usize, 0, 8, 0, 0]), 0, 246);
    let blocked = 1u64 << 13;
    let mut old = 0u64;
    expect(
        sys(
            135,
            [
                0,
                (&raw const blocked) as usize,
                (&raw mut old) as usize,
                8,
                0,
                0,
            ],
        ),
        0,
        247,
    );
    let parent = sys(172, [0; 6]) as usize;
    let child = sys(220, [17, 0, 0, 0, 0, 0]);
    if child < 0 {
        finish(248);
    }
    if child == 0 {
        let delay = [0u64, 15_000_000];
        expect(sys(101, [delay.as_ptr() as usize, 0, 0, 0, 0, 0]), 0, 249);
        expect(sys(129, [parent, 14, 0, 0, 0, 0]), 0, 250);
        finish(0);
    }
    let mut rd = 1usize << fd;
    let mut ts = [1u64, 0];
    let temporary = 0u64;
    let sigarg = [(&raw const temporary) as usize, 8];
    expect(
        sys(
            72,
            [
                fd + 1,
                (&raw mut rd) as usize,
                0,
                0,
                ts.as_mut_ptr() as usize,
                sigarg.as_ptr() as usize,
            ],
        ),
        -4,
        251,
    );
    let mut restored = 0u64;
    expect(
        sys(
            135,
            [
                2,
                (&raw const old) as usize,
                (&raw mut restored) as usize,
                8,
                0,
                0,
            ],
        ),
        0,
        252,
    );
    if !CAUGHT.load(Ordering::Relaxed) || restored != (old | blocked) || ts == [0, 0] {
        finish(253);
    }
    expect(sys(260, [child as usize, 0, 0, 0, 0, 0]), child, 254);
    close(fd);
}

// Make the retry deadline pass while the receiver is stopped. On resume a
// caught signal must still interrupt the pending syscall before its next poll.
#[cfg(target_arch = "loongarch64")]
fn interrupt_retry() {
    use core::sync::atomic::{AtomicBool, Ordering};
    static CAUGHT: AtomicBool = AtomicBool::new(false);
    extern "C" fn caught(_: i32) {
        CAUGHT.store(true, Ordering::Relaxed);
    }
    let action = [caught as *const () as usize, 0x2000_0000, 0];
    expect(sys(134, [14, action.as_ptr() as usize, 0, 8, 0, 0]), 0, 88);
    let fd = socket(SOCK_DGRAM);
    expect(addr_call(200, fd, 23235), 0, 89);
    let timeout = [1u64, 0];
    expect(
        sys(208, [fd, SOL_SOCKET, 20, timeout.as_ptr() as usize, 16, 0]),
        0,
        90,
    );
    let parent = sys(172, [0; 6]) as usize;
    let child = sys(220, [17, 0, 0, 0, 0, 0]);
    if child < 0 {
        finish(91)
    }
    if child == 0 {
        let delay = [0u64, 20_000_000];
        for sig in [19, 14, 18] {
            if sig != 18 {
                expect(sys(101, [delay.as_ptr() as usize, 0, 0, 0, 0, 0]), 0, 92);
            }
            expect(sys(129, [parent, sig, 0, 0, 0, 0]), 0, 93);
        }
        finish(0)
    }
    let mut byte = 0u8;
    let result = sys(207, [fd, (&raw mut byte) as usize, 1, 0, 0, 0]);
    expect(sys(260, [child as usize, 0, 0, 0, 0, 0]), child, 94);
    expect(CAUGHT.load(Ordering::Relaxed) as isize, 1, 95);
    expect(result, -4, 96);
    close(fd);
}

#[unsafe(no_mangle)]
extern "C" fn _start() -> ! {
    privileged_bind();
    option_arguments();
    buffer_limits();
    tcp_listeners();
    tcp_handshake();
    time_wait_ports();
    tcp_options();
    tcp_vectored();
    tcp_transition();
    tcp_progress();
    tcp_long_write();
    tcp_wait();
    tcp_capacity();
    tcp_burst();
    udp_peer_routing();
    udp_burst();
    udp_large();
    udp_fragments();
    udp_blocking();
    select_reuse();
    #[cfg(target_arch = "loongarch64")]
    select_signal();
    repeated_connect();
    #[cfg(target_arch = "loongarch64")]
    interrupt_retry();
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
