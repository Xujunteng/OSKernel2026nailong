// SPDX-License-Identifier: GPL-3.0-only
//! ELF64 core for the faulting LoongArch thread: registers and its current stack page.
extern crate alloc;
use self::alloc::vec::Vec;
use super::{PAGE_SIZE, Task, User, UserMemory};

const ELF_HEADER: usize = 64;
const PROGRAM_HEADER: usize = 56;
const NOTE_OFFSET: usize = ELF_HEADER + 2 * PROGRAM_HEADER;
const NOTE_HEADER_AND_NAME: usize = 20; // Elf64_Nhdr and "CORE\0" padded to 4 bytes.
const PRSTATUS_SIZE: usize = 480;
const STACK_OFFSET: usize = NOTE_OFFSET + NOTE_HEADER_AND_NAME + PRSTATUS_SIZE;

fn put32(out: &mut [u8], offset: usize, value: u32) {
    out[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
}

fn put64(out: &mut [u8], offset: usize, value: usize) {
    out[offset..offset + 8].copy_from_slice(&value.to_le_bytes());
}

fn prstatus(out: &mut [u8], thread: &Task, leader: &Task, signal: i32) {
    // Linux v6.12 include/linux/elfcore.h and arch/loongarch/include/uapi/asm/ptrace.h.
    // The LP64 prefix is 112 bytes, followed by 45 register words and pr_fpvalid.
    put32(out, 0, signal as u32);
    out[12..14].copy_from_slice(&(signal as i16).to_le_bytes());
    out[24..32].copy_from_slice(&thread.signals.blocked.to_le_bytes());
    put32(out, 32, thread.id.pid as u32);
    put32(out, 36, leader.id.parent_pid as u32);
    put32(out, 40, leader.pgid as u32);
    put32(out, 44, leader.sid as u32);
    let gregs = &mut out[112..112 + 45 * 8];
    for (index, reg) in thread.context.regs.iter().enumerate() {
        put64(gregs, index * 8, *reg);
    }
    // Slot 33 is ERA (user PC). The trap frame does not expose the original
    // syscall argument or a validated user fault address; leave those slots zero.
    put64(gregs, 33 * 8, thread.context.pc);
}

/// Called while the dying task's address space is still active. Its SP may use
/// the main stack or a user-created thread stack. Only read the page covering SP.
pub(super) fn encode(thread: &Task, leader: &Task, signal: i32) -> Option<Vec<u8>> {
    let limit = leader.limits.core.soft;
    if limit < PAGE_SIZE {
        return None; // Linux ELF minimum coredump size is one guest page.
    }
    let len = limit.min(STACK_OFFSET + PAGE_SIZE);
    let stack_len = len - STACK_OFFSET;
    let sp = thread.context.regs[3];
    let page_end = (sp & !(PAGE_SIZE - 1)).checked_add(PAGE_SIZE)?;
    // Prefer the live frames above SP. Include earlier bytes from the same
    // page when SP is near its top. This keeps SP inside the recorded range.
    let stack_addr = sp.min(page_end - stack_len);
    let mut image = Vec::new();
    image.try_reserve_exact(len).ok()?;
    image.resize(len, 0);
    UserMemory::load(stack_addr, &mut image[STACK_OFFSET..]).ok()?;

    image[..7].copy_from_slice(b"\x7fELF\x02\x01\x01");
    image[16..18].copy_from_slice(&4u16.to_le_bytes()); // ET_CORE
    image[18..20].copy_from_slice(&258u16.to_le_bytes()); // EM_LOONGARCH
    put32(&mut image, 20, 1); // EV_CURRENT
    put64(&mut image, 32, ELF_HEADER);
    image[52..54].copy_from_slice(&(ELF_HEADER as u16).to_le_bytes());
    image[54..56].copy_from_slice(&(PROGRAM_HEADER as u16).to_le_bytes());
    image[56..58].copy_from_slice(&2u16.to_le_bytes());

    let note = &mut image[ELF_HEADER..ELF_HEADER + PROGRAM_HEADER];
    put32(note, 0, 4); // PT_NOTE
    put64(note, 8, NOTE_OFFSET);
    put64(note, 32, NOTE_HEADER_AND_NAME + PRSTATUS_SIZE);
    put64(note, 48, 4);
    let load = &mut image[ELF_HEADER + PROGRAM_HEADER..NOTE_OFFSET];
    put32(load, 0, 1); // PT_LOAD
    let writable = UserMemory::check(stack_addr, stack_len, true);
    put32(load, 4, if writable { 6 } else { 4 }); // PF_R and optionally PF_W
    put64(load, 8, STACK_OFFSET);
    put64(load, 16, stack_addr);
    put64(load, 32, stack_len);
    put64(load, 40, stack_len);
    put64(load, 48, 1); // An unaligned excerpt can fit beside the note within a page limit.

    let note = &mut image[NOTE_OFFSET..STACK_OFFSET];
    put32(note, 0, 5);
    put32(note, 4, PRSTATUS_SIZE as u32);
    put32(note, 8, 1); // NT_PRSTATUS
    note[12..17].copy_from_slice(b"CORE\0");
    prstatus(&mut note[NOTE_HEADER_AND_NAME..], thread, leader, signal);
    Some(image)
}
