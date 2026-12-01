//! A parent sleeps in the timer-platform probe while its child runs in U-mode.
#![no_std]
#![no_main]

use user_lib::{fork, waitpid, write};

#[unsafe(no_mangle)]
pub fn main() -> i32 {
    let child = fork();
    if child == 0 {
        write(1, b"[rv-timer-test] busy-start\n");
        for _ in 0..5_000_000 {
            // SAFETY: this instruction has no effect other than taking time.
            unsafe { core::arch::asm!("nop", options(nomem, nostack)) };
        }
        write(1, b"[rv-timer-test] busy-end\n");
        return 0;
    }
    assert!(child > 0);
    let mut status = -1;
    assert_eq!(waitpid(child as usize, &mut status), child);
    assert_eq!(status, 0);
    0
}
