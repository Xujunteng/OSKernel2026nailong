//! Source: rCore-Tutorial-v3/ch5@a55bd5598a19cd5878af9bd8211540cff48dd4d1, GPL-3.0.
//! Imported/adapted 2026-11-17; modification details in THIRD_PARTY.md.
//! File and filesystem-related syscalls
use crate::mm::{UserAccess, translated_byte_buffer, writable_user_byte};
use crate::sbi::{console_getchar, console_putchar};
use crate::task::{current_user_token, suspend_current_and_run_next};

const FD_STDIN: usize = 0;
const FD_STDOUT: usize = 1;
const EFAULT: isize = -14;

pub fn sys_write(fd: usize, buf: *const u8, len: usize) -> isize {
    match fd {
        FD_STDOUT => {
            let Some(chunks) =
                translated_byte_buffer(current_user_token(), buf, len, UserAccess::Read)
            else {
                return EFAULT;
            };
            for (address, length) in chunks {
                for offset in 0..length {
                    // The whole range was checked and this path cannot schedule.
                    let byte = unsafe { address.add(offset).read_volatile() };
                    console_putchar(byte as usize);
                }
            }
            len as isize
        }
        _ => {
            panic!("Unsupported fd in sys_write!");
        }
    }
}

pub fn sys_read(fd: usize, buf: *const u8, len: usize) -> isize {
    match fd {
        FD_STDIN => {
            assert_eq!(len, 1, "Only support len = 1 in sys_read!");
            loop {
                let Some(address) = writable_user_byte(current_user_token(), buf) else {
                    return EFAULT;
                };
                let c = console_getchar();
                if c == usize::MAX {
                    suspend_current_and_run_next();
                    continue;
                }
                // The checked mapping is still current and the byte fits this page.
                unsafe { address.write_volatile(c as u8) };
                return 1;
            }
        }
        _ => {
            panic!("Unsupported fd in sys_read!");
        }
    }
}
