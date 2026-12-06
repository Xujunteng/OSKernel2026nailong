// SPDX-License-Identifier: GPL-3.0-only
//! LoongArch ELF core register set for the terminating thread.
use super::{PAGE_SIZE, Task, User, UserMemory};
use crate::linux_core::ThreadNote;
use alloc::vec::Vec;

pub(super) fn encode(thread: &Task, leader: &Task, signal: i32) -> Option<Vec<u8>> {
    let mut registers = [0; 45];
    registers[..32].copy_from_slice(&thread.context.regs);
    registers[33] = thread.context.pc; // ERA in the Linux LoongArch gregset
    ThreadNote {
        machine: 258, // EM_LOONGARCH
        signal,
        blocked: thread.signals.blocked,
        tid: thread.id.pid,
        ppid: leader.id.parent_pid,
        pgid: leader.pgid as usize,
        sid: leader.sid as usize,
        registers: &registers,
        sp: thread.context.regs[3],
    }
    .encode(leader.limits.core.soft, PAGE_SIZE, |address, bytes| {
        UserMemory::load(address, bytes).ok()?;
        Some(if UserMemory::check(address, bytes.len(), true) {
            6
        } else {
            4
        })
    })
}
