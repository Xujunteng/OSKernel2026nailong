//! B's write/return experiment, using the existing rCore ch5 user library.
//! Team addition, 2026-11-17; GPL-3.0-only; verified by make smoke-b on Windows/WSL2.
#![no_std]
#![no_main]

extern crate user_lib;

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

    // The existing user entry point calls exit(main()), so this becomes exit(0).
    0
}
