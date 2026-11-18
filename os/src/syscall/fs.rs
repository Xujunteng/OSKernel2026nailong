//! Source: rCore-Tutorial-v3/ch5@a55bd5598a19cd5878af9bd8211540cff48dd4d1, GPL-3.0.
//! Imported/adapted 2026-11-17; modification details in THIRD_PARTY.md.
//! File and filesystem-related syscalls
use crate::mm::{UserAccess, translated_byte_buffer, writable_user_byte};
use crate::sbi::{console_getchar, console_putchar};
use crate::task::{current_user_token, suspend_current_and_run_next};

const FD_STDIN: usize = 0;
const FD_STDOUT: usize = 1;
const EBADF: isize = -9;
const EFAULT: isize = -14;

pub fn sys_write(fd: usize, buf: *const u8, len: usize) -> isize {
    if fd != FD_STDOUT {
        return EBADF;
    }
    if len == 0 {
        return 0;
    }
    let Some(chunks) = translated_byte_buffer(current_user_token(), buf, len, UserAccess::Read)
    else {
        return EFAULT;
    };
    for (address, length) in chunks {
        for offset in 0..length {
            // SAFETY: A's helper validated the complete range. On this single
            // hart no task switch occurs between translation and output.
            let byte = unsafe { address.add(offset).read_volatile() };
            console_putchar(usize::from(byte));
        }
    }
    len as isize
}

pub fn sys_read(fd: usize, buf: *const u8, len: usize) -> isize {
    if fd != FD_STDIN {
        return EBADF;
    }
    if len == 0 {
        return 0;
    }
    // The console short-reads one byte. Validate a longer request in full
    // before polling, then resolve the byte afresh on each scheduler resume.
    if len > 1
        && translated_byte_buffer(current_user_token(), buf, len, UserAccess::Write).is_none()
    {
        return EFAULT;
    }
    loop {
        let Some(address) = writable_user_byte(current_user_token(), buf) else {
            return EFAULT;
        };
        let c = console_getchar();
        if c != usize::MAX {
            // SAFETY: just checked as writable, with no intervening scheduling point.
            unsafe { address.write_volatile(c as u8) };
            return 1;
        }
        suspend_current_and_run_next();
    }
}
