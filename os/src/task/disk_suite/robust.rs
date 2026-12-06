// SPDX-License-Identifier: GPL-3.0-only
//! RV64 Linux robust futex lists. Each thread registers its own userspace head.
use super::{RUN, TaskControlBlock, current_task};
use crate::mm::{copy_from_user, copy_to_user};
use crate::task::{current_user_token, manager};

// robust_list_head contains next, signed futex_offset and list_op_pending.
const HEAD_SIZE: usize = 3 * size_of::<usize>();
const LIST_LIMIT: usize = 2048;
const WAITERS: u32 = 1 << 31;
const OWNER_DIED: u32 = 1 << 30;
const TID_MASK: u32 = OWNER_DIED - 1;

pub(crate) fn set(head: usize, len: usize) -> isize {
    if len != HEAD_SIZE {
        return -22;
    }
    // The list belongs to userspace and may not be populated until after
    // registration. Validate its links only when consuming them.
    current_task().unwrap().inner_exclusive_access().robust_head = head;
    0
}

pub(crate) fn get(tid: i32, head_out: usize, len_out: usize) -> isize {
    let target = if tid == 0 {
        current_task()
    } else {
        // Disk-suite tasks share credentials. The supervisor is outside this
        // namespace, as with prlimit64.
        RUN.exclusive_access()
            .tasks()
            .find(|t| t.getpid() == tid as usize)
            .cloned()
    };
    let Some(target) = target else { return -3 };
    let head = target.inner_exclusive_access().robust_head;
    let token = current_user_token();
    // Linux writes the length first, including when the second copy faults.
    if copy_to_user(token, len_out as *mut u8, &HEAD_SIZE.to_ne_bytes()).is_none()
        || copy_to_user(token, head_out as *mut u8, &head.to_ne_bytes()).is_none()
    {
        return -14;
    }
    0
}

fn read<const N: usize>(token: usize, address: usize) -> Option<[u8; N]> {
    let mut bytes = [0; N];
    copy_from_user(token, address as *const u8, &mut bytes)?;
    Some(bytes)
}

fn release(
    task: &TaskControlBlock,
    token: usize,
    link: usize,
    offset: isize,
    pending: bool,
) -> Option<()> {
    if link & 1 != 0 {
        // PI links have a different kernel ownership protocol. The suite
        // implements ordinary FUTEX_WAIT/WAKE and has no PI lock state.
        return Some(());
    }
    let address = link.checked_add_signed(offset)?;
    if !address.is_multiple_of(4) {
        return None;
    }
    let value = u32::from_ne_bytes(read(token, address)?);
    let owner = value & TID_MASK;
    if owner == task.getpid() as u32 {
        // The suite runs on one hart. No task can run between this checked
        // read and write, so the owner's TID cannot change underneath us.
        let dead = (value & WAITERS) | OWNER_DIED;
        copy_to_user(token, address as *mut u8, &dead.to_ne_bytes())?;
        if value & WAITERS == 0 {
            return Some(());
        }
    } else if !(pending && owner == 0) {
        return Some(());
    }
    // A dying thread may have cleared a pending unlock's owner just before
    // waking a waiter. In that case wake without marking the word OWNER_DIED.
    // Linux robust exit uses a shared futex key, including for anonymous VM.
    let key = task
        .inner_exclusive_access()
        .memory_set
        .futex_key(address, false)
        .ok()?;
    manager::wake_futex(&key, 1, u32::MAX);
    Some(())
}

pub(super) fn cleanup(task: &TaskControlBlock) {
    let (token, head) = {
        let mut inner = task.inner_exclusive_access();
        let head = core::mem::take(&mut inner.robust_head);
        if head == 0 {
            return;
        }
        (inner.get_user_token(), head)
    };
    let Some(header) = read::<HEAD_SIZE>(token, head) else {
        return;
    };
    let (words, _) = header.as_chunks::<8>();
    let mut link = usize::from_ne_bytes(words[0]);
    let offset = isize::from_ne_bytes(words[1]);
    let pending = usize::from_ne_bytes(words[2]);
    for _ in 0..LIST_LIMIT {
        let node = link & !1;
        if node == head {
            break;
        }
        if node == 0 {
            return;
        }
        let next = read(token, node);
        if node != (pending & !1) && release(task, token, link, offset, false).is_none() {
            return;
        }
        let Some(next) = next else { return };
        link = usize::from_ne_bytes(next);
    }
    if pending & !1 != 0 {
        let _ = release(task, token, pending, offset, true);
    }
}
