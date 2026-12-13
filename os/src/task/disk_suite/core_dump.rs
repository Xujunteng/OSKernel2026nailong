// SPDX-License-Identifier: GPL-3.0-only
//! Capture the dying RISC-V thread before its registers or pages are released.
use super::{current_task, disk, parent_pid};
use crate::config::PAGE_SIZE;
use crate::linux_core::{ThreadNote, dumps_core};

pub(super) fn write_current(signo: usize) -> bool {
    if !dumps_core(signo as i32) {
        return false;
    }
    let task = current_task().expect("fatal signal in a running guest thread");
    let limit = task.resource_limits.core_soft();
    if limit < PAGE_SIZE || !super::current_leader().inner_exclusive_access().dumpable {
        return false;
    }
    let ppid = parent_pid() as usize;
    let image = {
        let inner = task.inner_exclusive_access();
        let token = inner.get_user_token();
        let cx = inner.get_trap_cx();
        // Linux RV64 user_regs_struct is PC followed by x1..x31.
        let mut regs = cx.x;
        regs[0] = cx.sepc;
        ThreadNote {
            machine: 243, // EM_RISCV
            signal: signo as i32,
            blocked: inner.signals.blocked,
            tid: task.getpid(),
            ppid,
            pgid: task.membership.pgid(),
            sid: task.membership.sid(),
            registers: &regs,
            sp: regs[2],
        }
        .encode(limit, PAGE_SIZE, |address, bytes| {
            crate::mm::copy_core_stack(token, address, bytes)
        })
    };
    image.is_some_and(|bytes| disk::write_core(&bytes).is_ok())
}
