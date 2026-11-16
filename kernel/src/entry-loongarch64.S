# First-week LoongArch direct-ELF boot probe, 2026-11-16, GPL-3.0-only.
# Platform ABI checked against QEMU v8.2.2 virt.c/cpu.c and LoongArch ISA.
# This is a new port; no external bootloader or existing kernel is copied.
    .section .text.entry
    .globl _start
_start:
    # PLV0, interrupts off, direct physical addressing (DA=1, PG=0).
    # Uncached instruction/data access suffices for this single-hart probe.
    ori $t0, $zero, 8
    csrwr $t0, 0x0
    # Rust's LP64D ABI may use floating-point registers.
    ori $t0, $zero, 1
    csrwr $t0, 0x2
    la.local $sp, boot_stack_top
    csrrd $a0, 0x20
    # QEMU v8.2.2 virt places the FDT at physical 1 MiB; not parsed yet.
    li.d $a1, 0x100000
    bl rust_main
.Lpark:
    idle 0
    b .Lpark

    .section .bss.stack
    .balign 16
    .globl boot_stack_lower_bound
boot_stack_lower_bound:
    .space 4096 * 16
    .globl boot_stack_top
boot_stack_top:
