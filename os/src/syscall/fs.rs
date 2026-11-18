//! Source: rCore-Tutorial-v3/ch5@a55bd5598a19cd5878af9bd8211540cff48dd4d1, GPL-3.0.
//! Imported/adapted 2026-11-17; modification details in THIRD_PARTY.md.
//! File and filesystem-related syscalls
use crate::sbi::{console_getchar, console_putchar};
use crate::task::{current_task, suspend_current_and_run_next};

const FD_STDIN: usize = 0;
const FD_STDOUT: usize = 1;
const EBADF: isize = -9;
const EFAULT: isize = -14;

pub fn sys_write(fd: usize, addr: usize, len: usize) -> isize {
    if fd != FD_STDOUT {
        return EBADF;
    }
    if len == 0 {
        return 0;
    }
    let task = current_task().expect("write requires a current task");
    let inner = task.inner_exclusive_access();
    let result = inner.memory_set.read_user_buffer(addr, len, |chunk| {
        for &byte in chunk {
            console_putchar(usize::from(byte));
        }
    });
    match result {
        Ok(()) => len as isize,
        Err(_) => EFAULT,
    }
}

pub fn sys_read(fd: usize, addr: usize, len: usize) -> isize {
    if fd != FD_STDIN {
        return EBADF;
    }
    if len == 0 {
        return 0;
    }
    let task = current_task().expect("read requires a current task");
    // Reject a bad destination before waiting for or consuming a console byte.
    if task
        .inner_exclusive_access()
        .memory_set
        .check_user_write(addr, len)
        .is_err()
    {
        return EFAULT;
    }
    // The console returns one byte per successful read. No address-space borrow
    // or reference into a user page survives a scheduling point.
    let byte = loop {
        let input = console_getchar();
        if input != usize::MAX {
            break input as u8;
        }
        suspend_current_and_run_next();
    };
    let mut inner = task.inner_exclusive_access();
    match inner.memory_set.put_user_byte(addr, byte) {
        Ok(()) => 1,
        Err(_) => EFAULT,
    }
}
