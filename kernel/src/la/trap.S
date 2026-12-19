# GPL-3.0-only. LoongArch Vol. 1, PLV, DMW, TLB refill and ERTN.
# SAVE0 holds a trusted kernel stack, SAVE1 and SAVE2 are trap scratch.
    .section .text.la_platform_trap, "ax"
    .globl __la_fp_enter
__la_fp_enter:
    # a0 = *const Context, a1 = *mut KernelFp (8x u64 + u32 fcsr)
    .irp n, 24,25,26,27,28,29,30,31
        fst.d $f\n, $a1, 8 * (\n - 24)
    .endr
    movfcsr2gr $t0, $fcsr0
    st.w    $t0, $a1, 64
    .irp n, 0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24,25,26,27,28,29,30,31
        fld.d $f\n, $a0, {fp} + 8 * \n
    .endr
    .irp n, 0,1,2,3,4,5,6,7
        ld.bu $t1, $a0, {fcc} + \n
        movgr2cf $fcc\n, $t1
    .endr
    ld.wu   $t1, $a0, {fcsr}
    movgr2fcsr $fcsr0, $t1
    la.local $t0, __la_exception_nofp
    csrwr   $t0, 0x0c
    ret

    .globl __la_fp_exit
__la_fp_exit:
    # a0 = *mut Context, a1 = *const KernelFp
    la.local $t0, __la_exception
    csrwr   $t0, 0x0c
    .irp n, 0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24,25,26,27,28,29,30,31
        fst.d $f\n, $a0, {fp} + 8 * \n
    .endr
    .irp n, 0,1,2,3,4,5,6,7
        movcf2gr $t1, $fcc\n
        st.b $t1, $a0, {fcc} + \n
    .endr
    movfcsr2gr $t1, $fcsr0
    st.w    $t1, $a0, {fcsr}
    .irp n, 24,25,26,27,28,29,30,31
        fld.d $f\n, $a1, 8 * (\n - 24)
    .endr
    ld.wu   $t0, $a1, 64
    movgr2fcsr $fcsr0, $t0
    ret

    .globl __la_enter_nofp
__la_enter_nofp:
    addi.d  $sp, $sp, -128
    st.d    $a0, $sp, 0
    st.d    $ra, $sp, 8
    st.d    $tp, $sp, 16
    .irp n, 21,22,23,24,25,26,27,28,29,30,31
        st.d $r\n, $sp, 24 + 8 * (\n - 21)
    .endr
    move    $t0, $sp
    csrwr   $t0, 0x30

    move    $t0, $a0
    ld.d    $t1, $t0, {pc}
    csrwr   $t1, 0x06
    move    $t1, $a1
    csrwr   $t1, 0x01
    .irp n, 1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24,25,26,27,28,29,30,31
        .if \n != 12
            ld.d $r\n, $t0, 8 * \n
        .endif
    .endr
    .if {account_cpu}
        rdtime.d $t1, $zero
        st.d     $t1, $t0, {user_enter}
        ld.d     $t1, $t0, 8 * 13
    .endif
    ld.d    $t0, $t0, 8 * 12
    ertn

    .globl __la_enter
__la_enter:
    addi.d  $sp, $sp, -184
    st.d    $a0, $sp, 0
    st.d    $ra, $sp, 8
    st.d    $tp, $sp, 16
    .irp n, 21,22,23,24,25,26,27,28,29,30,31
        st.d $r\n, $sp, 24 + 8 * (\n - 21)
    .endr
    .irp n, 24,25,26,27,28,29,30,31
        fst.d $f\n, $sp, 112 + 8 * (\n - 24)
    .endr
    movfcsr2gr $t0, $fcsr0
    st.w    $t0, $sp, 176
    move    $t0, $sp
    csrwr   $t0, 0x30
    la.local $t0, __la_exception
    csrwr   $t0, 0x0c

    move    $t0, $a0
    ld.d    $t1, $t0, {pc}
    csrwr   $t1, 0x06
    move    $t1, $a1
    csrwr   $t1, 0x01
    .irp n, 0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24,25,26,27,28,29,30,31
        fld.d $f\n, $t0, {fp} + 8 * \n
    .endr
    .irp n, 0,1,2,3,4,5,6,7
        ld.bu $t1, $t0, {fcc} + \n
        movgr2cf $fcc\n, $t1
    .endr
    ld.wu   $t1, $t0, {fcsr}
    movgr2fcsr $fcsr0, $t1
    .irp n, 1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24,25,26,27,28,29,30,31
        .if \n != 12
            ld.d $r\n, $t0, 8 * \n
        .endif
    .endr
    .if {account_cpu}
        # Sample after restoring the user context, immediately before ERTN.
        rdtime.d $t1, $zero
        st.d     $t1, $t0, {user_enter}
        ld.d     $t1, $t0, 8 * 13
    .endif
    ld.d    $t0, $t0, 8 * 12
    ertn

    .balign 4096
__la_exception_nofp:
    csrwr   $t0, 0x31
    csrrd   $t0, 0x01
    andi    $t0, $t0, 3
    beqz    $t0, __boot_exception
    csrwr   $t1, 0x32
    csrrd   $t0, 0x30
    ld.d    $t0, $t0, 0
    # In-trap fast path for batch-cached regular RAM lseek(SEEK_SET | SEEK_CUR).
    addi.d  $t1, $a7, -62
    bnez    $t1, .Lnofp_full
    li.w    $t1, 1
    bltu    $t1, $a2, .Lnofp_full
    ld.d    $t1, $t0, {seek_fd}
    bne     $t1, $a0, .Lnofp_full
    ld.d    $t1, $t0, {seek_rem}
    beqz    $t1, .Lnofp_full
    csrrd   $t1, 0x05
    bstrpick.d $t1, $t1, 21, 16
    addi.d  $t1, $t1, -11
    bnez    $t1, .Lnofp_full
    csrrd   $t1, 0x05
    srli.d  $t1, $t1, 11
    andi    $t1, $t1, 1
    bnez    $t1, .Lnofp_full
    st.d    $t2, $t0, 8 * 14
    ld.d    $t1, $t0, {seek_off_ptr}
    move    $t2, $a1
    beqz    $a2, .Lnofp_seek_check
    ld.d    $t1, $t1, 0
    add.d   $t2, $t2, $t1
    ld.d    $t1, $t0, {seek_off_ptr}
.Lnofp_seek_check:
    blt     $t2, $zero, .Lnofp_seek_fail
    st.d    $t2, $t1, 0
    ld.d    $t1, $t0, {seek_rem}
    addi.d  $t1, $t1, -1
    st.d    $t1, $t0, {seek_rem}
    csrrd   $t1, 0x06
    addi.d  $t1, $t1, 4
    csrwr   $t1, 0x06
    move    $a0, $t2
    ld.d    $t2, $t0, 8 * 14
    csrrd   $t1, 0x32
    csrrd   $t0, 0x31
    ertn
.Lnofp_seek_fail:
    ld.d    $t2, $t0, 8 * 14
.Lnofp_full:
    .if {account_cpu}
        rdtime.d $t1, $zero
        st.d     $t1, $t0, {user_leave}
    .endif
    .irp n, 1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24,25,26,27,28,29,30,31
        .if \n != 12 && \n != 13
            st.d $r\n, $t0, 8 * \n
        .endif
    .endr
    csrrd   $t1, 0x31
    st.d    $t1, $t0, 8 * 12
    csrrd   $t1, 0x32
    st.d    $t1, $t0, 8 * 13
    csrrd   $t1, 0x06
    st.d    $t1, $t0, {pc}
    csrrd   $t1, 0x05
    st.d    $t1, $t0, {estat}
    bstrpick.d $t1, $t1, 21, 16
    addi.d  $t1, $t1, -11
    beqz    $t1, .Lnofp_skip_badv
    csrrd   $t1, 0x07
    st.d    $t1, $t0, {badv}
.Lnofp_skip_badv:
    csrrd   $t1, 0x01
    andi    $t1, $t1, 3
    st.d    $t1, $t0, {plv}

    csrrd   $sp, 0x30
    ld.d    $ra, $sp, 8
    ld.d    $tp, $sp, 16
    .irp n, 21,22,23,24,25,26,27,28,29,30,31
        ld.d $r\n, $sp, 24 + 8 * (\n - 21)
    .endr
    addi.d  $sp, $sp, 128
    ret

    .balign 4096
__la_exception:
    csrwr   $t0, 0x31
    csrrd   $t0, 0x01
    andi    $t0, $t0, 3
    beqz    $t0, __boot_exception
    csrwr   $t1, 0x32
    csrrd   $t0, 0x30
    ld.d    $t0, $t0, 0
    .if {account_cpu}
        # Both scratch registers are saved. Exclude register saves and syscall work.
        rdtime.d $t1, $zero
        st.d     $t1, $t0, {user_leave}
    .endif
    .irp n, 1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24,25,26,27,28,29,30,31
        .if \n != 12 && \n != 13
            st.d $r\n, $t0, 8 * \n
        .endif
    .endr
    csrrd   $t1, 0x31
    st.d    $t1, $t0, 8 * 12
    csrrd   $t1, 0x32
    st.d    $t1, $t0, 8 * 13
    .irp n, 0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24,25,26,27,28,29,30,31
        fst.d $f\n, $t0, {fp} + 8 * \n
    .endr
    .irp n, 0,1,2,3,4,5,6,7
        movcf2gr $t1, $fcc\n
        st.b $t1, $t0, {fcc} + \n
    .endr
    movfcsr2gr $t1, $fcsr0
    st.w    $t1, $t0, {fcsr}
    csrrd   $t1, 0x06
    st.d    $t1, $t0, {pc}
    csrrd   $t1, 0x07
    st.d    $t1, $t0, {badv}
    csrrd   $t1, 0x05
    st.d    $t1, $t0, {estat}
    csrrd   $t1, 0x01
    andi    $t1, $t1, 3
    st.d    $t1, $t0, {plv}

    csrrd   $sp, 0x30
    ld.d    $ra, $sp, 8
    ld.d    $tp, $sp, 16
    .irp n, 21,22,23,24,25,26,27,28,29,30,31
        ld.d $r\n, $sp, 24 + 8 * (\n - 21)
    .endr
    .irp n, 24,25,26,27,28,29,30,31
        fld.d $f\n, $sp, 112 + 8 * (\n - 24)
    .endr
    ld.wu   $t0, $sp, 176
    movgr2fcsr $fcsr0, $t0
    addi.d  $sp, $sp, 184
    ret

    .balign 4096
    .globl __la_refill
__la_refill:
    # TLB refill enters DA mode; the code and table addresses are physical.
    csrwr   $t0, 0x8b
    csrwr   $t1, 0x32
    .if {nx_guard}
    # A translation window is present only during a checked PLV3 run.
    csrrd   $t0, 0x33
    beqz    $t0, .Lordinary
    csrrd   $t1, 0x89
    srli.d  $t1, $t1, 14
    li.d    $t0, 0x80000000
    bne     $t1, $t0, .Lordinary
    csrrd   $t0, 0x33
    csrrd   $t1, 0x89
    bstrpick.d $t1, $t1, 13, 13
    slli.d  $t1, $t1, 13
    add.d   $t1, $t1, $t0
    move    $t0, $t1
    csrwr   $t0, 0x8c
    lu12i.w $t0, 1
    add.d   $t1, $t1, $t0
    csrwr   $t1, 0x8d
    b       .Lfill
.Lordinary:
    .endif
    # Match map_user's address width before inspecting any directory.
    csrrd   $t1, 0x89
    srli.d  $t1, $t1, {user_va_bits}
    bnez    $t1, .Linvalid
    csrrd   $t0, 0x1b
    beqz    $t0, .Linvalid
    lddir   $t0, $t0, 2
    beqz    $t0, .Linvalid
    lddir   $t0, $t0, 1
    beqz    $t0, .Linvalid
    # Load the pair directly: QEMU 8.2.2 LDPTE masks the high NX/NR bits.
    csrrd   $t1, 0x89
    srli.d  $t1, $t1, 12
    andi    $t1, $t1, 0x1fe
    alsl.d  $t0, $t1, $t0, 3
    # A pair fill must never install a valid NX sibling in guard mode.
    # Rotate bit 62 into the sign bit without losing any other PTE bits.
    .macro load_leaf offset, csr
        ld.d    $t1, $t0, \offset
        .if {nx_guard}
            rotri.d $t1, $t1, 63
            bgez    $t1, 1f
            move    $t1, $zero
1:          rotri.d $t1, $t1, 1
        .endif
        csrwr   $t1, \csr
    .endm
    .if {nx_guard}
    csrrd   $t1, 0x33
    beqz    $t1, .Lguarded_pair
    # Direct internal branches only. Keep original NX and dirty bits.
    # NR mappings use the slow path even on stores: a cached store
    # translation on stock QEMU must not grant subsequent reads.
    .macro window_leaf offset, csr
        ld.d    $t1, $t0, \offset
        rotri.d $t1, $t1, 62
        bgez    $t1, 1f
        move    $t1, $zero
1:      rotri.d $t1, $t1, 1
        # NX is now the sign bit. Preserve data permissions. Executable
        # mappings (including ELF RWE) are read-only in this window.
        # On PME retry at the original PC with the ordinary mapping.
        bltz    $t1, 2f
        bstrins.d $t1, $zero, 2, 2
2:      rotri.d $t1, $t1, 1
        csrwr   $t1, \csr
    .endm
    window_leaf 0, 0x8c
    window_leaf 8, 0x8d
    b       .Lfill
.Lguarded_pair:
    .endif
    load_leaf 0, 0x8c
    load_leaf 8, 0x8d
    .if {nx_refill}
    # QEMU 9.2.1 reads the faulting instruction again when entering PNX.
    # For a refill at the instruction PC on an NX leaf, use an invalid
    # temporary TLB entry so the retry raises a fetch fault (PIF). Never
    # change the page table or grant execute permission to a data page.
    csrrd   $t0, 0x8a          # TLBRERA includes IsTLBR in bit 0
    srli.d  $t0, $t0, 2
    csrrd   $t1, 0x89          # TLBRBADV
    srli.d  $t1, $t1, 2
    bne     $t0, $t1, .Lfill
    andi    $t0, $t0, 0x400    # bit 12 of the original address
    beqz    $t0, .Lcheck_even
    csrrd   $t1, 0x8d          # odd leaf
    b       .Lcheck_nx
.Lcheck_even:
    csrrd   $t1, 0x8c
.Lcheck_nx:
    bstrpick.d $t1, $t1, 62, 62
    bnez    $t1, .Linvalid
    .endif
    b       .Lfill
.Linvalid:
    csrwr   $zero, 0x8c
    csrwr   $zero, 0x8d
.Lfill:
    csrrd   $t0, 0x8e
    li.w    $t1, 12
    bstrins.d $t0, $t1, 5, 0
    csrwr   $t0, 0x8e
    tlbfill
    csrrd   $t1, 0x32
    csrrd   $t0, 0x8b
    ertn

    # Position-independent program copied into its own PLV3 text page.
    .balign 4
    .globl __la_probe_start
    .globl __la_probe_end
__la_probe_start:
    li.w    $a0, 17
    st.d    $a0, $sp, -16
    movgr2fr.d $f0, $a0
    li.w    $a7, 81
    syscall 0
    ld.d    $a1, $sp, -16
    movfr2gr.d $a2, $f0
    add.d   $a0, $a0, $a1
    add.d   $a0, $a0, $a2
    li.w    $a7, 82
    syscall 0
__la_probe_end:

    .balign 4
    .globl __la_spinner_start
    .globl __la_spinner_end
    .globl __la_memory_store
    .globl __la_memory_load
__la_spinner_start:
    st.d   $tp, $sp, -8
    addi.d $a0, $a0, 1
    b      __la_spinner_start
__la_memory_store:
    st.d   $a0, $sp, -16
    break  0
__la_memory_load:
    ld.d   $a0, $sp, -16
    break  0
    .if {nx_probe}
    # One user slice: the branch must reuse the existing translation.
    .globl __la_read_and_jump
__la_read_and_jump:
    .if {nx_guard}
    # Exceed four 4096-instruction batches even with a three-op loop.
    li.w   $t0, 8192
1:  ld.w   $a2, $a0, 0
    addi.w $t0, $t0, -1
    bnez   $t0, 1b
    .endif
    ld.w   $a2, $a0, 0
    jirl   $zero, $a1, 0
    .endif
    .if {nx_guard}
    .globl __la_data_access
__la_data_access:
    li.w    $t0, -32
    li.w    $t1, -2
    stptr.d $t1, $sp, -32
    ldptr.d $a0, $sp, -32
    ld.bu   $a1, $sp, -32
    ldx.h   $a2, $sp, $t0
    fld.s   $f0, $sp, -32
    movfr2gr.d $a3, $f0
    stx.w   $zero, $sp, $t0
    ld.w    $a4, $sp, -32
    st.d    $t1, $sp, -47
    ld.d    $a5, $sp, -47
    addi.d  $t0, $sp, -32
    amswap.w $a6, $t1, $t0
    ld.w    $a7, $sp, -32
    # A matching update, then a compare that must skip the store.
    ll.w    $t2, $t0, 0
    bne     $t2, $t1, 2f
    or      $t3, $zero, $zero
    sc.w    $t3, $t0, 0
2:  ll.w    $t4, $t0, 0
    bne     $t4, $t1, 3f
    sc.w    $t1, $t0, 0
3:  ld.w    $t5, $t0, 0
    # Taken BEQZ can also enter the SC arm of a lock acquisition.
    # Check a single attempt so a lost reservation is visible immediately.
    li.w    $t8, 16
    ll.w    $t6, $t0, 0
    slli.w  $t6, $t6, 0
    beqz    $t6, 4f
    break   1
4:  move    $t6, $t8
    sc.w    $t6, $t0, 0
    # A contended lock falls through BEQZ to a barrier and leaves
    # without reaching SC. Preserve the loaded value and the lock word.
    ll.w    $t8, $t0, 0
    slli.w  $t8, $t8, 0
    beqz    $t8, 5f
    dbar    0
    b       6f
5:  sc.w    $t8, $t0, 0
6:  # A failed comparison can also fall through to a barrier and
    # argument preparation. Leave the store arm out of line.
    ll.w    $t7, $t0, 0
    slli.w  $t7, $t7, 0
    beq     $t7, $zero, 7f
    dbar    0
    move    $t8, $t7
    # A matching comparison must reach the distant SC in one attempt.
    ll.w    $t7, $t0, 0
    slli.w  $t7, $t7, 0
    beq     $t7, $t8, 8f
7:  break   1
    .rept 16
    nop
    .endr
8:  move    $t7, $t8
    sc.w    $t7, $t0, 0
    bnez    $t7, 9f
    li.w    $t8, 0
9:  ld.w    $t7, $t0, 0
    li.w    $t0, 257
    st.w    $t0, $sp, -64
.Lguard_count:
    ld.w    $t0, $sp, -64
    addi.w  $t0, $t0, -1
    st.w    $t0, $sp, -64
    slli.w  $t0, $t0, 0
    blt     $zero, $t0, .Lguard_count
    li.w    $t0, -128
    li.w    $t1, -96
.Lguard_fill:
    stx.b   $t1, $sp, $t0
    addi.d  $t0, $t0, 1
    bne     $t0, $t1, .Lguard_fill
    ld.b    $t0, $sp, -97
    bne     $t0, $t1, .Lguard_bad
    # Compare before advancing. A signed word match must retain its address.
    addi.d  $t0, $sp, -256
    li.w    $t1, 7
    st.w    $t1, $t0, 0
    st.w    $t1, $t0, 4
    st.w    $t1, $t0, 8
    li.w    $t1, -1
    st.w    $t1, $t0, 12
    st.w    $zero, $t0, 16
    b       .Lguard_load
.Lguard_advance:
    addi.d  $t0, $t0, 4
.Lguard_load:
    ldptr.w $ra, $t0, 0
    beqz    $ra, .Lguard_bad
    bne     $ra, $t1, .Lguard_advance
    addi.d  $t1, $sp, -244
    bne     $t0, $t1, .Lguard_bad
    # Compare after advancing. The terminating zero must advance exactly once.
    addi.d  $t0, $sp, -256
    li.w    $t1, 8
.Lguard_scan:
    ldptr.w $ra, $t0, 0
    beq     $ra, $t1, .Lguard_bad
    addi.d  $t0, $t0, 4
    bnez    $ra, .Lguard_scan
    addi.d  $t1, $sp, -236
    bne     $t0, $t1, .Lguard_bad
    li.w    $t0, 8
.Lguard_unsigned:
    st.w    $t0, $sp, -64
    ld.w    $t1, $sp, -64
    addi.d  $t0, $t0, -1
    bgeu    $t0, $t1, .Lguard_bad
    bnez    $t0, .Lguard_unsigned
    beqz    $t0, .Lguard_done
.Lguard_bad:
    break   1
.Lguard_done:
    st.w    $t0, $sp, -64
    ld.w    $t1, $sp, -64
    break   0
    .globl __la_read_then_store
__la_read_then_store:
    ld.w    $t0, $sp, -16
    ld.w    $t1, $sp, -16
    addi.w  $t1, $t1, 1
    st.w    $t1, $sp, -16
    break   0
    .globl __la_split_store
__la_split_store:
    st.d    $zero, $sp, -4
    break   0
    .endif
__la_spinner_end:
