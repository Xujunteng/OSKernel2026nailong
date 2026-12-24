# SPDX-License-Identifier: GPL-3.0-only
# 仅用于启动自检。SIE 已关闭，原入口采用直接模式。异常返回时只对
# 指定探测指令的非法指令异常作回退，其余异常交回原来的启动异常入口。
    .section .text.__rv_probe_zero,"ax",@progbits
    .balign 4
    .globl __rv_probe_zero
    .type __rv_probe_zero,@function
__rv_probe_zero:
    csrr t0, sstatus
    andi t1, t0, 2
    bnez t1, .Lzero_unavailable
    csrr t1, stvec
    andi t2, t1, 3
    bnez t2, .Lzero_unavailable
    csrr t2, scause
    csrr t3, stval
    csrr t4, sepc
    lla t5, .Lzero_trap
    csrw stvec, t5
    csrr t6, stvec
    bne t5, t6, .Lzero_denied
    .option push
    .option arch, +zicboz
.Lzero_probe:
    cbo.zero 0(a0)
    .option pop
    li a0, 1
    j .Lzero_restore

    .balign 4
.Lzero_trap:
    csrr t6, sepc
    lla t5, .Lzero_probe
    bne t5, t6, .Lzero_unexpected
    csrr t6, scause
    li t5, 2
    bne t5, t6, .Lzero_unexpected
    lla t5, .Lzero_denied
    csrw sepc, t5
    sret
.Lzero_denied:
    li a0, 0
.Lzero_restore:
    csrw stvec, t1
    csrw scause, t2
    csrw stval, t3
    csrw sepc, t4
    csrw sstatus, t0
    ret
.Lzero_unexpected:
    csrw stvec, t1
    jr t1
.Lzero_unavailable:
    li a0, 0
    ret
    .size __rv_probe_zero, .-__rv_probe_zero
