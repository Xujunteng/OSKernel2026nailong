// SPDX-License-Identifier: GPL-3.0-only
//! Raw syscall regression on a synthetic filesystem. No account files required.
#![no_std]
#![no_main]

use core::arch::{asm, global_asm};
use core::sync::atomic::{AtomicUsize, Ordering::SeqCst};

const KEEP: usize = usize::MAX;
const CWD: usize = -100isize as usize;
static DONE: AtomicUsize = AtomicUsize::new(0);

#[cfg(target_arch = "riscv64")]
global_asm!(
    ".globl _start",
    "_start:",
    "mv a0, sp",
    "tail inspect",
    ".globl spawn",
    "spawn:",
    "li a7, 220",
    "ecall",
    "beqz a0, worker",
    "ret"
);

#[cfg(target_arch = "loongarch64")]
global_asm!(
    ".globl _start",
    "_start:",
    "move $a0, $sp",
    "b inspect",
    ".globl spawn",
    "spawn:",
    "li.d $a7, 220",
    "syscall 0",
    "beqz $a0, worker",
    "jr $ra"
);

unsafe extern "C" {
    fn spawn(flags: usize, stack: usize, ptid: usize, fourth: usize, fifth: usize) -> isize;
}

fn sys(id: usize, [a, b, c, d, e, f]: [usize; 6]) -> isize {
    let result;
    // SAFETY: this fixture invokes the target Linux syscall ABI with explicit
    // pointer arguments. Intentionally invalid pointers test kernel validation.
    unsafe {
        #[cfg(target_arch = "riscv64")]
        asm!("ecall", in("a7") id, inlateout("a0") a => result,
             in("a1") b, in("a2") c, in("a3") d, in("a4") e, in("a5") f,
             options(nostack));
        #[cfg(target_arch = "loongarch64")]
        asm!("syscall 0", in("$a7") id, inlateout("$a0") a => result,
             in("$a1") b, in("$a2") c, in("$a3") d, in("$a4") e, in("$a5") f,
             options(nostack));
    }
    result
}

fn finish(code: usize) -> ! {
    sys(93, [code, 0, 0, 0, 0, 0]);
    loop {
        core::hint::spin_loop();
    }
}

fn line(message: &[u8]) {
    sys(64, [1, message.as_ptr() as usize, message.len(), 0, 0, 0]);
}

fn check(ok: bool, step: usize) {
    if !ok {
        line(b"B_CREDENTIALS_FAIL\n");
        sys(94, [step, 0, 0, 0, 0, 0]);
        finish(step);
    }
}

fn call(id: usize, a: usize, b: usize, c: usize) -> isize {
    sys(id, [a, b, c, 0, 0, 0])
}

fn get(id: usize) -> isize {
    call(id, 0, 0, 0)
}

fn res(id: usize) -> [u32; 3] {
    let mut out = [0u32; 3];
    let ptr = out.as_mut_ptr() as usize;
    check(call(id, ptr, ptr + 4, ptr + 8) == 0, 10);
    out
}

fn check_vfs_caps() {
    const ADMIN: u32 = 1 << 21;
    const MKNOD: u32 = 1 << 27;
    let header = [0x20080522u32, 0];
    let h = header.as_ptr() as usize;
    let read = || {
        let mut data = [0u32; 6];
        check(call(90, h, data.as_mut_ptr() as usize, 0) == 0, 60);
        data
    };
    let initial = read();
    check(initial[0] & (ADMIN | MKNOD) == ADMIN | MKNOD, 61);
    let effective = |bits: u32| {
        let mut data = initial;
        data[0] = bits;
        check(
            call(91, h, data.as_ptr() as usize, 0) == 0 && read() == data,
            62,
        );
    };
    let node = |path: &core::ffi::CStr, kind: usize, dev: usize| {
        sys(33, [CWD, path.as_ptr() as usize, kind | 0o600, dev, 0, 0])
    };
    let dir = c"/tmp/cap-mount".as_ptr() as usize;
    let mount = || call(40, 0, dir, c"tmpfs".as_ptr() as usize);
    check(call(34, CWD, dir, 0o755) == 0, 63);
    // Exercise each bit independently while the caller is still UID 0.
    effective(MKNOD);
    check(mount() == -1, 64);
    check(node(c"/tmp/test-char", 0o020000, 0x103) == 0, 65);
    check(node(c"/tmp/test-block", 0o060000, 0x801) == 0, 66);
    effective(ADMIN);
    check(mount() == 0, 67);
    check(node(c"/tmp/denied-char", 0o020000, 0x103) == -1, 68);
    check(node(c"/tmp/denied-block", 0o060000, 0x801) == -1, 69);
    effective(0);
    check(call(39, dir, 0, 0) == -1, 70);
    check(node(c"/tmp/test-fifo", 0o010000, 0) == 0, 71);
    effective(ADMIN);
    check(call(39, dir, 0, 0) == 0, 72);
    effective(initial[0]);
    line(b"B_MOUNT_NODE_CAPS_PASS\n");
    // A filesystem identity change drops MKNOD only from the effective set.
    check(
        call(151, 1001, 0, 0) == 0 && call(151, KEEP, 0, 0) == 1001,
        73,
    );
    let changed = read();
    let denied = node(c"/tmp/fsuid-char", 0o020000, 0x103);
    if changed[0] & MKNOD != 0 && denied == 0 {
        line(b"B_FSUID_RETAINED_MKNOD_CREATED_NODE\n");
    }
    check(
        changed[0] & (ADMIN | MKNOD) == ADMIN && changed[1] == initial[1],
        74,
    );
    check(denied == -1, 75);
    check(call(151, 0, 0, 0) == 1001 && read() == initial, 76);
    check(node(c"/tmp/fsuid-char", 0o020000, 0x103) == 0, 77);
    line(b"B_FSUID_CAPS_PASS\n");
}

fn check_status() {
    let fd = call(56, CWD, c"/proc/self/status".as_ptr() as usize, 0);
    check(fd >= 0, 11);
    let mut bytes = [0u8; 512];
    let n = call(63, fd as usize, bytes.as_mut_ptr() as usize, bytes.len());
    check(n > 0 && n as usize <= bytes.len(), 12);
    let contains = |line: &[u8]| bytes[..n as usize].windows(line.len()).any(|s| s == line);
    check(contains(b"Uid:\t0\t1001\t0\t1001\n"), 13);
    check(contains(b"Gid:\t0\t2001\t0\t2001\n"), 14);
    check(contains(b"Groups:\t7 42 "), 15);
    check(contains(b"CapEff:\t0000000000000000\n"), 16);
    check(call(57, fd as usize, 0, 0) == 0, 17);
}

#[unsafe(no_mangle)]
extern "C" fn worker() -> ! {
    check(get(175) == 1001 && get(177) == 2001, 18);
    check(call(167, 3, 0, 0) == 1, 52);
    check(call(147, KEEP, 0, KEEP) == 0 && get(175) == 0, 19);
    DONE.store(1, SeqCst);
    finish(0)
}

fn after_exec(stack: *const usize) -> ! {
    // SAFETY: argv has two entries and envp is empty. Look only in the auxv.
    let mut cursor = 5;
    let mut aux = [KEEP; 5];
    while cursor < 80 {
        let key = unsafe { stack.add(cursor).read() };
        if key == 0 {
            break;
        }
        let value = unsafe { stack.add(cursor + 1).read() };
        match key {
            11..=14 => aux[key - 11] = value,
            23 => aux[4] = value,
            _ => {}
        }
        cursor += 2;
    }
    check(aux == [0, 1001, 0, 2001, 1], 20);
    check(call(167, 3, 0, 0) == 0, 53);
    check(
        res(148) == [0, 1001, 1001] && res(150) == [0, 2001, 2001],
        21,
    );
    check(
        call(151, KEEP, 0, 0) == 1001 && call(152, KEEP, 0, 0) == 2001,
        22,
    );
    check(get(158) == 2, 23);
    check(call(147, KEEP, 0, KEEP) == 0, 24);
    check(call(144, 3001, 0, 0) == 0 && call(146, 3002, 0, 0) == 0, 25);
    check(
        call(146, 0, 0, 0) == -1 && call(144, 0, 0, 0) == -1 && get(159) == -1,
        26,
    );
    check(
        call(151, 0, 0, 0) == 3002 && call(151, KEEP, 0, 0) == 3002,
        27,
    );
    line(b"B_CREDENTIALS_PASS\n");
    finish(0)
}

#[unsafe(no_mangle)]
extern "C" fn inspect(stack: *const usize) -> ! {
    // SAFETY: _start supplied the initial stack pointer, starting with argc.
    if unsafe { stack.read() } == 2 {
        after_exec(stack);
    }
    check_vfs_caps();
    check((174..=177).all(|id| get(id) == 0), 30);
    check(
        call(148, 0, 0, 0) == -14 && call(146, KEEP, 0, 0) == -22,
        31,
    );
    let groups = [42u32, 7];
    check(call(159, 2, groups.as_ptr() as usize, 0) == 0, 32);
    let mut out = [0u32; 2];
    check(
        call(158, 2, out.as_mut_ptr() as usize, 0) == 2 && out == [7, 42],
        33,
    );
    check(call(159, 2, 0, 0) == -14 && get(158) == 2, 34);
    let path = c"/private".as_ptr() as usize;
    let fd = sys(56, [CWD, path, 0o102, 0o600, 0, 0]);
    check(fd >= 0 && call(57, fd as usize, 0, 0) == 0, 35);
    check(
        call(149, KEEP, 2001, KEEP) == 0 && call(147, KEEP, 1001, KEEP) == 0,
        36,
    );
    check(res(148) == [0, 1001, 0] && res(150) == [0, 2001, 0], 37);
    check(
        call(48, CWD, path, 4) == 0 && sys(439, [CWD, path, 4, 0x200, 0, 0]) == -13,
        38,
    );
    check_status();
    check(call(167, 3, 0, 0) == 0 && call(167, 4, 2, 0) == -22, 54);
    check(call(167, 4, 1, 0) == 0, 55);
    let mut header = [0x20080522u32, 0];
    let mut caps = [0u32; 6];
    let h = header.as_mut_ptr() as usize;
    let d = caps.as_mut_ptr() as usize;
    check(
        call(90, h, d, 0) == 0 && caps[0] == 0 && caps[1] & (1 << 18) != 0,
        39,
    );
    caps[0] = caps[1] | (1 << 31);
    check(call(91, h, caps.as_ptr() as usize, 0) == -1, 40);
    let child = call(220, 17, 0, 0);
    check(child >= 0, 41);
    if child == 0 {
        check(get(175) == 1001 && get(158) == 2, 42);
        check(call(145, KEEP, 0, 0) == 0 && call(143, KEEP, 0, 0) == 0, 43);
        check(get(159) == 0 && get(158) == 0, 44);
        finish(0);
    }
    let mut status = -1i32;
    check(
        call(260, child as usize, (&raw mut status) as usize, 0) == child && status == 0,
        45,
    );
    check(get(175) == 1001 && get(177) == 2001 && get(158) == 2, 46);
    let mem = sys(222, [0, 16384, 3, 0x22, KEEP, 0]);
    check(mem > 0, 47);
    // SAFETY: the new thread has a private aligned stack and no tid/tls pointers.
    check(
        unsafe { spawn(0x10f00, mem as usize + 16384, 0, 0, 0) } > 0,
        48,
    );
    while DONE.load(SeqCst) == 0 {
        get(124);
    }
    check(get(175) == 1001, 49);
    check(call(167, 3, 0, 0) == 0, 56);
    check(call(167, 4, 1, 0) == 0, 57);
    let name = c"/b_credentials_probe".as_ptr() as usize;
    let argv = [name, name, 0];
    let env = [0usize];
    check(
        call(
            221,
            c"/absent".as_ptr() as usize,
            argv.as_ptr() as usize,
            env.as_ptr() as usize,
        ) == -2
            && res(148) == [0, 1001, 0],
        50,
    );
    call(221, name, argv.as_ptr() as usize, env.as_ptr() as usize);
    finish(51)
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo<'_>) -> ! {
    finish(99)
}
