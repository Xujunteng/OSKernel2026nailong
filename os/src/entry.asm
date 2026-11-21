# Source: rCore-Tutorial-v3/ch5@a55bd5598a19cd5878af9bd8211540cff48dd4d1, GPL-3.0.
# Imported/adapted 2026-11-17; see THIRD_PARTY.md.
# Adapted from rCore-Tutorial-v3/ch5, commit a55bd5598a19cd5878af9bd8211540cff48dd4d1.
# Upstream contributors; GPL-3.0. Modified 2026-11-16: gp initialization,
# interrupt masking and a non-returning fallback. See THIRD_PARTY.md.
    .section .text.entry
    .globl _start
_start:
    csrw sie, zero
    csrci sstatus, 2
    .option push
    .option norelax
    la gp, __global_pointer$
    .option pop
    la sp, boot_stack_top
    la t0, __boot_exception
    csrw stvec, t0
    # a0 = boot hart ID, a1 = device tree address, supplied by OpenSBI.
    call rust_main
1:
    wfi
    j 1b

    .section .bss.stack
    .balign 16
    .globl boot_stack_lower_bound
boot_stack_lower_bound:
    .space 4096 * 16
    .globl boot_stack_top
boot_stack_top:

    # A fatal boot exception never returns to the interrupted context.
    .section .text.boot_exception
    .balign 4
    .globl __boot_exception
__boot_exception:
    mv a3, sp
    la sp, boot_fault_stack_top
    csrr a0, scause
    csrr a1, sepc
    csrr a2, stval
    call boot_exception
2:
    wfi
    j 2b

    .section .bss.stack
    .balign 16
    .globl boot_fault_stack_lower_bound
boot_fault_stack_lower_bound:
    .space 4096 * 4
    .globl boot_fault_stack_top
boot_fault_stack_top:
