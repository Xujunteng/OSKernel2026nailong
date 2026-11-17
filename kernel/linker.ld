/* Adapted from rCore-Tutorial-v3/ch1/src/linker-qemu.ld,
 * commit 85fe952a04c4b671fef1beb2f470591ae7ea5123, GPL-3.0.
 * Modified 2026-11-16: explicit global pointer, KEEP entry, precise BSS end.
 * See THIRD_PARTY.md. */
OUTPUT_ARCH(riscv)
ENTRY(_start)
BASE_ADDRESS = 0x80200000;
SECTIONS
{
    . = BASE_ADDRESS;
    skernel = .;
    stext = .;
    .text : { KEEP(*(.text.entry)) *(.text .text.*) }
    . = ALIGN(4K);
    etext = .;
    srodata = .;
    .rodata : { *(.rodata .rodata.*) *(.srodata .srodata.*) }
    . = ALIGN(4K);
    erodata = .;
    sdata = .;
    __global_pointer$ = . + 0x800;
    .data : { *(.data .data.*) *(.sdata .sdata.*) }
    . = ALIGN(4K);
    edata = .;
    .bss (NOLOAD) : {
        *(.bss.stack)
        sbss = .;
        *(.bss .bss.*) *(.sbss .sbss.*) *(COMMON)
        ebss = .;
    }
    . = ALIGN(4K);
    ekernel = .;
    /DISCARD/ : { *(.eh_frame) }
}
