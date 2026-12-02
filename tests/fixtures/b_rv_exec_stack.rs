// SPDX-License-Identifier: GPL-3.0-only
//! Exercise RV disk process stack limits, page protections and fork/exec.
#![no_std]
#![no_main]

use core::arch::{asm, global_asm};

const PAGE: usize = 4096;
const SMALL: usize = 32 * 1024;
const STACK: usize = 3;

global_asm!(
    ".section .text.entry",
    ".globl _start",
    "_start:",
    "mv a0, sp",
    "tail stack_main"
);

fn call(id: usize, args: [usize; 6]) -> isize {
    let rc;
    // SAFETY: this RV64 U-mode executable invokes the guest Linux ABI.
    unsafe {
        asm!("ecall", in("a7") id, inlateout("a0") args[0] => rc, in("a1") args[1],
             in("a2") args[2], in("a3") args[3], in("a4") args[4], in("a5") args[5], options(nostack));
    }
    rc
}

fn finish(code: usize) -> ! {
    call(94, [code, 0, 0, 0, 0, 0]);
    loop {
        core::hint::spin_loop();
    }
}

fn require(ok: bool, step: usize) {
    if !ok {
        finish(step);
    }
}

fn limits() -> [usize; 2] {
    let mut pair = [0; 2];
    require(
        call(163, [STACK, pair.as_mut_ptr() as usize, 0, 0, 0, 0]) == 0,
        1,
    );
    pair
}

fn write_byte(addr: usize, value: u8) {
    // SAFETY: intentional U-mode instruction to inspect guest page permissions.
    unsafe {
        asm!("sb {v}, 0({p})", v=in(reg) value as usize, p=in(reg) addr, options(nostack));
    }
}

fn read_byte(addr: usize) -> u8 {
    let byte: usize;
    // SAFETY: only called on pages whose writes have already succeeded.
    unsafe {
        asm!("lbu {v}, 0({p})", v=out(reg) byte, p=in(reg) addr, options(nostack));
    }
    byte as u8
}

fn child(f: impl FnOnce(), expected: i32, step: usize) {
    let pid = call(220, [17, 0, 0, 0, 0, 0]);
    if pid == 0 {
        f();
        finish(0);
    }
    let mut status = -1i32;
    require(
        pid > 0
            && call(260, [pid as usize, (&raw mut status) as usize, 0, 0, 0, 0]) == pid
            && status == expected,
        step,
    );
}

fn page_checks(top: usize, bytes: usize) {
    let bottom = top - bytes;
    // Touch every writable page except the live entry stack in the top page.
    for page in (bottom..top - PAGE).step_by(PAGE) {
        write_byte(page, 71);
    }
    require(read_byte(bottom) == 71, 2);
    require(call(226, [bottom, PAGE, 1, 0, 0, 0]) == 0, 3);
    child(|| write_byte(bottom, 85), 11, 4);
    require(call(226, [bottom, PAGE, 3, 0, 0, 0]) == 0, 5);
    write_byte(bottom, 92);
    child(
        || {
            write_byte(bottom, 107);
            require(read_byte(bottom) == 107, 6);
        },
        0,
        7,
    );
    require(read_byte(bottom) == 92, 8);
    child(|| write_byte(bottom - 1, 15), 11, 9);
}

#[unsafe(no_mangle)]
extern "C" fn stack_main(entry_sp: usize) -> ! {
    // SAFETY: user ELF entry SP references the initial argc word. This fixture
    // supplies only a short argv, so the initial frame fits in the top page.
    let argc = unsafe { (entry_sp as *const usize).read() };
    let top = entry_sp.div_ceil(PAGE) * PAGE;
    let [soft, hard] = limits();
    if argc == 2 {
        require(soft == SMALL && hard > SMALL, 10);
        page_checks(top, soft);
        let msg = b"RV default stack, fork isolation, mprotect, 32 KiB exec and guard verified\n";
        require(
            call(64, [1, msg.as_ptr() as usize, msg.len(), 0, 0, 0]) == msg.len() as isize,
            11,
        );
        finish(0);
    }
    require(
        argc == 1 && soft > 128 * 1024 && hard >= soft && soft.is_multiple_of(PAGE),
        12,
    );
    page_checks(top, soft);
    let reduced = [SMALL, hard];
    require(
        call(164, [STACK, reduced.as_ptr() as usize, 0, 0, 0, 0]) == 0,
        13,
    );
    let path = c"/b_rv_exec_stack";
    let argv = [path.as_ptr() as usize, c"small".as_ptr() as usize, 0];
    let envp = [0usize];
    call(
        221,
        [
            path.as_ptr() as usize,
            argv.as_ptr() as usize,
            envp.as_ptr() as usize,
            0,
            0,
            0,
        ],
    );
    finish(14);
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    finish(99)
}
