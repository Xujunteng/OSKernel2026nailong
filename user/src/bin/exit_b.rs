//! B's explicit nonzero exit experiment; the parent must observe status 7.
//! Team addition, 2026-11-17; GPL-3.0-only; verified by make smoke-b on Windows/WSL2.
#![no_std]
#![no_main]

extern crate user_lib;

#[unsafe(no_mangle)]
pub fn main() -> i32 {
    let message = b"[b-child] exiting with 7\n";
    if user_lib::write(1, message) != message.len() as isize {
        return 1;
    }
    // sys_exit's existing ! return type panics if the kernel wrongly returns.
    user_lib::exit(7)
}
