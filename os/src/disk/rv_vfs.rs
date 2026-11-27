// SPDX-License-Identifier: GPL-3.0-only
//! Single-hart adapter for Linux file syscalls in the RV disk profile.
use super::{
    DISK, ext4,
    vfs::{FileState, User},
};
use crate::mm::{self, UserAccess, UserStringError};
use crate::sync::UPSafeCell;
use crate::task::current_user_token;
// SAFETY: only this hart's boot runner and synchronous syscalls access FILES.
static FILES: UPSafeCell<FileState> = unsafe { UPSafeCell::new(FileState::new()) };

pub(crate) fn set_cwd(path: &str) -> Result<(), ext4::Error> {
    let mut disk = DISK.exclusive_access();
    let mut fs = ext4::Ext4::open_quiet(disk.as_mut().ok_or(ext4::Error::Io)?)?;
    if !FileState::supports(&fs) {
        return Err(ext4::Error::UnsupportedLayout);
    }
    let node = fs.resolve(ext4::ROOT, path, true)?;
    if !node.is_directory() {
        return Err(ext4::Error::NotDirectory);
    }
    FILES.exclusive_access().reset(node.inode);
    Ok(())
}

pub(crate) fn file_syscall(id: usize, args: [usize; 6]) -> Option<isize> {
    FileState::handles(id).then(|| {
        let mut disk = DISK.exclusive_access();
        let Some(device) = disk.as_mut() else {
            return -5;
        };
        let Ok(mut fs) = ext4::Ext4::open_quiet(device) else {
            return -5;
        };
        let mut files = FILES.exclusive_access();
        let task = crate::task::current_task().expect("running disk process");
        if let Err(error) = files.select_process(task.getpid()) {
            return error;
        }
        files.syscall::<UserMemory, _>(&mut fs, id, args)
    })
}

pub(crate) fn fork_files(parent: usize, child: usize) -> Result<(), isize> {
    FILES.exclusive_access().fork_process(parent, child)
}

pub(crate) fn exit_files(pid: usize) {
    FILES.exclusive_access().exit_process(pid);
}

struct UserMemory;

impl User for UserMemory {
    fn check(address: usize, len: usize, write: bool) -> bool {
        let access = if write {
            UserAccess::Write
        } else {
            UserAccess::Read
        };
        mm::translated_byte_buffer(current_user_token(), address as *const u8, len, access)
            .is_some()
    }

    fn load(address: usize, mut output: &mut [u8]) -> Result<(), isize> {
        let chunks = mm::translated_byte_buffer(
            current_user_token(),
            address as *const u8,
            output.len(),
            UserAccess::Read,
        )
        .ok_or(-14isize)?;
        for (source, count) in chunks {
            let (part, rest) = output.split_at_mut(count);
            // SAFETY: the whole input was checked for readability and the active
            // mappings cannot change during a synchronous, non-scheduling syscall.
            unsafe { core::ptr::copy_nonoverlapping(source, part.as_mut_ptr(), count) };
            output = rest;
        }
        Ok(())
    }

    fn store(address: usize, input: &[u8]) -> Result<(), isize> {
        mm::copy_to_user(current_user_token(), address as *mut u8, input).ok_or(-14isize)
    }

    fn path(address: usize, output: &mut [u8]) -> Result<&str, isize> {
        let bytes = mm::read_user_c_string(current_user_token(), address as *const u8, output)
            .map_err(|error| match error {
                UserStringError::Fault => -14isize,
                UserStringError::TooLong => -36,
            })?;
        core::str::from_utf8(bytes).map_err(|_| -22)
    }

    fn console_write(bytes: &[u8]) {
        for &byte in bytes {
            crate::sbi::console_putchar(usize::from(byte));
        }
    }
}
