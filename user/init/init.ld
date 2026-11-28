/* SPDX-License-Identifier: Apache-2.0 */
/* Copyright (C) 2026 assembler-0 */

ENTRY(_start)

PHDRS {
    code PT_LOAD FLAGS(5);
    constants PT_LOAD FLAGS(4);
    writable PT_LOAD FLAGS(6);
    stack PT_GNU_STACK FLAGS(6);
}

SECTIONS {
    . = 0x10000;
    .text : { *(.text .text.*) } :code
    .rodata ALIGN(0x1000) : { *(.rodata .rodata.*) } :constants
    . = ALIGN(0x1000);
    .data : { *(.data .data.* .sdata .sdata.* .got .got.*) } :writable
    .bss : { *(.bss .bss.* .sbss .sbss.* COMMON) } :writable
    /DISCARD/ : { *(.eh_frame .eh_frame_hdr .comment) }
}
