# SPDX-License-Identifier: GPL-3.0-only
# 内核 memset(dst, byte, size)，只用调用者保存的通用寄存器。
# a0 保留原始地址。a3 是游标，a2 始终是尚可写的字节数。
    .section .text.memset,"ax",@progbits
    .p2align 4
    .globl memset
    .type memset, @function
memset:
    beqz a2, .Lfill_done
    mv a3, a0
    li a4, 16
    bltu a2, a4, .Lfill_bytes
    andi a4, a3, 7
    beqz a4, .Lfill_pattern
.Lfill_head:
    sb a1, 0(a3)
    addi a3, a3, 1
    addi a2, a2, -1
    andi a4, a3, 7
    bnez a4, .Lfill_head
.Lfill_pattern:
    # 仅低 8 位有效。进入此处时至少剩余 9 字节。
    andi a1, a1, 255
    beqz a1, .Lfill_aligned
    li a4, 0x0101010101010101
    mul a1, a1, a4
.Lfill_aligned:
    # 内核栈复用仍完整清零，仅将大区间的循环步长提高到 1 KiB。
    li a4, 1024
    bltu a2, a4, .Lfill_short
.Lfill_long:
    .irp base,0,128,256,384,512,640,768,896
    .irp off,0,8,16,24,32,40,48,56,64,72,80,88,96,104,112,120
    sd a1, \base+\off(a3)
    .endr
    .endr
    addi a3, a3, 1024
    addi a2, a2, -1024
    bgeu a2, a4, .Lfill_long
    beqz a2, .Lfill_done
.Lfill_short:
    li a4, 128
    bltu a2, a4, .Lfill_words
.Lfill_block:
    .irp off,0,8,16,24,32,40,48,56,64,72,80,88,96,104,112,120
    sd a1, \off(a3)
    .endr
    addi a3, a3, 128
    addi a2, a2, -128
    bgeu a2, a4, .Lfill_block
    beqz a2, .Lfill_done
.Lfill_words:
    li a4, 8
    bltu a2, a4, .Lfill_bytes
.Lfill_word:
    sd a1, 0(a3)
    addi a3, a3, 8
    addi a2, a2, -8
    bgeu a2, a4, .Lfill_word
    beqz a2, .Lfill_done
.Lfill_bytes:
    sb a1, 0(a3)
    addi a3, a3, 1
    addi a2, a2, -1
    bnez a2, .Lfill_bytes
.Lfill_done:
    ret
    .size memset, .-memset

# 内核 memcpy(dst, src, len)，源和目标有效且不重叠。保留 a0，a3 跟踪写指针。
# 所有宽访存都按自然边界对齐，重叠区间仍由原有 memmove 处理。
    .section .text.memcpy,"ax",@progbits
    .p2align 4
    .globl memcpy
    .type memcpy, @function
memcpy:
    beqz a2, .Lcopy_done
    mv a3, a0
    or a4, a3, a1
    andi a4, a4, 7
    beqz a4, .Lcopy_aligned
    li a4, 16
    bltu a2, a4, .Lcopy_tail
    andi a4, a3, 7
    beqz a4, .Lcopy_check
.Lcopy_head:
    lbu t0, 0(a1)
    sb t0, 0(a3)
    addi a1, a1, 1
    addi a3, a3, 1
    addi a2, a2, -1
    andi a4, a3, 7
    bnez a4, .Lcopy_head
.Lcopy_check:
    andi a4, a1, 7
    bnez a4, .Lcopy_skew
.Lcopy_aligned:
    .macro b_copy_64 off
    ld a4, \off+0(a1)
    ld a5, \off+8(a1)
    ld a6, \off+16(a1)
    ld a7, \off+24(a1)
    ld t0, \off+32(a1)
    ld t1, \off+40(a1)
    ld t2, \off+48(a1)
    ld t3, \off+56(a1)
    sd a4, \off+0(a3)
    sd a5, \off+8(a3)
    sd a6, \off+16(a3)
    sd a7, \off+24(a3)
    sd t0, \off+32(a3)
    sd t1, \off+40(a3)
    sd t2, \off+48(a3)
    sd t3, \off+56(a3)
    .endm
    # 只有两端对齐且确有 1024 字节可复制时才进入大块路径。
    li t4, 1024
    bltu a2, t4, .Lcopy_short
.Lcopy_long:
    .irp off,0,64,128,192,256,320,384,448,512,576,640,704,768,832,896,960
    b_copy_64 \off
    .endr
    addi a1, a1, 1024
    addi a3, a3, 1024
    addi a2, a2, -1024
    bgeu a2, t4, .Lcopy_long
    beqz a2, .Lcopy_done
.Lcopy_short:
    li t4, 128
    bltu a2, t4, .Lcopy_medium
.Lcopy_block:
    # 分组加载后再写回，避免逐字在两个相同页内偏移之间往返切换。
    b_copy_64 0
    b_copy_64 64
    .purgem b_copy_64
    addi a1, a1, 128
    addi a3, a3, 128
    addi a2, a2, -128
    bgeu a2, t4, .Lcopy_block
    beqz a2, .Lcopy_done
.Lcopy_medium:
    li a4, 32
    bltu a2, a4, .Lcopy_words
.Lcopy_four:
    ld t0, 0(a1)
    ld t1, 8(a1)
    ld t2, 16(a1)
    ld t3, 24(a1)
    sd t0, 0(a3)
    sd t1, 8(a3)
    sd t2, 16(a3)
    sd t3, 24(a3)
    addi a1, a1, 32
    addi a3, a3, 32
    addi a2, a2, -32
    bgeu a2, a4, .Lcopy_four
    beqz a2, .Lcopy_done
.Lcopy_words:
    li a4, 8
    bltu a2, a4, .Lcopy_bytes
.Lcopy_word:
    ld t0, 0(a1)
    sd t0, 0(a3)
    addi a1, a1, 8
    addi a3, a3, 8
    addi a2, a2, -8
    bgeu a2, a4, .Lcopy_word
    beqz a2, .Lcopy_done
.Lcopy_bytes:
    lbu t0, 0(a1)
    sb t0, 0(a3)
    addi a1, a1, 1
    addi a3, a3, 1
    addi a2, a2, -1
    bnez a2, .Lcopy_bytes
.Lcopy_done:
    ret
.Lcopy_skew:
    # 目标已对齐，a4 是源地址的 1..7 字节偏移。先逐字节推进 8 字节，
    # 使源向下对齐后的首次加载完全落在可读范围内。
    li t4, 24
    bltu a2, t4, .Lcopy_tail
    .irp off,0,1,2,3,4,5,6,7
    lbu t0, \off(a1)
    sb t0, \off(a3)
    .endr
    addi a1, a1, 8
    addi a3, a3, 8
    addi a2, a2, -8
    sub a1, a1, a4
    slli a5, a4, 3
    li a6, 64
    sub a6, a6, a5
    li a7, 16
    ld t0, 0(a1)
.Lcopy_merge:
    # 小端拼接。仅在实际剩余长度至少 16 字节时才读第二个字。
    ld t1, 8(a1)
    srl t2, t0, a5
    sll t3, t1, a6
    or t2, t2, t3
    sd t2, 0(a3)
    mv t0, t1
    addi a1, a1, 8
    addi a3, a3, 8
    addi a2, a2, -8
    bgeu a2, a7, .Lcopy_merge
    add a1, a1, a4
.Lcopy_tail:
    li t4, 8
    bltu a2, t4, .Lcopy_bytes
    .irp off,0,1,2,3,4,5,6,7
    lbu t0, \off(a1)
    sb t0, \off(a3)
    .endr
    addi a1, a1, 8
    addi a3, a3, 8
    addi a2, a2, -8
    bgeu a2, t4, .Lcopy_tail
    bnez a2, .Lcopy_bytes
    ret
    .size memcpy, .-memcpy
