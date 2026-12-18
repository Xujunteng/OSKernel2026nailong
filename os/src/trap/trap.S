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
    # save other general purpose registers
    sd x1, 1*8(sp)
    # skip sp(x2), we will save it later
    sd x3, 3*8(sp)
    # The userspace TLS pointer (x4) belongs to this task across traps.
    .set n, 4
    .rept 28
        SAVE_GP %n
        .set n, n+1
    .endr
    .if {disk_fp}
    # All integer registers are saved. Only repeat an identity query armed
    # by Rust. Never cross an interrupt, a fault, or another system call.
    rdtime a0
    ld t0, 72*8(sp)
    beqz t0, .Lfull_trap
    csrr t1, scause
    li t2, 8
    bne t1, t2, .Lfull_trap
    ld t1, 70*8(sp)
    bne t1, a7, .Lfull_trap
    csrr t1, sip
    csrr t2, sie
    and t1, t1, t2
    bnez t1, .Lfull_trap
    addi t0, t0, -1
    sd t0, 72*8(sp)
    ld t1, 71*8(sp)
    sd t1, 10*8(sp)
    csrr t1, sepc
    addi t1, t1, 4
    csrw sepc, t1
    csrrw t1, sscratch, sp
    sd t1, 2*8(sp)
    # No floating-point access, page-table change, or user memory write.
    ld t1, 73*8(sp)
    rdtime t2
    sub t2, t2, a0
    add t1, t1, t2
    sd t1, 73*8(sp)
    j .Lrestore_gp
.Lfull_trap:
    # Move the previous inline kernel intervals out of the user interval.
    # charge_kernel_until accounts for them once on the full kernel path.
    ld t0, 73*8(sp)
    sub a0, a0, t0
    .endif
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
    .endif
    # load kernel_satp into t0
    ld t0, 34*8(sp)
    # load trap_handler into t1
    ld t1, 36*8(sp)
    # move to kernel_sp
    ld sp, 35*8(sp)
    # switch to kernel space
    csrw satp, t0
    sfence.vma
    # jump to trap_handler
    jr t1

__restore:
    # a0: supervisor-only TrapContext VA for this task; a1: user space token
    # switch to user space
    csrw satp, a1
    sfence.vma
    csrw sscratch, a0
    mv sp, a0
    # now sp points to TrapContext in user space, start restoring based on it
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
