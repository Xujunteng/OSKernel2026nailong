// SPDX-License-Identifier: GPL-3.0-only
//! LA PLV3 timing sample. Elapsed times are observations, never pass criteria.
#![no_std]
#![no_main]

use core::{arch::asm, fmt::Write};

const PAGE: usize = 4096;
const PAGES: usize = 128;
const LEN: usize = PAGES * PAGE;

fn sys(n: usize, [a, b, c, d, e, f]: [usize; 6]) -> isize {
    let result;
    unsafe {
        asm!("syscall 0", in("$a7") n, inlateout("$a0") a => result,
            in("$a1") b, in("$a2") c, in("$a3") d, in("$a4") e, in("$a5") f,
            options(nostack));
    }
    result
}

fn exit(status: usize) -> ! {
    sys(93, [status, 0, 0, 0, 0, 0]);
    loop {
        core::hint::spin_loop()
    }
}

struct Line {
    data: [u8; 256],
    used: usize,
}
impl Write for Line {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        self.data[self.used..self.used + s.len()].copy_from_slice(s.as_bytes());
        self.used += s.len();
        Ok(())
    }
}

fn now() -> u64 {
    let mut ts = [0u64; 2];
    assert_eq!(sys(113, [1, ts.as_mut_ptr() as usize, 0, 0, 0, 0]), 0);
    ts[0] * 1_000_000_000 + ts[1]
}

fn reap(pid: isize) {
    let mut status = -1i32;
    assert!(pid > 0);
    assert_eq!(
        sys(260, [pid as usize, (&raw mut status) as usize, 0, 0, 0, 0]),
        pid
    );
    assert_eq!(status, 0);
}

// SAFETY: the caller keeps the private mapping live for this walk.
unsafe fn walk(base: *mut u8, expected: u8, write: Option<u8>) {
    for i in 0..PAGES {
        unsafe {
            let p = base.add(i * PAGE);
            if let Some(value) = write {
                p.write_volatile(value)
            }
            assert_eq!(p.read_volatile(), expected);
        }
    }
}

#[unsafe(no_mangle)]
extern "C" fn _start() -> ! {
    let t = now();
    let pid = sys(220, [17, 0, 0, 0, 0, 0]);
    if pid == 0 {
        exit(0)
    }
    let fork = now() - t;
    reap(pid);
    let addr = sys(222, [0, LEN, 3, 0x22, usize::MAX, 0]);
    assert!(addr > 0);
    let base = addr as *mut u8;
    let t = now();
    unsafe { walk(base, 0, None) };
    let read = now() - t;
    let t = now();
    unsafe { walk(base, 37, Some(37)) };
    let write = now() - t;
    let pid = sys(220, [17, 0, 0, 0, 0, 0]);
    if pid == 0 {
        unsafe { walk(base, 37, None) };
        let t = now();
        unsafe { walk(base, 73, Some(73)) };
        let cow = now() - t;
        let mut out = Line {
            data: [0; 256],
            used: 0,
        };
        writeln!(out,"LA VM pages={PAGES} fork_ns={fork} zero_read_ns={read} first_write_ns={write} child_cow_ns={cow}").unwrap();
        assert_eq!(
            sys(64, [1, out.data.as_ptr() as usize, out.used, 0, 0, 0]),
            out.used as isize
        );
        exit(0);
    }
    reap(pid);
    unsafe { walk(base, 37, None) };
    let t = now();
    assert_eq!(sys(215, [addr as usize, LEN, 0, 0, 0, 0]), 0);
    let unmap = now() - t;
    assert_eq!(sys(64, [1, addr as usize, 1, 0, 0, 0]), -14);
    let mut out = Line {
        data: [0; 256],
        used: 0,
    };
    writeln!(out, "LA VM unmap_ns={unmap}").unwrap();
    assert_eq!(
        sys(64, [1, out.data.as_ptr() as usize, out.used, 0, 0, 0]),
        out.used as isize
    );
    let done = b"LA VM private pages and unmap verified\n";
    assert_eq!(
        sys(64, [1, done.as_ptr() as usize, done.len(), 0, 0, 0]),
        done.len() as isize
    );
    exit(0)
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo<'_>) -> ! {
    exit(1)
}
