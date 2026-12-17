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
    # Enable scalar FPU (FPE, bit 0) and LSX (SXE, bit 1): Rust's LP64D ABI
    # and nightly-2025-05-20's prebuilt loongarch64-unknown-none core/alloc
    # may execute floating-point or LSX instructions in kernel mode.
    ori $t0, $zero, 3
    csrwr $t0, 0x2
    la.local $sp, boot_stack_top
    # One aligned entry for all general exceptions (ECFG.VS=0, IRQs off).
    csrwr $zero, 0x4
    la.local $t0, __boot_exception
    csrwr $t0, 0xc
    csrrd $a0, 0x20
    # QEMU virt direct boot places the FDT at physical 1 MiB.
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

    .section .text.boot_exception
    # EENTRY alignment: conservatively use a full page across ISA revisions.
    .balign 4096
    .globl __boot_exception
__boot_exception:
    move $a3, $sp
    la.local $sp, boot_fault_stack_top
    csrrd $a0, 0x5
    srli.d $a0, $a0, 16
    andi $a0, $a0, 0x3f
    csrrd $a1, 0x6
    csrrd $a2, 0x7
    bl boot_exception
.Lfault_park:
    idle 0
    b .Lfault_park

    .section .bss.stack
    .balign 16
    .globl boot_fault_stack_lower_bound
boot_fault_stack_lower_bound:
    .space 4096 * 4
    .globl boot_fault_stack_top
boot_fault_stack_top:
