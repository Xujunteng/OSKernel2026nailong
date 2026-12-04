// SPDX-License-Identifier: GPL-3.0-only
//! Inspect a child's LoongArch core file from the parent's own userspace.
use super::{SIGCHLD, check, sys, wait_for};
use core::arch::global_asm;

const AT_FDCWD: usize = (-100isize) as usize;
const SIGABRT: usize = 6;
const LIMIT: usize = 4096;
const STACK_MARKER: u64 = 0x1234_5678;

#[repr(align(8))]
struct Siginfo([u8; 128]);

// Put an identifiable word at the child's real SP before sending itself SIGABRT.
// The return address of the syscall is the PC to expect in NT_PRSTATUS.
global_asm!(
    ".balign 4", ".globl core_signal_self", "core_signal_self:",
    "addi.d $sp, $sp, -16", "li.d $t0, {marker}", "st.d $t0, $sp, 0",
    "li.w $a1, 6", "li.w $a7, 129", "syscall 0",
    ".globl core_after_signal", "core_after_signal:",
    // A returning child must cause an ordinary nonzero exit, never another fault.
    "li.w $a0, 160", "li.w $a7, 93", "syscall 0",
    marker = const STACK_MARKER
);
unsafe extern "C" {
    fn core_signal_self(pid: usize) -> !;
    fn core_after_signal();
}

fn abort_child(limit: usize) -> isize {
    let pid = sys(220, [SIGCHLD, 0, 0, 0, 0, 0]);
    check(pid >= 0, 161);
    if pid == 0 {
        let limits = [limit, usize::MAX];
        check(
            sys(164, [4, limits.as_ptr() as usize, 0, 0, 0, 0]) == 0,
            162,
        );
        unsafe { core_signal_self(sys(172, [0; 6]) as usize) }
    }
    pid
}

fn u16_at(buf: &[u8], off: usize) -> u16 {
    u16::from_le_bytes(buf[off..off + 2].try_into().unwrap())
}

fn u32_at(buf: &[u8], off: usize) -> u32 {
    u32::from_le_bytes(buf[off..off + 4].try_into().unwrap())
}

fn u64_at(buf: &[u8], off: usize) -> u64 {
    u64::from_le_bytes(buf[off..off + 8].try_into().unwrap())
}

fn segment(core: &[u8], kind: u32) -> (&[u8], u64) {
    let offset = u64_at(core, 32) as usize;
    let size = usize::from(u16_at(core, 54));
    let count = usize::from(u16_at(core, 56));
    let headers = &core[offset..offset + count * size];
    let ph = headers
        .chunks_exact(size)
        .find(|ph| u32_at(ph, 0) == kind)
        .unwrap();
    let off = u64_at(ph, 8) as usize;
    let bytes = u64_at(ph, 32) as usize;
    (&core[off..off + bytes], u64_at(ph, 16))
}

fn inspect(core: &[u8], child: isize) {
    check(
        &core[..6] == b"\x7fELF\x02\x01" && u16_at(core, 16) == 4 && u16_at(core, 18) == 258,
        168,
    );
    let (notes, _) = segment(core, 4);
    let mut next = notes;
    let desc = loop {
        let name_len = u32_at(next, 0) as usize;
        let desc_len = u32_at(next, 4) as usize;
        let name = &next[12..12 + name_len];
        let start = 12 + name_len.next_multiple_of(4);
        if name == b"CORE\0" && u32_at(next, 8) == 1 {
            break &next[start..start + desc_len];
        }
        next = &next[start + desc_len.next_multiple_of(4)..];
    };
    check(
        u32_at(desc, 0) == SIGABRT as u32 && u16_at(desc, 12) == SIGABRT as u16,
        169,
    );
    check(
        u32_at(desc, 32) == child as u32 && u32_at(desc, 36) == sys(172, [0; 6]) as u32,
        170,
    );
    check(
        u64_at(desc, 112 + 33 * 8) == core_after_signal as *const () as u64,
        171,
    );
    let sp = u64_at(desc, 112 + 3 * 8);
    let (stack, address) = segment(core, 1);
    check(
        sp >= address && u64_at(stack, (sp - address) as usize) == STACK_MARKER,
        172,
    );
}

pub(super) fn verify() {
    let dir = c"/core-probe-work".as_ptr() as usize;
    check(sys(34, [AT_FDCWD, dir, 0o700, 0, 0, 0]) == 0, 163);
    check(sys(49, [dir, 0, 0, 0, 0, 0]) == 0, 164);
    let name = c"core".as_ptr() as usize;

    wait_for(abort_child(0), SIGABRT as i32);
    check(sys(56, [AT_FDCWD, name, 0, 0, 0, 0]) == -2, 165);
    let child = abort_child(LIMIT);
    let mut siginfo = Siginfo([0; 128]);
    check(
        sys(
            95,
            [
                1,
                child as usize,
                siginfo.0.as_mut_ptr() as usize,
                4 | (1 << 24),
                0,
                0,
            ],
        ) == 0,
        166,
    );
    let info = &siginfo.0;
    check(
        u32_at(info, 8) == 3
            && u32_at(info, 16) == child as u32
            && u32_at(info, 24) == SIGABRT as u32,
        167,
    );
    wait_for(child, SIGABRT as i32 | 0x80);

    let fd = sys(56, [AT_FDCWD, name, 0, 0, 0, 0]);
    check(fd >= 0, 173);
    let mut stat = [0u64; 16];
    check(
        sys(80, [fd as usize, stat.as_mut_ptr() as usize, 0, 0, 0, 0]) == 0,
        174,
    );
    check(
        stat[2] as u32 == 0o100600 && (1..=LIMIT as u64).contains(&stat[6]),
        175,
    );
    let mut bytes = [0; LIMIT];
    check(
        sys(
            63,
            [fd as usize, bytes.as_mut_ptr() as usize, LIMIT, 0, 0, 0],
        ) == stat[6] as isize,
        176,
    );
    check(sys(57, [fd as usize, 0, 0, 0, 0, 0]) == 0, 177);
    inspect(&bytes[..stat[6] as usize], child);

    check(sys(35, [AT_FDCWD, name, 0, 0, 0, 0]) == 0, 178);
    // A directory blocks the output path. Its existence cannot count as a dump.
    check(sys(34, [AT_FDCWD, name, 0o700, 0, 0, 0]) == 0, 179);
    wait_for(abort_child(LIMIT), SIGABRT as i32);
    check(sys(49, [c"/".as_ptr() as usize, 0, 0, 0, 0, 0]) == 0, 180);
    let msg = b"LA core ELF, SIGCHLD, saved registers, stack bytes and bounded output verified\n";
    check(
        sys(64, [1, msg.as_ptr() as usize, msg.len(), 0, 0, 0]) == msg.len() as isize,
        181,
    );
}
