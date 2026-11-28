// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

    // s390x ELF ABI leaf routines. Copies and fills preserve R2 as the
    // destination and return value. All routines use only volatile registers.
    .text
    .p2align 4
    .globl memcpy
    .type memcpy,@function
    .type {copy_forward},@function
memcpy:
{copy_forward}:
    ltgr    %r4,%r4
    jz      .Lcopy_done
    lgr     %r1,%r2
    clgfi   %r4,256
    jl      .Lcopy_tail
.Lcopy_full:
    mvc     0(256,%r1),0(%r3)
    la      %r1,256(%r1)
    la      %r3,256(%r3)
    aghi    %r4,-256
    clgfi   %r4,256
    jnl     .Lcopy_full
    ltgr    %r4,%r4
    jz      .Lcopy_done
.Lcopy_tail:
    aghi    %r4,-1
    exrl    %r4,.Lcopy_template
.Lcopy_done:
    br      %r14
.Lcopy_template:
    mvc     0(1,%r1),0(%r3)
    .size memcpy,.-memcpy
    .size {copy_forward},.-{copy_forward}

    .p2align 4
    .type {copy_backward},@function
{copy_backward}:
    la      %r1,0(%r4,%r2)
    la      %r3,0(%r4,%r3)
.Lbackward:
    aghi    %r1,-1
    aghi    %r3,-1
    mvc     0(1,%r1),0(%r3)
    brctg   %r4,.Lbackward
    br      %r14
    .size {copy_backward},.-{copy_backward}

    .p2align 4
    .type {copy_right_to_left},@function
{copy_right_to_left}:
    la      %r1,0(%r4,%r2)
    la      %r3,0(%r4,%r3)
    clgfi   %r4,256
    jl      .Lright_to_left_tail
    lghi    %r0,255
.Lright_to_left_full:
    aghi    %r1,-256
    aghi    %r3,-256
    .insn   sse,0xe50a00000000,0(%r1),0(%r3)
    aghi    %r4,-256
    clgfi   %r4,256
    jnl     .Lright_to_left_full
    ltgr    %r4,%r4
    jz      .Lright_to_left_done
.Lright_to_left_tail:
    lgr     %r0,%r4
    sgr     %r3,%r4
    aghi    %r0,-1
    .insn   sse,0xe50a00000000,0(%r2),0(%r3)
.Lright_to_left_done:
    br      %r14
    .size {copy_right_to_left},.-{copy_right_to_left}

    .p2align 4
    .globl memset
    .type memset,@function
memset:
    ltgr    %r4,%r4
    jz      .Lset_done
    lgr     %r1,%r2
    tmll    %r3,255
    jz      .Lzero
    clgfi   %r4,256
    jl      .Lfill_tail
.Lfill_full:
    stc     %r3,0(%r1)
    mvc     1(255,%r1),0(%r1)
    la      %r1,256(%r1)
    aghi    %r4,-256
    clgfi   %r4,256
    jnl     .Lfill_full
    ltgr    %r4,%r4
    jz      .Lset_done
.Lfill_tail:
    stc     %r3,0(%r1)
    aghi    %r4,-1
    jz      .Lset_done
    aghi    %r4,-1
    exrl    %r4,.Lfill_template
    br      %r14
.Lzero:
    clgfi   %r4,256
    jl      .Lzero_tail
.Lzero_full:
    xc      0(256,%r1),0(%r1)
    la      %r1,256(%r1)
    aghi    %r4,-256
    clgfi   %r4,256
    jnl     .Lzero_full
    ltgr    %r4,%r4
    jz      .Lset_done
.Lzero_tail:
    aghi    %r4,-1
    exrl    %r4,.Lzero_template
.Lset_done:
    br      %r14
.Lfill_template:
    mvc     1(1,%r1),0(%r1)
.Lzero_template:
    xc      0(1,%r1),0(%r1)
    .size memset,.-memset

    .p2align 4
    .globl memcmp
    .globl bcmp
    .type memcmp,@function
    .type bcmp,@function
memcmp:
bcmp:
    lgr     %r5,%r4
    lgr     %r4,%r3
    lgr     %r3,%r5
.Lcompare:
    clcle   %r2,%r4,0
    jo      .Lcompare
    jl      .Lcompare_low
    jh      .Lcompare_high
    lghi    %r2,0
    br      %r14
.Lcompare_low:
    lghi    %r2,-1
    br      %r14
.Lcompare_high:
    lghi    %r2,1
    br      %r14
    .size memcmp,.-memcmp
    .size bcmp,.-bcmp

    .section .note.GNU-stack,"",@progbits
