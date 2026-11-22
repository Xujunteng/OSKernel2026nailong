//! Source: rCore-Tutorial-v3/ch5@a55bd5598a19cd5878af9bd8211540cff48dd4d1, GPL-3.0.
//! Imported/adapted 2026-11-17; modification details in THIRD_PARTY.md.
#![no_std]
#![no_main]

extern crate alloc;
extern crate user_lib;

use alloc::format;
use user_lib::{getpid, write};

#[unsafe(no_mangle)]
pub fn main() -> i32 {
    // One syscall keeps the PID and message together across task switches.
    let line = format!("pid {}: Hello world from user mode program!\n", getpid());
    write(1, line.as_bytes());
    0
}
