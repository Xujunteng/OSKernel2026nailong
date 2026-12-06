// SPDX-License-Identifier: GPL-3.0-only
//! Bounded ELF64 core for the terminating thread. The register order and stack
//! permissions come from the port. Both ports use the Linux LP64 note layout.
use alloc::vec::Vec;

const ELF_HEADER: usize = 64;
const PROGRAM_HEADER: usize = 56;
const NOTE_OFFSET: usize = ELF_HEADER + 2 * PROGRAM_HEADER;
const NOTE_HEADER_AND_NAME: usize = 20; // Elf64_Nhdr and "CORE\0" padded to 4 bytes.
const PRSTATUS_REGS: usize = 112; // sizeof(struct elf_prstatus_common) on LP64

fn put32(out: &mut [u8], offset: usize, value: u32) {
    out[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
}

fn put64(out: &mut [u8], offset: usize, value: usize) {
    out[offset..offset + 8].copy_from_slice(&value.to_le_bytes());
}

/// Signals whose Linux default disposition includes a core dump.
pub(crate) fn dumps_core(signal: i32) -> bool {
    matches!(signal, 3 | 4 | 5 | 6 | 7 | 8 | 11 | 24 | 25 | 31)
}

pub(crate) struct ThreadNote<'a> {
    pub machine: u16,
    pub signal: i32,
    pub blocked: u64,
    pub tid: usize,
    pub ppid: usize,
    pub pgid: usize,
    pub sid: usize,
    pub registers: &'a [usize],
    pub sp: usize,
}

impl ThreadNote<'_> {
    fn write_prstatus(&self, out: &mut [u8]) {
        put32(out, 0, self.signal as u32);
        out[12..14].copy_from_slice(&(self.signal as i16).to_le_bytes());
        out[24..32].copy_from_slice(&self.blocked.to_le_bytes());
        put32(out, 32, self.tid as u32);
        put32(out, 36, self.ppid as u32);
        put32(out, 40, self.pgid as u32);
        put32(out, 44, self.sid as u32);
        for (i, &reg) in self.registers.iter().enumerate() {
            put64(out, PRSTATUS_REGS + i * 8, reg);
        }
    }

    /// Capture at most the page containing SP, while its address space is live.
    pub(crate) fn encode(
        &self,
        limit: usize,
        page_size: usize,
        read_stack: impl FnOnce(usize, &mut [u8]) -> Option<u32>,
    ) -> Option<Vec<u8>> {
        // The register array is followed by pr_fpvalid and padding to 8 bytes.
        let prstatus_size = PRSTATUS_REGS + core::mem::size_of_val(self.registers) + 8;
        let stack_offset = NOTE_OFFSET + NOTE_HEADER_AND_NAME + prstatus_size;
        if limit < page_size || stack_offset >= page_size {
            return None;
        }
        let len = limit.min(stack_offset + page_size);
        let stack_len = len - stack_offset;
        let sp = self.sp;
        let page_end = (sp & !(page_size - 1)).checked_add(page_size)?;
        // Prefer the live frames above SP. Include earlier bytes from the same
        // page when SP is near its top. This keeps SP inside the recorded range.
        let stack_addr = sp.min(page_end - stack_len);
        let mut image = Vec::new();
        image.try_reserve_exact(len).ok()?;
        image.resize(len, 0);
        let permissions = read_stack(stack_addr, &mut image[stack_offset..])?;

        image[..7].copy_from_slice(b"\x7fELF\x02\x01\x01");
        image[16..18].copy_from_slice(&4u16.to_le_bytes()); // ET_CORE
        image[18..20].copy_from_slice(&self.machine.to_le_bytes());
        put32(&mut image, 20, 1); // EV_CURRENT
        put64(&mut image, 32, ELF_HEADER);
        image[52..54].copy_from_slice(&(ELF_HEADER as u16).to_le_bytes());
        image[54..56].copy_from_slice(&(PROGRAM_HEADER as u16).to_le_bytes());
        image[56..58].copy_from_slice(&2u16.to_le_bytes());

        let note = &mut image[ELF_HEADER..ELF_HEADER + PROGRAM_HEADER];
        put32(note, 0, 4); // PT_NOTE
        put64(note, 8, NOTE_OFFSET);
        put64(note, 32, NOTE_HEADER_AND_NAME + prstatus_size);
        put64(note, 48, 4);
        let load = &mut image[ELF_HEADER + PROGRAM_HEADER..NOTE_OFFSET];
        put32(load, 0, 1); // PT_LOAD
        put32(load, 4, permissions);
        put64(load, 8, stack_offset);
        put64(load, 16, stack_addr);
        put64(load, 32, stack_len);
        put64(load, 40, stack_len);
        put64(load, 48, 1); // An unaligned excerpt can fit beside the note within a page limit.

        let note = &mut image[NOTE_OFFSET..stack_offset];
        put32(note, 0, 5);
        put32(note, 4, prstatus_size as u32);
        put32(note, 8, 1); // NT_PRSTATUS
        note[12..17].copy_from_slice(b"CORE\0");
        self.write_prstatus(&mut note[NOTE_HEADER_AND_NAME..]);
        Some(image)
    }
}
