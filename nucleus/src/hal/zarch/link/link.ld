/* SPDX-License-Identifier: Apache-2.0 */
/* Copyright (C) 2026 assembler-0 */

OUTPUT_FORMAT("elf64-s390", "elf64-s390", "elf64-s390")
OUTPUT_ARCH(s390:64-bit)
ENTRY("asm!__affine_start_kernel64")

PHDRS {
    hs_seg        PT_LOAD FLAGS(0x00400005);  /* ZXVL_PFLAGS_HS:    PF_X|PF_R + bit22 */
    entry_seg     PT_LOAD FLAGS(0x00800005);  /* ZXVL_PFLAGS_ENTRY: PF_X|PF_R + bit23 */
    nucleus_text  PT_LOAD FLAGS(0x00000005);  /* PF_X|PF_R  — kernel .text            */
    nucleus_ro    PT_LOAD FLAGS(0x00000004);  /* PF_R       — kernel .rodata           */
    nucleus_data  PT_LOAD FLAGS(0x00000006);  /* PF_R|PF_W  — kernel .data             */
    nucleus_bss   PT_LOAD FLAGS(0x00000006);  /* PF_R|PF_W  — kernel .bss              */
    lock_seg      PT_LOAD FLAGS(0x00100006);  /* ZXVL_PFLAGS_LOCK:  PF_R|PF_W + bit20  */
    checksums_seg PT_LOAD FLAGS(0x00200004);  /* ZXVL_PFLAGS_CKSUM: PF_R + bit21       */
}

PAGE = 4096;
"ld!PAGE" = PAGE;
"ld!__affine_vma_base" = 0xFFFF800000100000;

SECTIONS {
    . = "ld!__affine_vma_base";
    "ld!__affine_vma_start" = .;

    "ld!__text_start" = .;
    .text.handshake ALIGN(PAGE) : {
        KEEP(*(.text.handshake))
        . = ALIGN(PAGE);
    } :hs_seg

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

    .data ALIGN(PAGE) : {
        "ld!__data_start" = .;
        *(.data .data.*)
        "ld!__data_end" = .;
        . = ALIGN(PAGE);
    } :nucleus_data

    .bss ALIGN(PAGE) : {
        "ld!__bss_start" = .;
        *(COMMON)
        *(.bss.boot_stack .bss.boot_stack.*)
        *(.bss .bss.*)
        . = ALIGN(PAGE);
        "ld!__bss_end" = .;
    } :nucleus_bss

    .zxfl_lock ALIGN(PAGE) : {
        LONG(0xCCBBCC35)
        LONG(0x5A58464C)
        . += 0x1000 - 8;
        LONG(0xE5664311)
        . = ALIGN(PAGE);
    } :lock_seg

    .zxvl_checksums ALIGN(PAGE) : {
        KEEP(*(.zxvl_checksums))
        . = ALIGN(PAGE);
    } :checksums_seg

    "ld!__affine_vma_end" = .;

    /DISCARD/ : {
        *(.eh_frame)
        *(.eh_frame_hdr)
    }
}