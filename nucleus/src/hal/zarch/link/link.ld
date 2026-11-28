/* SPDX-License-Identifier: Apache-2.0 */
/* Copyright (C) 2026 assembler-0 */

OUTPUT_FORMAT("elf64-s390", "elf64-s390", "elf64-s390")
OUTPUT_ARCH(s390:64-bit)
ENTRY("asm!__hal_entry_nucleus64")

PHDRS {
    entry_seg     PT_LOAD FLAGS(0x00800005);  /* ZXVL_PFLAGS_ENTRY: PF_X|PF_R + bit23 */
    nucleus_text  PT_LOAD FLAGS(0x00000005);  /* PF_X|PF_R  — kernel .text            */
    nucleus_ro    PT_LOAD FLAGS(0x00000004);  /* PF_R       — kernel .rodata           */
    nucleus_data  PT_LOAD FLAGS(0x00000006);  /* PF_R|PF_W  — kernel .data             */
    nucleus_bss   PT_LOAD FLAGS(0x00000006);  /* PF_R|PF_W  — kernel .bss              */
}

PAGE = 4096;
"ld!PAGE" = PAGE;
"ld!__affine_vma_base" = 0xFFFF800000100000;

SECTIONS {
    . = "ld!__affine_vma_base";
    "ld!__affine_vma_start" = .;

    .text.entry ALIGN(PAGE) : {
        KEEP(*(.text.entry))
        . = ALIGN(PAGE);
    } :entry_seg

    .text ALIGN(PAGE) : {
        *(.text .text.*)
        . = ALIGN(PAGE);
    } :nucleus_text
    "ld!__text_end" = .;

    .rodata ALIGN(PAGE) : {
        "ld!__rodata_start" = .;
        *(.rodata .rodata.*)
        "ld!__rodata_end" = .;
    } :nucleus_ro

    .ex_table ALIGN(8) : {
        "ld!__ex_table_start" = .;
        KEEP(*(.ex_table))
        "ld!__ex_table_end" = .;
    } :nucleus_ro

    ASSERT(SIZEOF(.ex_table) % 24 == 0, "INVALID PROGRAM FIXUP TABLE SIZE")

    .data ALIGN(PAGE) : {
        "ld!__data_start" = .;
        *(.data .data.*)
        "ld!__data_end" = .;
        . = ALIGN(PAGE);
    } :nucleus_data

    .bss ALIGN(PAGE) : {
        "ld!__bss_start" = .;
        *(COMMON)
        *(.bss.ipl_stack .bss.ipl_stack.*)
        *(.bss .bss.*)
        . = ALIGN(PAGE);
        "ld!__bss_end" = .;
    } :nucleus_bss

    "ld!__affine_vma_end" = .;

    /DISCARD/ : {
        *(.eh_frame)
        *(.eh_frame_hdr)
    }
}
