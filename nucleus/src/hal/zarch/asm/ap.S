// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

    .section .text.ap_entry, "ax", @progbits
    .globl ap_real_entry
ap_real_entry:
    // Lowcore is addressed through the installed prefix with DAT off.
    lctlg   %c0, %c0, {cr0}
    lctlg   %c1, %c1, {asce}
    lctlg   %c13, %c13, {asce}
    lpswe   {return_psw}

    .globl ap_dat_entry
ap_dat_entry:
    mvc     {program}(16), {program_dat}
    mvc     {restart}(16), {restart_dat}
    llgh    %r2, {cpu_id}
    lg      %r15, {stack}
    aghi    %r15, -{frame}
    xc      0(8,%r15), 0(%r15)
    brasl   %r14, {ap_rust}
    j       .

    .section .note.GNU-stack, "", @progbits
