# SPDX-License-Identifier: GPL-3.0-only
# 内核 memset(dst, byte, size)，不读目标内存，只用调用者保存的寄存器。
# 保留返回值 a0，将剩余长度记在 a2，只有对齐且剩余空间充足时才整字写入。
    .section .text.memset,"ax",@progbits
    .p2align 4
    .globl memset
    .type memset, @function
memset:
    beqz $a2, .Lfill_done
    move $a3, $a0
    li.w $a4, 16
    bltu $a2, $a4, .Lfill_bytes
    andi $a4, $a3, 7
    beqz $a4, .Lfill_pattern
.Lfill_head:
    st.b $a1, $a3, 0
    addi.d $a3, $a3, 1
    addi.d $a2, $a2, -1
    andi $a4, $a3, 7
    bnez $a4, .Lfill_head
.Lfill_pattern:
    # 先截取低字节，再把它扩展到 64 位。
    andi $a1, $a1, 255
    beqz $a1, .Lfill_aligned
    li.d $a4, 0x0101010101010101
    mul.d $a1, $a1, $a4
.Lfill_aligned:
    # 只有完整且自然对齐的大块才使用向量。短尾复用原来的标量循环。
    li.w $a4, 512
    bltu $a2, $a4, .Lfill_scalar
    andi $a5, $a3, 15
    bnez $a5, .Lfill_scalar
    vreplgr2vr.b $vr0, $a1
.Lfill_bulk:
    .irp n,0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24,25,26,27,28,29,30,31
    vst $vr0, $a3, 16 * \n
    .endr
    addi.d $a3, $a3, 512
    addi.d $a2, $a2, -512
    bgeu $a2, $a4, .Lfill_bulk
    beqz $a2, .Lfill_done
.Lfill_scalar:
    li.w $a4, 128
    bltu $a2, $a4, .Lfill_words
.Lfill_block:
    .irp off,0,8,16,24,32,40,48,56,64,72,80,88,96,104,112,120
    st.d $a1, $a3, \off
    .endr
    addi.d $a3, $a3, 128
    addi.d $a2, $a2, -128
    bgeu $a2, $a4, .Lfill_block
    beqz $a2, .Lfill_done
.Lfill_words:
    li.w $a4, 8
    bltu $a2, $a4, .Lfill_bytes
.Lfill_word:
    st.d $a1, $a3, 0
    addi.d $a3, $a3, 8
    addi.d $a2, $a2, -8
    bgeu $a2, $a4, .Lfill_word
    beqz $a2, .Lfill_done
.Lfill_bytes:
    st.b $a1, $a3, 0
    addi.d $a3, $a3, 1
    addi.d $a2, $a2, -1
    bnez $a2, .Lfill_bytes
.Lfill_done:
    jr $ra
    .size memset, .-memset

# memcpy(a0=dst, a1=src, a2=len)。仅用于不重叠的普通内存，保留返回值 a0。
# a3 为移动的目标指针，只使用调用者保存的寄存器，范围外的字节既不读也不写。
    .section .text.memcpy,"ax",@progbits
    .p2align 4
    .globl memcpy
    .type memcpy, @function
memcpy:
    beqz $a2, .Lcopy_done
    move $a3, $a0
    li.w $t4, 8
    bltu $a2, $t4, .Lcopy_bytes
    andi $a4, $a3, 7
    beqz $a4, .Lcopy_check
.Lcopy_head:
    ld.bu $t0, $a1, 0
    st.b $t0, $a3, 0
    addi.d $a1, $a1, 1
    addi.d $a3, $a3, 1
    addi.d $a2, $a2, -1
    andi $a4, $a3, 7
    bnez $a4, .Lcopy_head
    bltu $a2, $t4, .Lcopy_bytes
.Lcopy_check:
    andi $a4, $a1, 7
    bnez $a4, .Lcopy_skew
    li.w $a5, 128
    bltu $a2, $a5, .Lcopy_short
    or $a4, $a1, $a3
    andi $a4, $a4, 15
    bnez $a4, .Lcopy_short
    # 入口启用了 LSX。只在两个地址都自然对齐时复制完整块。
    # vr0..vr7 为调用者保存寄存器，用户态现场在进入 Rust 前已保存。
    li.w $a6, 512
    bltu $a2, $a6, .Lcopy_long
.Lcopy_bulk:
    .irp off,0,128,256,384
    .irp n,0,1,2,3,4,5,6,7
    vld $vr\n, $a1, \off + 16 * \n
    .endr
    .irp n,0,1,2,3,4,5,6,7
    vst $vr\n, $a3, \off + 16 * \n
    .endr
    .endr
    addi.d $a1, $a1, 512
    addi.d $a3, $a3, 512
    addi.d $a2, $a2, -512
    bgeu $a2, $a6, .Lcopy_bulk
    beqz $a2, .Lcopy_done
    bltu $a2, $a5, .Lcopy_short
.Lcopy_long:
    .irp n,0,1,2,3,4,5,6,7
    vld $vr\n, $a1, 16 * \n
    .endr
    .irp n,0,1,2,3,4,5,6,7
    vst $vr\n, $a3, 16 * \n
    .endr
    addi.d $a1, $a1, 128
    addi.d $a3, $a3, 128
    addi.d $a2, $a2, -128
    bgeu $a2, $a5, .Lcopy_long
    beqz $a2, .Lcopy_done
.Lcopy_short:
    li.w $a5, 32
    bltu $a2, $a5, .Lcopy_words
.Lcopy_four:
    .irp n,0,1,2,3
    ld.d $t\n, $a1, 8 * \n
    .endr
    .irp n,0,1,2,3
    st.d $t\n, $a3, 8 * \n
    .endr
    addi.d $a1, $a1, 32
    addi.d $a3, $a3, 32
    addi.d $a2, $a2, -32
    bgeu $a2, $a5, .Lcopy_four
    beqz $a2, .Lcopy_done
.Lcopy_words:
    bltu $a2, $t4, .Lcopy_bytes
.Lcopy_word:
    ld.d $t0, $a1, 0
    st.d $t0, $a3, 0
    addi.d $a1, $a1, 8
    addi.d $a3, $a3, 8
    addi.d $a2, $a2, -8
    bgeu $a2, $t4, .Lcopy_word
    beqz $a2, .Lcopy_done
.Lcopy_bytes:
    ld.bu $t0, $a1, 0
    st.b $t0, $a3, 0
    addi.d $a1, $a1, 1
    addi.d $a3, $a3, 1
    addi.d $a2, $a2, -1
    bnez $a2, .Lcopy_bytes
.Lcopy_done:
    jr $ra
.Lcopy_skew:
    # 先完整复制八个字节，使源向下对齐后的首次读取仍在合法范围内。
    li.w $t4, 24
    bltu $a2, $t4, .Lcopy_bytes
    .irp n,0,1,2,3,4,5,6,7
    ld.bu $t0, $a1, \n
    st.b $t0, $a3, \n
    .endr
    addi.d $a1, $a1, 8
    addi.d $a3, $a3, 8
    addi.d $a2, $a2, -8
    sub.d $a1, $a1, $a4
    slli.d $a5, $a4, 3
    li.w $a6, 64
    sub.d $a6, $a6, $a5
    li.w $t4, 16
    ld.d $t0, $a1, 0
.Lcopy_merge:
    # 只在剩余区间至少有 16 字节时加载下一字，小端拼接后写对齐的目标。
    ld.d $t1, $a1, 8
    srl.d $t2, $t0, $a5
    sll.d $t3, $t1, $a6
    or $t2, $t2, $t3
    st.d $t2, $a3, 0
    move $t0, $t1
    addi.d $a1, $a1, 8
    addi.d $a3, $a3, 8
    addi.d $a2, $a2, -8
    bgeu $a2, $t4, .Lcopy_merge
    add.d $a1, $a1, $a4
    b .Lcopy_bytes
    .size memcpy, .-memcpy
