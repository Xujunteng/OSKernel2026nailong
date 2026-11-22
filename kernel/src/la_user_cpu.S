# LoongArch PLV3 entry and synchronous trap for a serially dispatched user program.
# Original team code, GPL-3.0-only. See LoongArch ISA Vol. 1 §§4.2, 5.4, 7.5.
    .section .text
    .globl la_enter_user
la_enter_user:
    # This routine is a normal LP64D function to its kernel caller. Keep its
    # continuation on the kernel stack above the per-syscall trap frames.
    # The boot kernel enters in direct mode with interrupts off, no live TLB.
    addi.d  $sp, $sp, -272
    st.d    $ra, $sp, 0
    st.d    $tp, $sp, 8
    .irp n, 21,22,23,24,25,26,27,28,29,30,31
        st.d $r\n, $sp, 16 + 8 * (\n - 21)
    .endr
    .irp n, 24,25,26,27,28,29,30,31
        fst.d $f\n, $sp, 104 + 8 * (\n - 24)
    .endr
    movfcsr2gr $t0, $fcsr0
    st.w    $t0, $sp, 168
    .macro save_csr csr, offset
        csrrd $t0, \csr
        st.d  $t0, $sp, \offset
    .endm
    save_csr 0x0,   176   # CRMD
    save_csr 0x1,   184   # PRMD
    save_csr 0xc,   192   # EENTRY
    save_csr 0x88,  200   # TLBRENTRY
    save_csr 0x30,  208   # SAVE0
    save_csr 0x31,  216   # SAVE1
    save_csr 0x180, 224   # DMW0..3
    save_csr 0x181, 232
    save_csr 0x182, 240
    save_csr 0x183, 248
    save_csr 0x1e,  256   # STLBPS
    save_csr 0x18,  264   # ASID

    # The current kernel runs at low physical addresses with paging disabled.
    # Make the same low addresses an identity window *only* when in PLV0.
    li.w    $t0, 1
    csrwr   $t0, 0x180                   # DMW0: VSEG=0, PLV0 only
    csrwr   $zero, 0x181
    csrwr   $zero, 0x182
    csrwr   $zero, 0x183
    invtlb  0, $zero, $zero
    csrwr   $zero, 0x18                 # ASID=0
    li.w    $t0, 14                     # 16 KiB pages
    csrwr   $t0, 0x1e                   # STLBPS
    li.w    $t0, 14 << 24
    csrwr   $t0, 0x10                   # TLBIDX.PS=14, NE=0
    csrwr   $zero, 0x13                 # odd page invalid for both pairs
    csrwr   $a4, 0x11                   # user image VA
    # Use the same uncached memory type as the PLV0 alias: user writes to
    # its stack are immediately visible to sys_write through that alias.
    ori     $a2, $a2, 0x0f              # MAT=0, PLV3, dirty, valid
    csrwr   $a2, 0x12
    tlbfill
    csrwr   $a5, 0x11                   # stack VA, a different STLB set
    ori     $a3, $a3, 0x0f
    li.d    $t0, 1 << 62                # non-executable stack
    or      $a3, $a3, $t0
    csrwr   $a3, 0x12
    tlbfill

    la.local $t0, la_user_exception
    csrwr   $t0, 0xc                    # EENTRY
    la.local $t0, la_user_refill
    csrwr   $t0, 0x88                   # TLBRENTRY (physical address)
    move    $t0, $sp
    csrwr   $t0, 0x30                   # SAVE0 holds the trusted trap SP
    csrwr   $a0, 0x6                    # ERA=validated ELF entry
    li.w    $t0, 3
    csrwr   $t0, 0x1                    # PRMD.PPLV=3, PIE=0
    dbar    0
    ibar    0
    li.w    $t0, 16
    csrwr   $t0, 0                      # CRMD.PG=1, DA=0, PLV0
    move    $sp, $a1

    # A first user process must not inherit kernel register contents.
    .irp n, 1,2,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24,25,26,27,28,29,30,31
        move $r\n, $zero
    .endr
    .irp n, 0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24,25,26,27,28,29,30,31
        movgr2fr.d $f\n, $zero
    .endr
    .irp n, 0,1,2,3,4,5,6,7
        movgr2cf $fcc\n, $zero
    .endr
    movgr2fcsr $fcsr0, $zero
    ertn

    .balign 4096
la_user_exception:
    csrwr   $t0, 0x31                   # SAVE1 holds interrupted t0
    csrrd   $t0, 0x1
    andi    $t0, $t0, 3
    beqz    $t0, __boot_exception       # a nested kernel exception is fatal
    csrrd   $t0, 0x31
    csrwr   $sp, 0x30                   # swap untrusted SP for trusted SP
    addi.d  $sp, $sp, -512
    # Preserve call-clobbered GPRs and FPRs around the Rust call. Callee-
    # saved GPRs/FPRs are preserved by the kernel's LP64D calling convention.
    .irp n, 1,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20
        st.d $r\n, $sp, 8 * \n
    .endr
    .irp n, 0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23
        fst.d $f\n, $sp, 176 + 8 * \n
    .endr
    .irp n, 0,1,2,3,4,5,6,7
        movcf2gr $t0, $fcc\n
        st.b $t0, $sp, 368 + \n
    .endr
    movfcsr2gr $t0, $fcsr0
    st.w    $t0, $sp, 376
    movgr2fcsr $fcsr0, $zero

    # Linux LoongArch uses a7 for the call number, a0.. for arguments.
    move    $a3, $a2
    move    $a2, $a1
    move    $a1, $a0
    move    $a0, $a7
    csrrd   $a4, 0x1
    andi    $a4, $a4, 3                 # actual previous privilege
    csrrd   $a5, 0x5
    bstrpick.d $a5, $a5, 21, 16         # ESTAT.Ecode
    csrrd   $a6, 0x6
    csrrd   $a7, 0x7
    bl      la_user_dispatch
    bnez    $a1, .Lreturn_to_kernel

    csrrd   $t0, 0x6
    addi.d  $t0, $t0, 4                 # resume past the SYSCALL instruction
    csrwr   $t0, 0x6
    .irp n, 0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23
        fld.d $f\n, $sp, 176 + 8 * \n
    .endr
    .irp n, 0,1,2,3,4,5,6,7
        ld.bu $t0, $sp, 368 + \n
        movgr2cf $fcc\n, $t0
    .endr
    ld.wu   $t0, $sp, 376
    movgr2fcsr $fcsr0, $t0
    .irp n, 1,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20
        ld.d $r\n, $sp, 8 * \n
    .endr
    addi.d  $sp, $sp, 512
    csrwr   $sp, 0x30
    ertn

# Exit ends this user context. a0 is the sign-extended user exit status.
# Discard user registers, restore the kernel ABI, and return to run().
.Lreturn_to_kernel:
    addi.d  $sp, $sp, 512
    .macro restore_csr csr, offset
        ld.d  $t0, $sp, \offset
        csrwr $t0, \csr
    .endm
    dbar    0
    restore_csr 0x0,   176    # back to direct addressing before removing mappings
    invtlb  0, $zero, $zero
    restore_csr 0x1,   184
    restore_csr 0xc,   192
    restore_csr 0x88,  200
    restore_csr 0x30,  208
    restore_csr 0x31,  216
    restore_csr 0x180, 224
    restore_csr 0x181, 232
    restore_csr 0x182, 240
    restore_csr 0x183, 248
    restore_csr 0x1e,  256
    restore_csr 0x18,  264
    ld.wu   $t0, $sp, 168
    movgr2fcsr $fcsr0, $t0
    .irp n, 24,25,26,27,28,29,30,31
        fld.d $f\n, $sp, 104 + 8 * (\n - 24)
    .endr
    .irp n, 21,22,23,24,25,26,27,28,29,30,31
        ld.d $r\n, $sp, 16 + 8 * (\n - 21)
    .endr
    ld.d    $tp, $sp, 8
    ld.d    $ra, $sp, 0
    addi.d  $sp, $sp, 272
    jr      $ra

    .balign 4096
la_user_refill:
    # This firstcase has two pinned user mappings. Any refill is an invalid
    # access. CPU has switched to direct mode and saved PC/BADV separately.
    move    $a3, $sp
    la.local $sp, boot_fault_stack_top
    li.w    $a0, 0x3f                   # software diagnostic for a TLB miss
    csrrd   $a1, 0x8a                  # TLBRERA packs PC[63:2] and IsTLBR
    bstrins.d $a1, $zero, 1, 0
    csrrd   $a2, 0x89                  # TLBRBADV
    b       boot_exception
