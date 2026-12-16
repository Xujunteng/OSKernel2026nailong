# SPDX-License-Identifier: GPL-3.0-only
# Independent PLV3 probe. The synthetic disk boots this RX ELF as its
# launcher. A child detaches a page, writes it, execs a small helper and
# then returns to the same inode via execve.
    .text
    .globl _start
_start:
    la.local $s0, token
    ld.bu    $t0, $s0, 0
    .ifdef helper
    li.w     $t1, 73
    bne      $t0, $t1, fail
    li.w     $a0, 1
    la.local $a1, short_ok
    li.w     $a2, 16
    li.w     $a7, 64
    syscall  0
    la.local $a0, path
    b        replace
    .else
    li.w     $t1, 42
    bne      $t0, $t1, fail
    ld.d     $t0, $sp, 0
    li.w     $t1, 1
    beq      $t0, $t1, success_child  # execve supplied just argv[0]
    li.w     $a0, 17
    move     $a1, $zero
    move     $a2, $zero
    move     $a3, $zero
    move     $a4, $zero
    li.w     $a7, 220                 # clone(SIGCHLD)
    syscall  0
    bltz     $a0, fail
    beqz     $a0, child
    move     $s1, $a0
    addi.d   $sp, $sp, -16
    move     $a1, $sp
    move     $a2, $zero
    move     $a3, $zero
    li.w     $a7, 260                 # wait4
    syscall  0
    bne      $a0, $s1, fail
    ld.w     $t0, $sp, 0
    bnez     $t0, fail
    ld.bu    $t0, $s0, 0
    li.w     $t1, 42
    bne      $t0, $t1, fail
    li.w     $a0, 1
    la.local $a1, ok
    li.w     $a2, 16
    li.w     $a7, 64
    syscall  0
    b        success
child:
    move     $a0, $s0
    li.w     $a1, 4096
    li.w     $a2, 3
    li.w     $a7, 226                 # mprotect(RW)
    syscall  0
    bnez     $a0, fail
    li.w     $t0, 99
    st.b     $t0, $s0, 0
    ld.bu    $t1, $s0, 0
    bne      $t0, $t1, fail
    la.local $a0, short_path
    .endif
replace:
    addi.d   $sp, $sp, -16
    st.d     $a0, $sp, 0
    st.d     $zero, $sp, 8
    move     $a1, $sp
    addi.d   $a2, $sp, 8
    li.w     $a7, 221                 # execve
    syscall  0
fail:
    li.w     $a0, 1
    b        done
success_child:
    li.w     $a0, 1
    la.local $a1, child_ok
    li.w     $a2, 16
    li.w     $a7, 64
    syscall  0
success:
    move     $a0, $zero
done:
    li.w     $a7, 93
    syscall  0
path:     .asciz "/busybox"
short_path: .asciz "/short"
short_ok: .ascii "helper text=073\n"
ok:       .ascii "parent text=042\n"
child_ok: .ascii "execve text=042\n"
    .balign 4096
token:
    .ifdef helper
    .byte 73
    .else
    .byte 42
    .endif
