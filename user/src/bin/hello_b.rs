//! B's write/return experiment, using the existing rCore ch5 user library.
//! Team addition, 2026-11-17; GPL-3.0-only; verified by make smoke-b on Windows/WSL2.
#![no_std]
#![no_main]

extern crate user_lib;

// Pass ABI addresses directly without fabricating a Rust reference to invalid memory.
fn raw_io(number: usize, fd: usize, address: usize, length: usize) -> isize {
    let result: isize;
    unsafe {
        core::arch::asm!(
            "ecall",
            inlateout("a0") fd => result,
            in("a1") address,
            in("a2") length,
            in("a7") number,
        );
    }
    result
}

#[unsafe(no_mangle)]
pub fn main() -> i32 {
    let first = b"[b-child] first write\n";
    if user_lib::write(1, first) != first.len() as isize {
        return 1;
    }

    // Reaching the second call requires the first syscall to return to U-mode.
    let second = b"[b-child] second write\n";
    if user_lib::write(1, second) != second.len() as isize {
        return 2;
    }

    const READ: usize = 63;
    const WRITE: usize = 64;
    const EFAULT: isize = -14;
    let read_error = raw_io(READ, 0, 0, 1);
    let write_error = raw_io(WRITE, 1, 0, 1);
    let empty_read = raw_io(READ, 0, 0, 0);
    let empty_write = raw_io(WRITE, 1, 0, 0);
    // The same .rodata previously accepted as a write source is read-only.
    let readonly_read = raw_io(READ, 0, first.as_ptr() as usize, first.len());
    user_lib::println!(
        "[b-child] buffers null_read={} null_write={} empty_read={} empty_write={} readonly_read={}",
        read_error,
        write_error,
        empty_read,
        empty_write,
        readonly_read
    );
    if (
        read_error,
        write_error,
        empty_read,
        empty_write,
        readonly_read,
    ) != (EFAULT, EFAULT, 0, 0, EFAULT)
    {
        return 3;
    }

    // The existing user entry point calls exit(main()), so this becomes exit(0).
    0
}
