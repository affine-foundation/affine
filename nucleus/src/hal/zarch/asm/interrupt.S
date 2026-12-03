// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

    .text

    // See if the interrupted stack pointer is within either kernel IRQ stack.
    // Only a supervisor PSW can supply a stack pointer for reuse.
    .macro branch_if_on_stack stack, size, target
    lg      %r1,\stack
    clgr    %r15,%r1
    jh      .Loutside_stack\@
    aghi    %r1,-\size
    clgr    %r15,%r1
    jnl     \target
.Loutside_stack\@:
    .endm

    .macro interrupt_entry name, saved_gprs, old_psw, stack, handler
    .globl \name
    .type \name,@function
\name:
    stmg    %r0,%r15,\saved_gprs
    tm      \old_psw+1,{problem_state_byte}
    jnz     .Lswitch_stack\@
    branch_if_on_stack {irq_stack},{irq_stack_size},.Lsave_frame\@
    branch_if_on_stack {emergency_stack},{emergency_stack_size},.Lsave_frame\@
.Lswitch_stack\@:
    lg      %r15,\stack
.Lsave_frame\@:
    aghi    %r15,-({frame}+{interrupt_frame_size})
    xc      0(8,%r15),0(%r15)
    mvc     {frame_psw}({psw_size},%r15),\old_psw
    mvc     {frame_gprs}({gprs_size},%r15),\saved_gprs
    stam    %a0,%a15,{frame_access_regs}(%r15)
    // The kernel runs in home space. Preserve the interrupted FP and vector
    // registers in place during entry and same-thread return.
    la      %r2,{frame}(%r15)
    brasl   %r14,\handler
    lam     %a0,%a15,{frame_access_regs}(%r15)
    mvc     \old_psw({psw_size}),{frame_psw}(%r15)
    lmg     %r0,%r15,{frame_gprs}(%r15)
    lpswe   \old_psw
    .size \name,.-\name
    .endm

    interrupt_entry external_entry,{irq_gprs},{external_old_psw},{irq_stack},{external}
    interrupt_entry program_entry,{program_gprs},{program_old_psw},{emergency_stack},{program}
    interrupt_entry io_entry,{irq_gprs},{io_old_psw},{irq_stack},{io}
    interrupt_entry svc_entry,{irq_gprs},{svc_old_psw},{irq_stack},{svc}

    .globl machine_check_entry
    .type machine_check_entry,@function
machine_check_entry:
    lg      %r15,{emergency_stack}
    aghi    %r15,-{frame}
    xc      0(8,%r15),0(%r15)
    brasl   %r14,{machine_check}
    // Return is permitted only after the Rust handler validated the MCIC
    // and saved PSW. The architectural save areas own the old registers.
    lctlg   %c0,%c15,{mcck_control_regs}
    ptlb
    palb
    lay     %r1,{mcck_access_regs}
    lam     %a0,%a15,0(%r1)
    lay     %r1,{mcck_fpc}
    lfpc    0(%r1)
    lay     %r1,{mcck_cpu_timer}
    spt     0(%r1)
    // The save area holds the comparator's 56 bits right-aligned.
    lg      %r0,{mcck_comparator}
    sllg    %r0,%r0,8
    stg     %r0,0(%r15)
    sckc    0(%r15)
    lmg     %r0,%r15,{mcck_gprs}
    lpswe   {mcck_return_psw}
    .size machine_check_entry,.-machine_check_entry

    .macro terminal_entry name, handler
    .globl \name
    .type \name,@function
\name:
    lg      %r15,{emergency_stack}
    aghi    %r15,-{frame}
    xc      0(8,%r15),0(%r15)
    jg      \handler
    .size \name,.-\name
    .endm

    terminal_entry unexpected_restart_entry,{unexpected_restart}

    .globl interrupt_wait
interrupt_wait:
    lpswe   0(%r2)
    .globl interrupt_wait_return
interrupt_wait_return:
    br      %r14

    .globl channel_report_probe
    .type channel_report_probe,@function
channel_report_probe:
    lpswe   0(%r2)
    .globl channel_report_probe_return
channel_report_probe_return:
    lpswe   {psw_size}(%r2)
    .globl channel_report_probe_done
channel_report_probe_done:
    br      %r14
    .size channel_report_probe,.-channel_report_probe

    .section .bss,"aw",@nobits
    .balign 16
    .skip {irq_stack_size}
    .globl bsp_irq_stack_top
bsp_irq_stack_top:
    .skip {emergency_stack_size}
    .globl bsp_emergency_stack_top
bsp_emergency_stack_top:

    .section .note.GNU-stack,"",@progbits
