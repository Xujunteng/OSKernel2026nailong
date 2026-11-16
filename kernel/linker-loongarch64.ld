/* First-week LoongArch layout, 2026-11-16, GPL-3.0-only.
 * Segment/stack organization follows this project's rCore-derived RV layout.
 * QEMU direct-ELF boot, physical addressing; no DMW or page tables.
 * See THIRD_PARTY.md and docs/background-alignment.md. */
OUTPUT_ARCH(loongarch)
ENTRY(_start)
BASE_ADDRESS = 0x200000;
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
