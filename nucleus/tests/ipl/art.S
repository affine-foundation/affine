// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

    .section .rodata.ipl_art,"a",@progbits
    .balign 2
    .globl art_probe_start
    .globl art_probe_end
art_probe_start:
    sar     %a5,%r2
    llilf   %r0,0x00010041
    lghi    %r7,8
    mvcos   0(%r3),0(%r5),%r7
    lg      %r8,0(%r3)
    cgr     %r8,%r4
    jne     .Lbad
    ltgr    %r6,%r6
    jz      .Lexit
    stg     %r6,0(%r3)
    llilf   %r0,0x00410001
    mvcos   0(%r5),0(%r3),%r7
    llilf   %r0,0x00010041
    mvcos   0(%r3),0(%r5),%r7
    lg      %r8,0(%r3)
    cgr     %r8,%r6
    jne     .Lbad
.Lexit:
    lghi    %r3,0
    j       .Lsvc
.Lbad:
    lghi    %r3,1
.Lsvc:
    lghi    %r1,{exit_selector}
    lghi    %r2,0
    lghi    %r4,0
    lghi    %r5,0
    lghi    %r6,0
    svc     0
art_probe_end:
