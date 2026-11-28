// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

    .text
    .globl ipl_enter_user
    .type ipl_enter_user,@function
ipl_enter_user:
    stmg    %r6,%r15,{save_area}(%r15)
    stg     %r15,{kernel_stack}(%r3)
    stam    %a0,%a15,{kernel_access_regs}(%r3)
    mvc     {return_psw}({psw_size}),0(%r2)
    lam     %a0,%a15,{access_regs}(%r2)
    lmg     %r0,%r15,{gprs}(%r2)
    lpswe   {return_psw}
    .size ipl_enter_user,.-ipl_enter_user

    .globl ipl_return_from_user
    .type ipl_return_from_user,@function
ipl_return_from_user:
    lmg     %r6,%r15,{save_area}(%r15)
    br      %r14
    .size ipl_return_from_user,.-ipl_return_from_user

    .section .rodata.ipl_user,"a",@progbits
    .balign 2
    .globl ipl_user_start
    .globl ipl_user_svc_zero
    .globl ipl_user_svc_other
    .globl ipl_user_svc_zero_saved
    .globl ipl_user_svc_other_saved
    .globl ipl_user_end
ipl_user_start:
ipl_user_svc_zero:
    svc     0
    .short  0                       // Operation exception after returning from SVC.
ipl_user_svc_zero_saved:
ipl_user_svc_other:
    svc     1
    .short  0
ipl_user_svc_other_saved:
ipl_user_end:

    .section .note.GNU-stack,"",@progbits
