// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

    .text
    .globl enter_user
    .type enter_user,@function
enter_user:
    stmg    %r6,%r15,{save_area}(%r15)
    stg     %r15,{supervisor_stack}(%r3)
    stam    %a0,%a15,{supervisor_ars}(%r3)
    mvc     {return_psw}(16),0(%r2)
    lam     %a0,%a15,{user_ars}(%r2)
    lmg     %r0,%r15,{user_gprs}(%r2)
    lpswe   {return_psw}
    .size enter_user,.-enter_user

    .globl return_from_user
    .type return_from_user,@function
return_from_user:
    lmg     %r6,%r15,{save_area}(%r15)
    br      %r14
    .size return_from_user,.-return_from_user

    .section .note.GNU-stack,"",@progbits
