// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

    .section .text.handshake, "ax", @progbits
    .globl "asm!__affine_handshake"
"asm!__affine_handshake":
    llihf   %r0, 0xA5F0C3E1
    iilf    %r0, 0xB2D49687
    xgr     %r2, %r0
    lgr     %r0, %r2
    sllg    %r0, %r0, 17
    srlg    %r1, %r2, 47
    ogr     %r0, %r1
    llihf   %r1, 0xDEADBEEF
    iilf    %r1, 0x0BADF00D
    lgr     %r2, %r0
    agr     %r2, %r1
    br      %r14

    .section .text.entry, "ax", @progbits
    .globl "asm!__affine_start_kernel64"
"asm!__affine_start_kernel64":
    larl    %r2, "ld!__bss_start"
    larl    %r3, "ld!__bss_end"
    sgr     %r3, %r2                       // R3 = BSS size in bytes
    jz      .Lbss_done
    lgr     %r4, %r2                       // R4 = source (same as dest)
    sgr     %r5, %r5                       // R5 = 0 (source length 0 + pad byte 0x00)
.Lmvcl_retry:
    mvcl    %r2, %r4
    jo      .Lmvcl_retry
.Lbss_done:

    lgr     %r2, %r11
    larl    %r15, "asm!__affine_boot_stack_top"
    aghi    %r15, -160                     // 160-byte register save area

    stctg   %c0, %c0, 0(%r15)
    lg      %r1, 0(%r15)
    iilf    %r0, 0x00060000
    ogr     %r1, %r0
    stg     %r1, 0(%r15)
    lctlg   %c0, %c0, 0(%r15)

    sgr     %r0, %r0
    stg     %r0, 0(%r15)
    stg     %r0, 112(%r15)

    lgr     %r2, %r11
    brasl   %r14, "rs!__affine_start_kernel64"

.Lhalt:
    larl    %r1, .Ldisabled_wait_psw
    lpswe   0(%r1)
    j       .Lhalt

    .align 8
.Ldisabled_wait_psw:
    .quad   {psw_mask_disabled_wait}, 0x0000000000000000

    .section .bss.boot_stack, "aw", @nobits
    .align 16
    .globl "asm!__affine_boot_stack"
"asm!__affine_boot_stack":
    .skip   {boot_stack_size}
    .globl "asm!__affine_boot_stack_top"
"asm!__affine_boot_stack_top":

    .section .note.GNU-stack, "", @progbits