/* SPDX-License-Identifier: GPL-3.0-only */
ENTRY(_start)

/* The probe is self-contained and uses no runtime linker or relocations. */
PHDRS {
    load PT_LOAD FILEHDR PHDRS FLAGS(7);
    interpreter PT_INTERP FLAGS(4);
    dynamic PT_DYNAMIC FLAGS(6);
}

SECTIONS {
    . = SIZEOF_HEADERS;
    .interp : { *(.interp) } :load :interpreter
    .text : { *(.text .text.*) } :load
    .rodata : { *(.rodata .rodata.*) } :load
    .dynsym : { *(.dynsym) } :load
    .gnu.hash : { *(.gnu.hash) } :load
    .hash : { *(.hash) } :load
    .dynstr : { *(.dynstr) } :load
    .dynamic : { *(.dynamic) } :load :dynamic
    .data : { *(.data .data.* .sdata .sdata.*) } :load
    .bss : { *(.bss .bss.* .sbss .sbss.*) } :load
}
