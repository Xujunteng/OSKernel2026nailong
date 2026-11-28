// SPDX-License-Identifier: GPL-3.0-only
//! Read-only Linux syslog access to the same records emitted by kernel printk.
use crate::klog::KernelLog;
use crate::la::mm::USER_END;
use crate::la_user_cpu::UserMemory;
use crate::vfs::User;
use core::ptr::addr_of_mut;
use core::sync::atomic::{AtomicBool, Ordering};

const CAPACITY: usize = 16 * 1024;
static mut LOG: KernelLog<CAPACITY> = KernelLog::new();
static IN_USE: AtomicBool = AtomicBool::new(false);

fn with_log<R>(f: impl FnOnce(&mut KernelLog<CAPACITY>) -> R) -> Option<R> {
    // Single hart. A fatal exception may print while it interrupts a log
    // operation. Its serial output must still work without waiting on itself.
    if IN_USE.swap(true, Ordering::Acquire) {
        return None;
    }
    // SAFETY: the flag grants exclusive access. The closure never formats
    // or schedules, and no reference to LOG leaves this critical section.
    let value = f(unsafe { &mut *addr_of_mut!(LOG) });
    IN_USE.store(false, Ordering::Release);
    Some(value)
}

pub(super) fn append(bytes: &[u8]) {
    with_log(|log| log.append(bytes));
}

pub(super) fn syslog(action: i32, address: usize, len: i32) -> isize {
    match action {
        10 => return CAPACITY as isize, // SYSLOG_ACTION_SIZE_BUFFER
        3 => {}                         // SYSLOG_ACTION_READ_ALL (non-consuming)
        0..=9 => return -95,            // Streaming reads and console controls are unsupported.
        _ => return -22,
    }
    if address == 0 || len < 0 {
        return -22;
    }
    if len == 0 {
        return 0;
    }
    let len = len as usize;
    // access_ok on the requested range; only returned bytes need writable
    // backing. BusyBox can supply a buffer larger than the current history.
    if address.checked_add(len).is_none_or(|end| end > USER_END) {
        return -14;
    }
    with_log(|log| {
        let (first, second) = log.read_all(len);
        let count = first.len() + second.len();
        // Preflight the whole copy before exposing either half of a wrapped
        // snapshot. PLV3 cannot change its mappings while this hart copies.
        if !UserMemory::check(address, count, true) {
            return -14;
        }
        match UserMemory::store(address, first)
            .and_then(|()| UserMemory::store(address + first.len(), second))
        {
            Ok(()) => count as isize,
            Err(error) => error,
        }
    })
    .unwrap_or(-11)
}
