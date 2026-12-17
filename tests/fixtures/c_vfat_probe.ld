/* SPDX-License-Identifier: GPL-3.0-only */
ENTRY(_start)
PHDRS { load PT_LOAD FILEHDR PHDRS FLAGS(7); }
SECTIONS {
    . = (DEFINED(probe_base) ? probe_base : 0x10000) + SIZEOF_HEADERS;
    .text : { *(.text .text.*) } :load
    .rodata : { *(.rodata .rodata.*) *(.srodata .srodata.*) } :load
    .data : { *(.data .data.*) *(.sdata .sdata.*) *(.got .got.*) } :load
    .bss : { *(.bss .bss.*) *(.sbss .sbss.*) } :load
    /DISCARD/ : { *(.eh_frame .eh_frame_hdr) }
}
