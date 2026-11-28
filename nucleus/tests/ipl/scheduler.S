// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

    .section .rodata.ipl_scheduler,"a",@progbits
    .machine z13
    .balign 2

    .macro switch_program name, marker
    .globl scheduler_\name\()_start
    .globl scheduler_\name\()_end
scheduler_\name\()_start:
    vlgvg   %r7,%v0,0
    ltgr    %r7,%r7
    jnz     .Lbad\@
    efpc    %r7
    ltgr    %r7,%r7
    jnz     .Lbad\@
    ear     %r7,%a1
    ltgr    %r7,%r7
    jnz     .Lbad\@
    lgr     %r9,%r2
    lghi    %r7,\marker
    vlvgg   %v0,%r7,0
    vlvgg   %v31,%r7,0
    sfpc    %r7
    sar     %a1,%r7
    lghi    %r1,{yield_selector}
    lghi    %r2,0
    lghi    %r3,0
    svc     0
    vlgvg   %r3,%v0,0
    vlgvg   %r8,%v31,0
    cghi    %r3,\marker
    jne     .Lbad\@
    cghi    %r8,\marker
    jne     .Lbad\@
    cghi    %r7,\marker
    jne     .Lbad\@
    efpc    %r8
    cghi    %r8,\marker
    jne     .Lbad\@
    ear     %r8,%a1
    cghi    %r8,\marker
    jne     .Lbad\@
    lghi    %r1,{obj_info}
    lgr     %r2,%r9
    lghi    %r3,0
    svc     0
    ltgr    %r2,%r2
    jnz     .Lbad\@
    lghi    %r1,{exit_selector}
    lghi    %r2,0
    lghi    %r3,\marker
    lghi    %r4,0
    lghi    %r5,0
    lghi    %r6,0
    svc     0
.Lbad\@:
    .short  0
scheduler_\name\()_end:
    .endm

    switch_program first,1
    switch_program second,2

    .globl scheduler_busy_start
    .globl scheduler_busy_end
scheduler_busy_start:
    j       scheduler_busy_start
scheduler_busy_end:

    .globl scheduler_fault_start
    .globl scheduler_fault_end
scheduler_fault_start:
    .short  0
scheduler_fault_end:

    .globl scheduler_revoked_wait_start
    .globl scheduler_revoked_wait_end
scheduler_revoked_wait_start:
    lgr     %r1,%r3
    lghi    %r3,0
    lghi    %r4,0
    lghi    %r5,0
    lghi    %r6,0
    svc     0
    lgr     %r3,%r2
    lghi    %r1,{exit_selector}
    lghi    %r2,0
    lghi    %r4,0
    lghi    %r5,0
    lghi    %r6,0
    svc     0
    .short  0
scheduler_revoked_wait_end:

    .section .note.GNU-stack,"",@progbits
