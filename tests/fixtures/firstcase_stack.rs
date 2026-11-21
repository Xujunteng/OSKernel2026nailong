#![no_std]
#![no_main]

use core::arch::global_asm;

global_asm!(r#"
    .section .text.entry
    .global _start
    .balign 4
_start:
    andi t0, sp, 15
    bnez t0, fail
    ld t0, 0(sp)
    li t1, 1
    bne t0, t1, fail
    ld t0, 16(sp)
    bnez t0, fail
    ld t0, 24(sp)
    bnez t0, fail
    ld t0, 8(sp)
    la t1, expected
check_arg:
    lbu t2, 0(t0)
    lbu t3, 0(t1)
    bne t2, t3, fail
    beqz t2, arg_ok
    addi t0, t0, 1
    addi t1, t1, 1
    j check_arg
arg_ok:
    li a0, 1
    la a1, message
    li a2, 17
    li a7, 64
    ecall
    li t0, 17
    bne a0, t0, fail
    li a0, 0
    j exit
fail:
    li a0, 17
exit:
    li a7, 93
    ecall
    j fail
    .section .rodata
expected:
    .asciz "/musl/basic/write"
message:
    .ascii "STACK PROBE PASS\n"
"#);

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    loop { core::hint::spin_loop() }
}
