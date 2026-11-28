/* SPDX-License-Identifier: Apache-2.0 */
/* Copyright (C) 2026 assembler-0 */

ENTRY(child_entry)

PHDRS {
    code PT_LOAD FLAGS(5);
    constants PT_LOAD FLAGS(4);
    stack PT_GNU_STACK FLAGS(6);
}

SECTIONS {
    . = 0x00400000;
    .text : {
        KEEP(*(.text.entry))
        *(.text .text.*)
    } :code
    ASSERT(SIZEOF(.text) <= 0x2000, "CHILD TEXT EXCEEDS TWO PAGES")

    . = 0x00402000;
    .rodata : {
        *(.rodata .rodata.*)
        BYTE(0)
    } :constants
    ASSERT(SIZEOF(.rodata) <= 0x1000, "CHILD CONSTANTS EXCEED ONE PAGE")
    .data : { *(.data .data.* .sdata .sdata.* .got .got.*) } :constants
    .bss : { *(.bss .bss.* .sbss .sbss.* COMMON) } :constants
    ASSERT(SIZEOF(.data) == 0 && SIZEOF(.bss) == 0, "CHILD REQUIRES WRITABLE IMAGE STORAGE")
    /DISCARD/ : { *(.eh_frame .eh_frame_hdr .comment) }
}
