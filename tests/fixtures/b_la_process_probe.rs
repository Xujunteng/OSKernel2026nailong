// SPDX-License-Identifier: GPL-3.0-only
//! Check LoongArch fork TIDs and process-local page protections from PLV3.
#![no_main]
#![no_std]

mod b_la_core_dump;
mod b_la_waitid;

use core::arch::asm;

const SET_TID: usize = 0x0100_0000;
const CLEAR_TID: usize = 0x0020_0000;
const SIGCHLD: usize = 17;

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

fn mapping_permissions() {
    let image = unsafe { (&raw mut IMAGE_PAGE.0).cast::<u8>() };
    unsafe { image.write_volatile(73) };
    check(protect(image as usize, PAGE, 1) == 0, 20);
    check(sys(17, [image as usize, 64, 0, 0, 0, 0]) == -14, 21);
    let child = sys(220, [SIGCHLD, 0, 0, 0, 0, 0]);
    if child == 0 {
        // The forked page is still read-only in the hardware page table.
        unsafe { image.write_volatile(37) };
        exit(22);
    }
    wait_for(child, 11);
    check(unsafe { image.read_volatile() } == 73, 23);
    let child = sys(220, [SIGCHLD, 0, 0, 0, 0, 0]);
    if child == 0 {
        check(protect(image as usize, 1, 3) == 0, 24);
        unsafe { image.write_volatile(37) };
        exit(0);
    }
    wait_for(child, 0);
    check(sys(17, [image as usize, 64, 0, 0, 0, 0]) == -14, 25);

    // A shared PROT_NONE reservation must retain its backing across fork.
    let va = sys(222, [0, PAGE, 0, 0x21, usize::MAX, 0]);
    check(va > 0, 26);
    let va = va as usize;
    let child = sys(220, [SIGCHLD, 0, 0, 0, 0, 0]);
    if child == 0 {
        check(protect(va, PAGE, 3) == 0, 27);
        unsafe { (va as *mut u8).write_volatile(92) };
        exit(0);
    }
    wait_for(child, 0);
    check(
        protect(va + 1, 1, 1) == -22 && protect(va, PAGE, 1) == 0,
        28,
    );
    check(unsafe { (va as *const u8).read_volatile() } == 92, 29);
    check(sys(215, [va, PAGE, 0, 0, 0, 0]) == 0, 30);

    // A shared file mapping keeps its original access rights after close.
    let fd = sys(
        56,
        [
            (-100isize) as usize,
            c"/process-probe".as_ptr() as usize,
            0,
            0,
            0,
            0,
        ],
    );
    check(fd >= 0, 31);
    let file = sys(222, [0, PAGE, 1, 1, fd as usize, 0]);
    check(file > 0 && sys(57, [fd as usize, 0, 0, 0, 0, 0]) == 0, 32);
    check(protect(file as usize, PAGE, 3) == -13, 33);
    check(unsafe { (file as *const u8).read_volatile() } == 0x7f, 34);
}

fn shared_file_aliases() {
    const AT_FDCWD: usize = (-100isize) as usize;
    let path = c"/shared-file-alias-probe".as_ptr() as usize;
    let writer = sys(56, [AT_FDCWD, path, 0o102, 0o600, 0, 0]); // O_CREAT | O_RDWR
    check(writer >= 0, 200);
    check(
        sys(64, [writer as usize, b"P".as_ptr() as usize, 1, 0, 0, 0]) == 1,
        201,
    );
    let reader = sys(56, [AT_FDCWD, path, 0, 0, 0, 0]);
    check(reader >= 0, 202);

    // Both aliases initially request PROT_READ and pin the same RAM file page.
    let ro = sys(222, [0, PAGE, 1, 1, reader as usize, 0]);
    let rw = sys(222, [0, PAGE, 1, 1, writer as usize, 0]);
    check(ro > 0 && rw > 0 && ro != rw, 203);
    let (ro, rw) = (ro as usize, rw as usize);
    check(sys(57, [reader as usize, 0, 0, 0, 0, 0]) == 0, 204);
    check(sys(57, [writer as usize, 0, 0, 0, 0, 0]) == 0, 205);
    let read = |addr: usize| unsafe { (addr as *const u8).read_volatile() };
    check(read(ro) == b'P' && read(rw) == b'P', 206);

    let child = sys(220, [SIGCHLD, 0, 0, 0, 0, 0]);
    if child == 0 {
        check(read(ro) == b'P' && read(rw) == b'P', 207);
        check(protect(ro, PAGE, 3) == -13, 208);
        check(protect(rw, PAGE, 3) == 0, 209);
        unsafe { (rw as *mut u8).write_volatile(b'C') };
        check(read(ro) == b'C', 210);
        check(sys(215, [rw, PAGE, 0, 0, 0, 0]) == 0, 211);
        check(read(ro) == b'C' && protect(ro, PAGE, 3) == -13, 212);
        exit(0);
    }
    let mut status = -1i32;
    check(child > 0, 213);
    check(
        sys(
            260,
            [child as usize, (&raw mut status) as usize, 0, 0, 0, 0],
        ) == child,
        214,
    );
    if status & 0xff == 0 && status != 0 {
        exit((status >> 8) as usize);
    }
    check(status == 0, 215);
    check(read(ro) == b'C' && read(rw) == b'C', 216);
    check(protect(ro, PAGE, 3) == -13, 217);
    check(sys(215, [ro, PAGE, 0, 0, 0, 0]) == 0, 218);
    check(protect(rw, PAGE, 3) == 0, 219);
    unsafe { (rw as *mut u8).write_volatile(b'Z') };
    check(read(rw) == b'Z', 220);
    check(sys(215, [rw, PAGE, 0, 0, 0, 0]) == 0, 221);

    let fd = sys(56, [AT_FDCWD, path, 0, 0, 0, 0]);
    check(fd >= 0, 222);
    let mut byte = 0u8;
    check(
        sys(63, [fd as usize, (&raw mut byte) as usize, 1, 0, 0, 0]) == 1 && byte == b'Z',
        223,
    );
    check(sys(57, [fd as usize, 0, 0, 0, 0, 0]) == 0, 224);
    check(sys(35, [AT_FDCWD, path, 0, 0, 0, 0]) == 0, 225);
    let marker = b"LA shared file aliases preserve per-mapping write access across fork and unmap verified\n";
    check(
        sys(64, [1, marker.as_ptr() as usize, marker.len(), 0, 0, 0]) == marker.len() as isize,
        226,
    );
}

fn monotonic_ns() -> u64 {
    let mut time = [0u64; 2];
    check(
        sys(113, [1, time.as_mut_ptr() as usize, 0, 0, 0, 0]) == 0,
        63,
    );
    time[0] * 1_000_000_000 + time[1]
}

// fork starts the child first. Even if it continuously calls clock_gettime,
// the ready parent must run and update the shared word within a second.
fn fair_syscalls(shared: *mut i32) {
    unsafe { shared.write_volatile(0) };
    let child = sys(220, [SIGCHLD, 0, 0, 0, 0, 0]);
    if child == 0 {
        let until = monotonic_ns() + 1_000_000_000;
        while unsafe { shared.read_volatile() } == 0 {
            check(monotonic_ns() < until, 64);
        }
        exit(0);
    }
    check(child > 0, 65);
    unsafe { shared.write_volatile(1) };
    wait_for(child, 0);
}

fn descriptor_waits() {
    let mut fds = [-1i32; 2];
    check(sys(59, [fds.as_mut_ptr() as usize, 0, 0, 0, 0, 0]) == 0, 40);
    let read = fds[0] as usize;
    let write = fds[1] as usize;
    let mut rbits = 1u64 << read;
    let mut wbits = 1u64 << write;
    let mut timeout = [0u64; 2];
    let r = (&raw mut rbits) as usize;
    let w = (&raw mut wbits) as usize;
    let t = timeout.as_mut_ptr() as usize;
    check(
        sys(72, [write + 1, r, w, 0, t, 0]) == 1 && rbits == 0 && wbits == 1 << write,
        41,
    );
    rbits = 1 << read;
    timeout[1] = 1_000_000;
    check(
        sys(72, [read + 1, r, 0, 0, t, 0]) == 0 && rbits == 0 && timeout == [0, 0],
        42,
    );
    let child = sys(220, [SIGCHLD, 0, 0, 0, 0, 0]);
    if child == 0 {
        check(sys(157, [0; 6]) == sys(172, [0; 6]), 43);
        check(sys(157, [0; 6]) == -1, 44);
        check(sys(155, [0; 6]) == sys(156, [0; 6]), 45);
        let fd = sys(
            56,
            [
                (-100isize) as usize,
                c"/proc/self/stat".as_ptr() as usize,
                0,
                0,
                0,
                0,
            ],
        );
        check(fd >= 0, 67);
        let mut buf = [0u8; 256];
        let len = sys(
            63,
            [fd as usize, buf.as_mut_ptr() as usize, buf.len(), 0, 0, 0],
        );
        check(len > 0, 68);
        let mut fields = core::str::from_utf8(&buf[..len as usize])
            .unwrap()
            .split_ascii_whitespace();
        let pid = fields.next().unwrap();
        check(fields.nth(3) == Some(pid) && fields.next() == Some(pid), 69);
        check(sys(57, [fd as usize, 0, 0, 0, 0, 0]) == 0, 70);
        let tiny = [0u64, 2_000_000];
        check(sys(101, [tiny.as_ptr() as usize, 0, 0, 0, 0, 0]) == 0, 46);
        exit(
            if sys(64, [write, b"x".as_ptr() as usize, 1, 0, 0, 0]) == 1 {
                0
            } else {
                47
            },
        );
    }
    // Ash uses poll/ppoll to wait for a cat process feeding its read builtin.
    let mut pollfd = read as u64 | (1u64 << 32); // events=POLLIN
    let pollptr = (&raw mut pollfd) as usize;
    check(
        sys(73, [pollptr, 1, 0, 0, 0, 0]) == 1 && pollfd >> 48 == 1,
        71,
    );
    check(sys(73, [pollptr, usize::MAX, 0, 0, 0, 0]) == -22, 72);
    rbits = 1 << read;
    check(
        sys(72, [read + 1, r, 0, 0, 0, 0]) == 1 && rbits == 1 << read,
        48,
    );
    wait_for(child, 0);
    check(sys(57, [read, 0, 0, 0, 0, 0]) == 0, 49);
    check(sys(72, [read + 1, r, 0, 0, t, 0]) == -9, 50);
    check(sys(57, [write, 0, 0, 0, 0, 0]) == 0, 51);
}

extern "C" fn handled(sig: usize, info: *const i32, _: usize) {
    // The deferred kill() frame carries SI_USER and the sender's process ID.
    let pid = sys(172, [0; 6]) as i32;
    check(
        sig == 10 && unsafe { *info == 10 && *info.add(2) == 0 && *info.add(4) == pid },
        67,
    );
}

fn interrupted_select() {
    // The temporary empty mask exposes a caught signal which had been blocked.
    let mask = 1u64 << 9; // SIGUSR1
    let action = [handled as *const () as usize, 4, 0]; // SA_SIGINFO
    check(
        sys(134, [10, action.as_ptr() as usize, 0, 8, 0, 0]) == 0,
        52,
    );
    check(
        sys(135, [0, (&raw const mask) as usize, 0, 8, 0, 0]) == 0,
        53,
    );
    check(
        sys(129, [sys(172, [0; 6]) as usize, 10, 0, 0, 0, 0]) == 0,
        54,
    );
    let empty = 0u64;
    let kernel_mask = [(&raw const empty) as usize, 8];
    let mut timeout = [1u64, 0];
    check(
        sys(
            72,
            [
                0,
                0,
                0,
                0,
                timeout.as_mut_ptr() as usize,
                kernel_mask.as_ptr() as usize,
            ],
        ) == -4,
        55,
    );
    let mut current = 0u64;
    check(
        sys(135, [0, 0, (&raw mut current) as usize, 8, 0, 0]) == 0 && current == mask,
        56,
    );
    check(timeout != [0, 0], 57);

    // Keep SIGUSR1 masked and verify the raw rt_sigtimedwait path as well.
    let pid = sys(172, [0; 6]) as usize;
    check(sys(131, [pid, pid, 10, 0, 0, 0]) == 0, 68);
    let mut info = [0i32; 32];
    check(
        sys(
            137,
            [
                &raw const mask as usize,
                info.as_mut_ptr() as usize,
                0,
                8,
                0,
                0,
            ],
        ) == 10,
        69,
    );
    check(info[0] == 10 && info[2] == -6 && info[4] == pid as i32, 70);
}

// A detached service outlives its launching command. At the end of the
// case, the supervisor must close it without overwriting the command's exit.
fn detached_service() {
    let mut fds = [-1i32; 2];
    check(sys(59, [fds.as_mut_ptr() as usize, 0, 0, 0, 0, 0]) == 0, 58);
    let child = sys(220, [SIGCHLD, 0, 0, 0, 0, 0]);
    if child == 0 {
        check(sys(157, [0; 6]) == sys(172, [0; 6]), 59);
        check(
            sys(64, [fds[1] as usize, b"D".as_ptr() as usize, 1, 0, 0, 0]) == 1,
            60,
        );
        sys(72, [0; 6]); // sleep indefinitely, until the case is torn down
        exit(61);
    }
    let mut byte = 0u8;
    check(
        child > 0
            && sys(63, [fds[0] as usize, (&raw mut byte) as usize, 1, 0, 0, 0]) == 1
            && byte == b'D',
        62,
    );
}

#[unsafe(no_mangle)]
extern "C" fn _start() -> ! {
    let pid = sys(172, [0; 6]);
    let mut private = -1i32;
    let local = &raw mut private;
    check(
        pid > 0 && sys(96, [local as usize, 0, 0, 0, 0, 0]) == pid,
        1,
    );
    check(unsafe { local.read_volatile() } == -1, 2);
    let child = sys(
        220,
        [SIGCHLD | SET_TID | CLEAR_TID, 0, 0, local as usize, 0, 0],
    );
    if child == 0 {
        check(
            unsafe { local.read_volatile() } as isize == sys(172, [0; 6]),
            6,
        );
        exit(0);
    }
    wait_for(child, 0);
    check(unsafe { local.read_volatile() } == -1, 7);

    let mapping = sys(222, [0, 4096, 3, 0x21, usize::MAX, 0]); // MAP_SHARED | MAP_ANONYMOUS
    check(mapping > 0, 8);
    let shared = mapping as *mut i32;
    let child = sys(
        220,
        [SIGCHLD | SET_TID | CLEAR_TID, 0, 0, shared as usize, 0, 0],
    );
    if child == 0 {
        check(
            unsafe { shared.read_volatile() } as isize == sys(172, [0; 6]),
            9,
        );
        exit(0);
    }
    wait_for(child, 0);
    // Even a shared page does not make a fork share the mm itself.
    check(unsafe { shared.read_volatile() } as isize == child, 10);
    fair_syscalls(shared);
    check(sys(215, [shared as usize, 4096, 0, 0, 0, 0]) == 0, 11);
    descriptor_waits();
    interrupted_select();
    mapping_permissions();
    shared_file_aliases();
    b_la_waitid::verify();
    let waitid =
        b"LA waitid exit 123, EINVAL, WNOHANG, WNOWAIT, group and signal status verified\n";
    check(
        sys(64, [1, waitid.as_ptr() as usize, waitid.len(), 0, 0, 0]) == waitid.len() as isize,
        96,
    );
    b_la_core_dump::verify();
    detached_service();
    let waits = b"LA pselect readiness, signal mask, scheduling and sessions verified\n";
    check(
        sys(64, [1, waits.as_ptr() as usize, waits.len(), 0, 0, 0]) == waits.len() as isize,
        66,
    );
    let marker = b"LA fork TIDs and image, anonymous and file page protections verified\n";
    check(
        sys(64, [1, marker.as_ptr() as usize, marker.len(), 0, 0, 0]) == marker.len() as isize,
        12,
    );
    exit(0);
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo<'_>) -> ! {
    exit(13)
}
