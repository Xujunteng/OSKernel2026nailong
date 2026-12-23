# SPDX-License-Identifier: GPL-3.0-only
# 内核 memset(dst, byte, size)，不读目标内存，不使用向量或浮点寄存器。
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
