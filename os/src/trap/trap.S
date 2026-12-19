# Source: rCore-Tutorial-v3/ch5@a55bd5598a19cd5878af9bd8211540cff48dd4d1, GPL-3.0.
# Imported/adapted 2026-11-17; see THIRD_PARTY.md.
.altmacro
.macro SAVE_GP n
    sd x\n, \n*8(sp)
.endm
.macro LOAD_GP n
    ld x\n, \n*8(sp)
.endm
    .macro SAVE_FP n
    fsd f\n, (37+\n)*8(sp)
    .endm
    .macro LOAD_FP n
    fld f\n, (37+\n)*8(sp)
    .endm
    .section .text.trampoline
    .globl __alltraps
    .globl __restore
    .align 2
__alltraps:
    csrrw sp, sscratch, sp
    # now sp->*TrapContext in user space, sscratch->user stack
    .if {disk_fp}
    # Save only the scratch registers we actually use before deciding
    # whether to enter Rust. Keep a0/a1 intact for the full dispatcher.
    sd t0, 5*8(sp)
    sd t1, 6*8(sp)
    sd t2, 7*8(sp)
    sd a0, 10*8(sp)
    sd a1, 11*8(sp)
    # Only the resident root can also retry a first write into a zero
    # leaf. Interrupts and all other faults always take the full handler.
    rdtime a0
    li a1, 0
    ld t0, 72*8(sp)
    beqz t0, .Lfull_trap
    ld t1, 75*8(sp)
    bgeu a0, t1, .Lfull_trap
    csrr t1, scause
    li t2, 8
    beq t1, t2, .Lcheck_interrupts
    li t2, 15
    bne t1, t2, .Lfull_trap
    ld t1, 70*8(sp)
    bnez t1, .Lfull_trap
.Lcheck_interrupts:
    csrr t1, sip
    csrr t2, sie
    and t1, t1, t2
    bnez t1, .Lfull_trap
    ld t1, 70*8(sp)
    bnez t1, .Lidentity
    # A nonblocking resident attempt also saves FP and CSR state.
    ld a1, 71*8(sp)
    j .Lfull_trap
.Lidentity:
    bne t1, a7, .Lfull_trap
    addi t0, t0, -1
    sd t0, 72*8(sp)
    csrr t1, sepc
    addi t1, t1, 4
    csrw sepc, t1
    # No floating-point access, page-table change, or user memory write.
    ld t1, 73*8(sp)
    rdtime t2
    sub t2, t2, a0
    add t1, t1, t2
    sd t1, 73*8(sp)
    ld a0, 71*8(sp)
    ld a1, 11*8(sp)
    ld t0, 5*8(sp)
    ld t1, 6*8(sp)
    ld t2, 7*8(sp)
    csrrw sp, sscratch, sp
    sret
.Lfull_trap:
    # Keep the actual rdtime in a0, including for relative sleeps. Rust
    # consumes system_ticks separately before dispatching this syscall.
    .endif
    sd x1, 1*8(sp)
    sd x3, 3*8(sp)
    .set n, 4
    .rept 28
        .if !{disk_fp} || (n != 5 && n != 6 && n != 7 && n != 10 && n != 11)
            SAVE_GP %n
        .endif
        .set n, n+1
    .endr
    # we can use t0/t1/t2 freely, because they have been saved in TrapContext
    csrr t0, sstatus
    csrr t1, sepc
    sd t0, 32*8(sp)
    sd t1, 33*8(sp)
    # read user stack from sscratch and save it in TrapContext
    csrr t2, sscratch
    sd t2, 2*8(sp)
    .if {disk_fp}
    .option push
    .option arch, +f, +d
    # FS=Off makes FP instructions illegal, including reading fcsr.
    li t2, 0x6000
    and t2, t2, t0
    beqz t2, 1f
    .set n, 0
    .rept 32
        SAVE_FP %n
        .set n, n+1
    .endr
    frcsr t2
    sw t2, 69*8(sp)
1:
    .option pop
    beqz a1, .Lswitch_root
    # Rust runs on the sole hart's S-only stack with interrupts masked.
    # s0 and s1 are callee-saved. The real entry tick survives a miss.
    mv s0, sp
    mv s1, a0
    mv a0, sp
    ld sp, 74*8(sp)
    jalr a1
    mv sp, s0
    mv t0, a0
    mv a0, s1
    beqz t0, .Lswitch_root
    li t1, {retry_store}
    beq t0, t1, .Lretry_store
    # A successful copyout might have modified executable user bytes.
    fence.i
    # Rust advanced the ecall or selected the signal continuation.
    j .Lcharge
.Lretry_store:
    # The Sv39 root and all non-leaf entries are unchanged. Publish the
    # new private leaf before retrying the exact same user instruction.
    csrr t0, stval
    sfence.vma t0, zero
.Lcharge:
    ld t0, 72*8(sp)
    addi t0, t0, -1
    sd t0, 72*8(sp)
    ld t0, 73*8(sp)
    rdtime t1
    sub t1, t1, a0
    add t0, t0, t1
    sd t0, 73*8(sp)
    csrw sscratch, sp
    j .Lrestore_state
.Lswitch_root:
    .endif
    # load kernel_satp into t0
    ld t0, 34*8(sp)
    # load trap_handler into t1
    ld t1, 36*8(sp)
    .if {disk_fp}
    # Nonzero inline_sp certifies this scratch root includes the S-only
    # kernel stack. The original trampoline is used on layout conflicts.
    ld t2, 74*8(sp)
    .endif
    # move to kernel_sp
    ld sp, 35*8(sp)
    .if {disk_fp}
    bnez t2, .Lhandler
    .endif
    # switch to kernel space
    csrw satp, t0
    sfence.vma
.Lhandler:
    # jump to trap_handler
    jr t1

__restore:
    # a0: supervisor-only TrapContext VA for this task; a1: user space token
    # switch to user space
    .if {disk_fp}
    # A matching token is possible only for a retained, unmodified root.
    csrr t0, satp
    beq t0, a1, .Lsame_root
    .endif
    csrw satp, a1
    sfence.vma
.Lsame_root:
    csrw sscratch, a0
    mv sp, a0
    # now sp points to TrapContext in user space, start restoring based on it
.Lrestore_state:
    # restore sstatus/sepc
    ld t0, 32*8(sp)
    ld t1, 33*8(sp)
    csrw sstatus, t0
    csrw sepc, t1
    .if {disk_fp}
    .option push
    .option arch, +f, +d
    li t2, 0x6000
    and t2, t2, t0
    beqz t2, 2f
    .set n, 0
    .rept 32
        LOAD_FP %n
        .set n, n+1
    .endr
    lw t2, 69*8(sp)
    fscsr t2
    csrw sstatus, t0
2:
    .option pop
    .endif
.Lrestore_gp:
    # Restore the user registers, including tp; sp is restored last.
    ld x1, 1*8(sp)
    ld x3, 3*8(sp)
    .set n, 4
    .rept 28
        LOAD_GP %n
        .set n, n+1
    .endr
    # back to user stack
    ld sp, 2*8(sp)
    sret
