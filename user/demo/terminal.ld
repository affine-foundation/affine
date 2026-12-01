/* SPDX-License-Identifier: Apache-2.0 */

ENTRY(_start)

PHDRS {
    code PT_LOAD FLAGS(5);
    constants PT_LOAD FLAGS(4);
    stack PT_GNU_STACK FLAGS(6);
}

SECTIONS {
    . = 0x00400000;
    .text : { KEEP(*(.text.entry)) *(.text .text.*) } :code
    .rodata ALIGN(0x1000) : { *(.rodata .rodata.*) } :constants
    .data : { *(.data .data.* .sdata .sdata.* .got .got.*) } :constants
    .bss : { *(.bss .bss.* .sbss .sbss.* COMMON) } :constants
    ASSERT(SIZEOF(.data) == 0 && SIZEOF(.bss) == 0, "TERMINAL REQUIRES WRITABLE IMAGE STORAGE")
    /DISCARD/ : { *(.eh_frame .eh_frame_hdr .comment) }
}
