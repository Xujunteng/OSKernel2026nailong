// SPDX-License-Identifier: GPL-3.0-only
//! Inspect the raw Linux entry stack on initial launch and again after execve.
#![no_std]
#![no_main]

use core::arch::{asm, global_asm};

#[cfg(probe_fingerprints)]
#[path = "../../os/src/sha256.rs"]
mod sha256;

/// Publish a domain-separated commitment only from this disposable test ELF.
/// Identical samples at any of the four entries must have identical digests.
#[cfg(probe_fingerprints)]
fn report_fingerprint(sample: &[u8; 16]) {
    const DOMAIN: &[u8] = b"nailong exec-random probe v1\0";
    let mut input = [0u8; DOMAIN.len() + 16];
    input[..DOMAIN.len()].copy_from_slice(DOMAIN);
    input[DOMAIN.len()..].copy_from_slice(sample);
    let digest = sha256::digest(&input);
    const PREFIX: &[u8] = b"probe AT_RANDOM sha256 ";
    let mut line = [b'\n'; PREFIX.len() + 64 + 1];
    line[..PREFIX.len()].copy_from_slice(PREFIX);
    let alphabet = b"0123456789abcdef";
    for (pair, byte) in line[PREFIX.len()..].chunks_exact_mut(2).zip(digest) {
        pair[0] = alphabet[usize::from(byte >> 4)];
        pair[1] = alphabet[usize::from(byte & 15)];
    }
    check(
        sys(64, 1, line.as_ptr() as usize, line.len()) == line.len() as isize,
        23,
    );
}

const PATH: &[u8] = b"/exec-random\0";
const ARG0: &[u8] = b"second-image\0";
const ARG1: &[u8] = b"check-auxv\0";
const ENV: &[u8] = b"PROBE_STAGE=exec\0";
const SAVED_FD: usize = 8;

#[cfg(target_arch = "riscv64")]
global_asm!(".globl _start", "_start:", "mv a0, sp", "tail inspect");

#[cfg(target_arch = "loongarch64")]
global_asm!(".globl _start", "_start:", "move $a0, $sp", "b inspect");

fn sys(id: usize, a: usize, b: usize, c: usize) -> isize {
    let result;
    // SAFETY: the fixture supplies the Linux syscall ABI and live buffers.
    unsafe {
        #[cfg(target_arch = "riscv64")]
        asm!("ecall", in("a7") id, inlateout("a0") a => result,
             in("a1") b, in("a2") c, options(nostack));
        #[cfg(target_arch = "loongarch64")]
        asm!("syscall 0", in("$a7") id, inlateout("$a0") a => result,
             in("$a1") b, in("$a2") c, options(nostack));
    }
    result
}

fn exit(status: usize) -> ! {
    sys(93, status, 0, 0);
    loop {
        core::hint::spin_loop();
    }
}

fn check(condition: bool, status: usize) {
    if !condition {
        exit(status);
    }
}

fn matches_string(address: usize, expected: &[u8]) -> bool {
    address != 0
        && expected.iter().enumerate().all(|(i, &byte)| {
            // SAFETY: the kernel provides the pointed-to NUL-terminated entry strings.
            unsafe { (address as *const u8).add(i).read() == byte }
        })
}

#[unsafe(no_mangle)]
extern "C" fn inspect(stack: *const usize) -> ! {
    // SAFETY: _start passes the original sp, which addresses the Linux entry stack.
    let word = |index: usize| unsafe { stack.add(index).read() };
    check(stack.is_aligned() && stack as usize % 16 == 0, 1);
    let argc = word(0);
    check(matches!(argc, 1 | 2), 2);
    let first = argc == 1;
    check(matches_string(word(1), if first { PATH } else { ARG0 }), 3);
    check(word(1 + argc) == 0, 4);
    let mut cursor = 2 + argc;
    if !first {
        check(
            matches_string(word(2), ARG1) && matches_string(word(cursor), ENV),
            5,
        );
        cursor += 1;
    }
    check(word(cursor) == 0, 6);
    cursor += 1;
    let mut random = 0;
    let mut execfn = 0;
    let mut terminated = false;
    for _ in 0..32 {
        let key = word(cursor);
        let value = word(cursor + 1);
        match key {
            0 => {
                terminated = true;
                break;
            }
            25 => {
                check(random == 0 && value != 0, 7);
                random = value;
            }
            31 => execfn = value,
            _ => {}
        }
        cursor += 2;
    }
    check(terminated && random != 0 && matches_string(execfn, PATH), 8);
    // SAFETY: AT_RANDOM designates 16 readable bytes; alignment is unspecified.
    let bytes = unsafe { (random as *const [u8; 16]).read_unaligned() };
    check(bytes != [0; 16], 9);
    let pid = sys(172, 0, 0, 0);
    check(pid > 0, 10);
    if first {
        // Keep the first sample inside a pipe. Its contents never appear in
        // command-line arguments, the environment, or serial evidence.
        let mut fds = [-1i32; 2];
        check(sys(59, fds.as_mut_ptr() as usize, 0, 0) == 0, 11);
        let writer = fds[1] as usize;
        check(sys(64, writer, bytes.as_ptr() as usize, 16) == 16, 12);
        check(
            sys(64, writer, pid.to_ne_bytes().as_ptr() as usize, 8) == 8,
            13,
        );
        check(sys(57, writer, 0, 0) == 0, 14);
        if fds[0] as usize != SAVED_FD {
            check(
                sys(24, fds[0] as usize, SAVED_FD, 0) == SAVED_FD as isize,
                15,
            );
            check(sys(57, fds[0] as usize, 0, 0) == 0, 16);
        }
        let argv = [ARG0.as_ptr() as usize, ARG1.as_ptr() as usize, 0];
        let envp = [ENV.as_ptr() as usize, 0];
        sys(
            221,
            PATH.as_ptr() as usize,
            argv.as_ptr() as usize,
            envp.as_ptr() as usize,
        );
        exit(17);
    }
    let mut saved = [0u8; 16];
    let mut saved_pid = [0u8; 8];
    check(
        sys(63, SAVED_FD, saved.as_mut_ptr() as usize, saved.len()) == 16,
        18,
    );
    check(
        sys(
            63,
            SAVED_FD,
            saved_pid.as_mut_ptr() as usize,
            saved_pid.len(),
        ) == 8,
        19,
    );
    check(saved != bytes && pid == isize::from_ne_bytes(saved_pid), 20);
    #[cfg(probe_fingerprints)]
    {
        report_fingerprint(&saved);
        report_fingerprint(&bytes);
    }
    let msg = b"fresh 16-byte AT_RANDOM and argv/envp verified across execve\n";
    check(
        sys(64, 1, msg.as_ptr() as usize, msg.len()) == msg.len() as isize,
        21,
    );
    exit(0)
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo<'_>) -> ! {
    exit(22)
}
