//! Source: rCore-Tutorial-v3/ch5@a55bd5598a19cd5878af9bd8211540cff48dd4d1, GPL-3.0.
//! Imported/adapted 2026-11-17; modification details in THIRD_PARTY.md.
#![no_std]
#![no_main]

#[macro_use]
extern crate user_lib;
extern crate alloc;

use alloc::format;
use user_lib::{exec, fork, getpid, wait, write};

#[unsafe(no_mangle)]
pub fn main() -> i32 {
    println!("pid {}: parent start forking ...", getpid());
    let pid = fork();
    if pid == 0 {
        // child process
        let line = format!(
            "pid {}: forked child start execing hello_world app ... \n",
            getpid()
        );
        write(1, line.as_bytes());
        exec("hello_world\0");
        100
    } else {
        // parent process
        let mut exit_code: i32 = 0;
        let line = format!("pid {}: ready waiting child ...\n", getpid());
        write(1, line.as_bytes());
        assert_eq!(pid, wait(&mut exit_code));
        assert_eq!(exit_code, 0);
        println!(
            "pid {}: got child info:: pid {}, exit code: {}",
            getpid(),
            pid,
            exit_code
        );
        0
    }
}
