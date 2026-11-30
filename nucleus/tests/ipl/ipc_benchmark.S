// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

    .section .rodata.ipl_ipc_benchmark,"a",@progbits
    .balign 2
    .globl ipc_benchmark_caller
    .globl ipc_benchmark_scheduled
    .globl ipc_benchmark_caller_done
    .globl ipc_benchmark_caller_end
    .globl ipc_benchmark_callee
    .globl ipc_benchmark_callee_basic
    .globl ipc_benchmark_callee_end

// r6: writable TOD samples; r7: rounds; r10: exit via SVC when scheduled.
ipc_benchmark_caller:
    stck    0(%r6)
    jnz     .Lfailed
.Lround:
    lghi    %r2,{request_first}
    lghi    %r5,{request_second}
    lghi    %r8,{request_third}
    pc      0
    cghi    %r0,{reply_first}
    jne     .Lfailed
    cghi    %r1,{reply_second}
    jne     .Lfailed
    cghi    %r15,{reply_third}
    jne     .Lfailed
    brctg   %r7,.Lround
    stck    8(%r6)
    jnz     .Lfailed
    lghi    %r0,1
    j       .Ldone
.Lfailed:
    lghi    %r0,0
.Ldone:
    ltgr    %r10,%r10
    jnz     .Lipc_benchmark_exit
    .short  0
ipc_benchmark_caller_done:
ipc_benchmark_scheduled:
    lgr     %r6,%r2
    lgr     %r7,%r3
    lghi    %r10,1
    j       ipc_benchmark_caller
.Lipc_benchmark_exit:
    lghi    %r1,{thread_exit}
    lghi    %r2,0
    lgr     %r3,%r0
    lghi    %r4,0
    lghi    %r5,0
    lghi    %r6,0
    svc     0
    .short  0
ipc_benchmark_caller_end:

// PR preserves callee results in r0, r1 and r15. The basic PC supplies
// the old PKM and ASN in the low word of r3 and the return PSW in r14.
ipc_benchmark_callee:
    lgr     %r0,%r8
    lgr     %r1,%r5
    lgr     %r15,%r2
    pr
ipc_benchmark_callee_basic:
    lgr     %r0,%r8
    lgr     %r1,%r5
    lgr     %r15,%r2
    iihf    %r3,{caller_instance}
    pti     %r3,%r14
ipc_benchmark_callee_end:

    .section .note.GNU-stack,"",@progbits
