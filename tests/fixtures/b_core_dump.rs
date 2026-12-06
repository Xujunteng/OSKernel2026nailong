// SPDX-License-Identifier: GPL-3.0-only
//! Inspect a child's ELF core file from the parent's own userspace.
use super::{Stdout, check, close, fork, pid, sys, sys4, wait};
use core::arch::global_asm;
use core::fmt::Write;

const AT_FDCWD: isize = -100;
const SIGABRT: usize = 6;
const LIMIT: usize = 4096;
const STACK_MARKER: u64 = 0x1234_5678;

#[repr(align(8))]
struct Siginfo([u8; 128]);

// Put an identifiable word at the child's real SP before sending itself SIGABRT.
// The return address of the syscall is the PC to expect in NT_PRSTATUS.
#[cfg(target_arch = "riscv64")]
global_asm!(
    ".balign 4", ".globl core_signal_self", "core_signal_self:",
    "addi sp, sp, -16", "li t0, {marker}", "sd t0, 0(sp)",
    "li a1, 6", "li a7, 129", "ecall",
    ".globl core_after_signal", "core_after_signal:",
    "li a0, 160", "li a7, 93", "ecall",
    marker = const STACK_MARKER
);
#[cfg(target_arch = "loongarch64")]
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
    fn core_signal_self(pid: isize) -> !;
    fn core_after_signal();
}

fn abort_child(limit: usize) -> isize {
    let child = fork();
    if child == 0 {
        let limits = [limit, usize::MAX];
        check(sys(164, 4, limits.as_ptr() as isize, 0) == 0, 162);
        unsafe { core_signal_self(pid()) }
    }
    child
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
    // e_machine and register slots in the architecture's Linux NT_PRSTATUS.
    #[cfg(target_arch = "riscv64")]
    let (machine, pc_slot, sp_slot) = (243, 0, 2);
    #[cfg(target_arch = "loongarch64")]
    let (machine, pc_slot, sp_slot) = (258, 33, 3);
    check(
        &core[..6] == b"\x7fELF\x02\x01" && u16_at(core, 16) == 4 && u16_at(core, 18) == machine,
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
        u32_at(desc, 32) == child as u32 && u32_at(desc, 36) == pid() as u32,
        170,
    );
    check(
        u64_at(desc, 112 + pc_slot * 8) == core_after_signal as *const () as u64,
        171,
    );
    let sp = u64_at(desc, 112 + sp_slot * 8);
    let (stack, address) = segment(core, 1);
    check(
        sp >= address && u64_at(stack, (sp - address) as usize) == STACK_MARKER,
        172,
    );
}

fn check_termination(child: isize, dumped: bool) {
    let mut siginfo = Siginfo([0; 128]);
    check(
        sys4(95, 1, child, siginfo.0.as_mut_ptr() as isize, 4 | (1 << 24)) == 0,
        166,
    );
    let info = &siginfo.0;
    let code = if dumped { 3 } else { 2 }; // CLD_DUMPED or CLD_KILLED
    check(
        u32_at(info, 8) == code
            && u32_at(info, 16) == child as u32
            && u32_at(info, 24) == SIGABRT as u32,
        167,
    );
    let status = SIGABRT as i32 | if dumped { 0x80 } else { 0 };
    check(wait(child, 0) == (child, status), 167);
}

pub(super) fn verify() {
    let dir = c"/core-probe-work".as_ptr() as isize;
    check(sys(34, AT_FDCWD, dir, 0o700) == 0, 163);
    check(sys(49, dir, 0, 0) == 0, 164);
    let name = c"core".as_ptr() as isize;

    let disabled = abort_child(0);
    check_termination(disabled, false);
    check(sys(56, AT_FDCWD, name, 0) == -2, 165);
    let child = abort_child(LIMIT);
    check_termination(child, true);

    let fd = sys(56, AT_FDCWD, name, 0);
    check(fd >= 0, 173);
    let mut stat = [0u64; 16];
    check(sys(80, fd, stat.as_mut_ptr() as isize, 0) == 0, 174);
    check(
        stat[2] as u32 == 0o100600 && (1..=LIMIT as u64).contains(&stat[6]),
        175,
    );
    let mut bytes = [0; LIMIT];
    check(
        sys(63, fd, bytes.as_mut_ptr() as isize, LIMIT as isize) == stat[6] as isize,
        176,
    );
    close(fd as i32);
    inspect(&bytes[..stat[6] as usize], child);

    check(sys(35, AT_FDCWD, name, 0) == 0, 178);
    // A directory blocks the output path. Its existence cannot count as a dump.
    check(sys(34, AT_FDCWD, name, 0o700) == 0, 179);
    let blocked = abort_child(LIMIT);
    check_termination(blocked, false);
    check(sys(49, c"/".as_ptr() as isize, 0, 0) == 0, 180);
    #[cfg(target_arch = "riscv64")]
    let arch = "RV";
    #[cfg(target_arch = "loongarch64")]
    let arch = "LA";
    check(
        writeln!(
            Stdout,
            "{arch} core ELF, SIGCHLD, saved registers, stack bytes and bounded output verified"
        )
        .is_ok(),
        181,
    );
}
