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
    # Only a resident root can retry a store page fault.
    rdtime a0
    li a1, 0
    ld t0, 72*8(sp)
    beqz t0, .Lfull_trap
    ld t1, 75*8(sp)
    bgeu a0, t1, .Lfull_trap
    csrr t1, sip
    csrr t2, sie
    and t1, t1, t2
    bnez t1, .Lfull_trap
    csrr t1, scause
    li t2, 8
    beq t1, t2, .Lecall
    li t2, 15
    bne t1, t2, .Lfull_trap
    ld t1, 70*8(sp)
    bnez t1, .Lfull_trap
    j .Lresident_go
.Lecall:
    ld t1, 70*8(sp)
    bnez t1, .Lidentity
    # Signal delivery and sigreturn must see all GPRs, fcsr and FP state.
    li t1, 129
    beq a7, t1, .Lsignal_frame
    li t1, 139
    bne a7, t1, .Lseek_entry
.Lsignal_frame:
    ld a1, 71*8(sp)
    j .Lsave_all_gp
.Lseek_entry:
    # In-trap fast path for batch-cached regular RAM lseek(SEEK_SET | SEEK_CUR).
    li t1, 62
    bne a7, t1, .Lresident_go
    li t1, 1
    bltu t1, a2, .Lresident_go
    ld t1, 10*8(sp)
    ld t2, 76*8(sp)
    bne t1, t2, .Lresident_go
    ld t2, 11*8(sp)
    ld t1, 77*8(sp)
    beqz t1, .Lresident_go
    beqz a2, .Lseek_check
    ld t1, 0(t1)
    add t2, t2, t1
    ld t1, 77*8(sp)
.Lseek_check:
    bltz t2, .Lresident_go
    sd t2, 0(t1)
    addi t0, t0, -1
    sd t0, 72*8(sp)
    csrr t1, sepc
    addi t1, t1, 4
    csrw sepc, t1
    ld t1, 73*8(sp)
    rdtime t0
    sub t0, t0, a0
    add t1, t1, t0
    sd t1, 73*8(sp)
    mv a0, t2
    ld a1, 11*8(sp)
    ld t0, 5*8(sp)
    ld t1, 6*8(sp)
    ld t2, 7*8(sp)
    csrrw sp, sscratch, sp
    sret
.Lresident_go:
    # A nonblocking resident attempt also saves caller-saved GP state.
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
    .if {disk_fp}
    beqz a1, .Lsave_all_gp
    # Resident attempt: save only caller-saved GP regs + s0/s1 + sepc/user_sp.
    # Callee-saved regs (gp, tp, s2..s11) and FP regs are untouched by the
    # pure-integer extern "C" resident handler and are only saved on a miss.
    sd x1, 1*8(sp)
    sd x8, 8*8(sp)
    sd x9, 9*8(sp)
    sd x12, 12*8(sp)
    sd x13, 13*8(sp)
    sd x14, 14*8(sp)
    sd x15, 15*8(sp)
    sd x16, 16*8(sp)
    sd x17, 17*8(sp)
    sd x28, 28*8(sp)
    sd x29, 29*8(sp)
    sd x30, 30*8(sp)
    sd x31, 31*8(sp)
    # Rust runs on the sole hart's S-only stack with interrupts masked.
    # sepc and sscratch (user_sp) stay live across resident hits.
    # s0 and s1 are callee-saved. The real entry tick survives a miss.
    mv s0, sp
    mv s1, a0
    mv a0, sp
    mv a2, s1
    ld sp, 74*8(sp)
    # a0 = *mut TrapContext, a1 = handler, a2 = entered_ticks (pass in a1!)
    mv t0, a1
    mv a1, a2
    jalr t0
    mv sp, s0
    mv t0, a0
    mv a0, s1
    beqz t0, .Lresident_miss
    li t1, {retry_store}
    beq t0, t1, .Lretry_store
    li t1, {copyout_exec}
    bne t0, t1, .Lskip_fence_i
    fence.i
.Lskip_fence_i:
    csrr t1, sepc
    addi t1, t1, 4
    csrw sepc, t1
    j .Lcharge
.Lretry_store:
    csrr t1, stval
    sfence.vma t1, zero
.Lcharge:
    ld t0, 72*8(sp)
    addi t0, t0, -1
    sd t0, 72*8(sp)
    ld t0, 73*8(sp)
    rdtime t1
    sub t1, t1, a0
    add t0, t0, t1
    sd t0, 73*8(sp)
    # Restore only caller-saved GP regs + s0/s1 + user sp (sstatus unchanged!).
    ld x1, 1*8(sp)
    ld x5, 5*8(sp)
    ld x6, 6*8(sp)
    ld x7, 7*8(sp)
    ld x8, 8*8(sp)
    ld x9, 9*8(sp)
    ld x10, 10*8(sp)
    ld x11, 11*8(sp)
    ld x12, 12*8(sp)
    ld x13, 13*8(sp)
    ld x14, 14*8(sp)
    ld x15, 15*8(sp)
    ld x16, 16*8(sp)
    ld x17, 17*8(sp)
    ld x28, 28*8(sp)
    ld x29, 29*8(sp)
    ld x30, 30*8(sp)
    ld x31, 31*8(sp)
    csrrw sp, sscratch, sp
    sret
.Lresident_miss:
    # Complete saving callee-saved GP regs and CSRs before full trap entry.
    sd x3, 3*8(sp)
    sd x4, 4*8(sp)
    .set n, 18
    .rept 10
        SAVE_GP %n
        .set n, n+1
    .endr
    csrr t0, sstatus
    csrr t1, sepc
    sd t0, 32*8(sp)
    sd t1, 33*8(sp)
    csrr t2, sscratch
    sd t2, 2*8(sp)
    li a1, 0
    j .Lsave_fp_and_switch
.Lsave_all_gp:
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
.Lsave_fp_and_switch:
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
    mv t0, a1
    mv a1, s1
    jalr t0
    mv sp, s0
    mv t0, a0
    mv a0, s1
    beqz t0, .Lswitch_root
    fence.i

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
