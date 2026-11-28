// SPDX-License-Identifier: GPL-3.0-only
//! Single-hart adapter for Linux file syscalls in the RV disk profile.
use super::{
    BlockDevice, DISK, ext4,
    vfs::{FilePage, FilePages, FileState, User},
};
use crate::mm::{self, UserAccess, UserStringError};
use crate::sync::UPSafeCell;
use crate::task::{WaitQueue, current_user_token};
use crate::timer;
use lazy_static::lazy_static;
static mut FILE_PAGES: FilePages = FilePages::new();
// SAFETY: FILES exclusively owns the static page pool. Only this hart's boot
// runner and synchronous syscalls operate on FILES, with the user task stopped.
static FILES: UPSafeCell<FileState> =
    unsafe { UPSafeCell::new(FileState::new(&mut *core::ptr::addr_of_mut!(FILE_PAGES))) };

pub(crate) fn start_case(path: &str, workspace: Option<&'static str>) -> Result<(), ext4::Error> {
    let mut disk = DISK.exclusive_access();
    let mut fs = ext4::Ext4::open_quiet(disk.as_mut().ok_or(ext4::Error::Io)?)?;
    if !FileState::supports(&fs) {
        return Err(ext4::Error::UnsupportedLayout);
    }
    let node = fs.resolve(ext4::ROOT, path, true)?;
    if !node.is_directory() {
        return Err(ext4::Error::NotDirectory);
    }
    let mut files = FILES.exclusive_access();
    files
        .attach_rtc(&mut fs, read_rtc)
        .map_err(|_| ext4::Error::Io)?;
    files.start_case(node.inode, workspace);
    Ok(())
}

fn read_rtc() -> Option<[u8; 36]> {
    super::vfs::rtc::calendar_from_epoch(timer::realtime_ns() / 1_000_000_000)
}

fn with_files<T>(
    op: impl FnOnce(&mut FileState, &mut ext4::Ext4<'_, BlockDevice>) -> Result<T, isize>,
) -> Result<T, isize> {
    let mut disk = DISK.exclusive_access();
    let mut fs = ext4::Ext4::open_quiet(disk.as_mut().ok_or(-5isize)?).map_err(|_| -5isize)?;
    let mut files = FILES.exclusive_access();
    let task = crate::task::current_task().expect("running disk process");
    files.select_process(task.getpid())?;
    op(&mut files, &mut fs)
}

lazy_static! {
    static ref PIPE_WAITERS: WaitQueue = WaitQueue::new();
}

fn notify_pipe_change(before: u64, after: u64) {
    if before != after {
        while PIPE_WAITERS.wake_one() {}
    }
}

pub(crate) fn discard_file_waiters() {
    PIPE_WAITERS.clear();
}

pub(crate) fn file_syscall(id: usize, args: [usize; 6]) -> Option<isize> {
    FileState::handles(id).then(|| file_transfer(id, args).unwrap_or_else(|error| error))
}

fn file_transfer(id: usize, args: [usize; 6]) -> Result<isize, isize> {
    let [ptr, nfds, timeout, sigmask, ..] = args;
    let deadline = if id == 73 {
        let start = timer::get_time() as u128;
        FileState::poll_timeout::<UserMemory>(timeout, sigmask)?.map(|duration| {
            let ticks = (duration
                .as_nanos()
                .saturating_mul(timer::frequency() as u128))
            .div_ceil(1_000_000_000);
            start.saturating_add(ticks).min(usize::MAX as u128) as usize
        })
    } else {
        None
    };
    loop {
        let (result, before, after) = with_files(|files, fs| {
            let before = files.pipe_generation();
            let result = if id == 73 {
                let expired = deadline.is_some_and(|end| timer::get_time() >= end);
                files
                    .poll_ready::<UserMemory>(ptr, nfds, expired)?
                    .map(|count| count as isize)
            } else {
                files.syscall_may_block::<UserMemory, _>(fs, id, args)
            };
            Ok((result, before, files.pipe_generation()))
        })?;
        notify_pipe_change(before, after);
        if let Some(value) = result {
            return Ok(value);
        }
        // All VFS and disk borrows ended above. A checks and enqueues on the
        // same hart with interrupts masked, then we rescan after waking.
        PIPE_WAITERS.park_if_until(deadline, || {
            FILES.exclusive_access().pipe_generation() == after
        });
    }
}

pub(crate) fn fork_files(parent: usize, child: usize) -> Result<(), isize> {
    FILES.exclusive_access().fork_process(parent, child)
}

pub(crate) fn exit_files(pid: usize) {
    let mut files = FILES.exclusive_access();
    let before = files.pipe_generation();
    files.exit_process(pid);
    let after = files.pipe_generation();
    drop(files);
    notify_pipe_change(before, after);
}

pub(crate) fn read_exec(path: &str, output: &mut [u8]) -> Result<usize, isize> {
    with_files(|files, fs| files.read_exec(fs, path, output))
}

pub(crate) fn close_on_exec() {
    // read_exec selected this PID and the syscall has not scheduled another task.
    let mut files = FILES.exclusive_access();
    let before = files.pipe_generation();
    files.close_on_exec();
    let after = files.pipe_generation();
    drop(files);
    notify_pipe_change(before, after);
}

pub(crate) fn load_user_bytes(address: usize, output: &mut [u8]) -> Result<(), isize> {
    UserMemory::load(address, output)
}

/// Owns one pin on the VFS backing page, independently of the fd's lifetime.
pub(crate) struct PinnedFilePage(FilePage);

impl PinnedFilePage {
    /// Keep disk and file-table lookups outside the per-page loop. The caller
    /// owns any pages accepted before an error and drops them after we return.
    pub(crate) fn pin_range(
        fd: usize,
        offset: usize,
        count: usize,
        writable: bool,
        mut accept: impl FnMut(Self),
    ) -> Result<(), isize> {
        with_files(|files, fs| {
            for index in 0..count {
                let page = files.map_file_page(
                    fs,
                    fd,
                    offset + index * crate::config::PAGE_SIZE,
                    writable,
                )?;
                accept(Self(page));
            }
            Ok(())
        })
    }

    pub(crate) fn ppn(&self) -> mm::PhysPageNum {
        // RV directly maps the kernel's static RAM and read-only page caches.
        mm::PhysAddr::from(self.0.address()).into()
    }
}

impl Clone for PinnedFilePage {
    fn clone(&self) -> Self {
        FILES.exclusive_access().retain_file_page(self.0);
        Self(self.0)
    }
}

impl Drop for PinnedFilePage {
    fn drop(&mut self) {
        FILES.exclusive_access().release_file_page(self.0);
    }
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

    fn realtime() -> Option<(i64, u32)> {
        let now = timer::realtime_ns();
        Some(((now / 1_000_000_000) as i64, (now % 1_000_000_000) as u32))
    }

    fn console_write(bytes: &[u8]) {
        for &byte in bytes {
            crate::sbi::console_putchar(usize::from(byte));
        }
    }
}
