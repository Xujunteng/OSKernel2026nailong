//! Serial parent process for B's two small user programs.
//! This is a teaching regression, not an official contest test result.
//! Team addition, 2026-11-17; GPL-3.0-only; verified by make smoke-b on Windows/WSL2.
#![no_std]
#![no_main]

#[macro_use]
extern crate user_lib;

use user_lib::{exec, fork, waitpid};

#[unsafe(no_mangle)]
pub fn main() -> i32 {
    let cases = [("hello_b", "hello_b\0", 0), ("exit_b", "exit_b\0", 7)];
    for (name, executable, expected_status) in cases {
        let child = fork();
        if child < 0 {
            println!("[b-user] FAIL: fork {}", name);
            return 1;
        }
        if child == 0 {
            exec(executable);
            // Successful exec replaces this program and never reaches here.
            return 127;
        }

        let mut status = -1;
        let reaped = waitpid(child as usize, &mut status);
        if reaped != child || status != expected_status {
            println!(
                "[b-user] FAIL: {} child={} reaped={} status={}",
                name, child, reaped, status
            );
            return 1;
        }
        println!("[b-user] reaped {} pid={} exit={}", name, reaped, status);
    }
    println!("[b-user] all cases passed");
    0
}
