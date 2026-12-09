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

    .globl scheduler_svc_loop_start
    .globl scheduler_svc_loop_end
scheduler_svc_loop_start:
    lgr     %r9,%r2
    lghi    %r1,{obj_info}
.Lquery:
    lgr     %r2,%r9
    lghi    %r3,0
    lghi    %r4,0
    lghi    %r5,0
    lghi    %r6,0
    svc     0
    ltgr    %r2,%r2
    jz      .Lquery
    .short  0
scheduler_svc_loop_end:

    .globl scheduler_unmap_start
    .globl scheduler_unmap_end
scheduler_unmap_start:
    lghi    %r1,{space_unmap}
    svc     0
    ltgr    %r2,%r2
    jnz     .Lunmap_failed
    lghi    %r1,{exit_selector}
    lghi    %r4,0
    lghi    %r5,0
    lghi    %r6,0
    svc     0
.Lunmap_failed:
    .short  0
scheduler_unmap_end:

    .globl scheduler_fault_start
    .globl scheduler_fault_end
scheduler_fault_start:
    .short  0
scheduler_fault_end:

    .globl scheduler_revoked_wait_start
    .globl scheduler_revoked_wait_end
scheduler_revoked_wait_start:
    lgr     %r1,%r3
    lgr     %r3,%r4
    lgr     %r4,%r5
    lgr     %r5,%r6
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

    .globl scheduler_stop_resume_start
    .globl scheduler_stop_resume_end
scheduler_stop_resume_start:
    lgr     %r7,%r2
    lghi    %r1,{thread_stop}
    lghi    %r3,0
    lghi    %r4,0
    lghi    %r5,0
    lghi    %r6,0
    svc     0
    ltgr    %r2,%r2
    jnz     .Lstop_resume_failed
    lghi    %r1,{yield_selector}
    svc     0
    lgr     %r2,%r7
    lghi    %r1,{thread_resume}
    svc     0
    ltgr    %r2,%r2
    jnz     .Lstop_resume_failed
    lghi    %r1,{exit_selector}
    svc     0
.Lstop_resume_failed:
    .short  0
scheduler_stop_resume_end:

    .globl scheduler_syscall_start
    .globl scheduler_syscall_end
scheduler_syscall_start:
    lgr     %r1,%r4
    lghi    %r4,0
    lghi    %r5,0
    lghi    %r6,0
    svc     0
    ltgr    %r2,%r2
    jnz     .Lsyscall_failed
    lghi    %r1,{exit_selector}
    svc     0
.Lsyscall_failed:
    .short  0
scheduler_syscall_end:

    .globl scheduler_call_start
    .globl scheduler_call_end
scheduler_call_start:
    cghi    %r6,{unused_entry}
    je      .Lunused_entry
    cghi    %r6,{invalid_asn}
    je      .Linvalid_asn
    lghi    %r7,17
    pc      0
    cghi    %r0,{call_result}
    jne     .Lcall_failed
    cghi    %r7,17
    jne     .Lcall_failed
    lghi    %r1,{exit_selector}
    lghi    %r2,0
    lgr     %r3,%r0
    lghi    %r4,0
    lghi    %r5,0
    lghi    %r6,0
    svc     0
.Lcall_failed:
    .short  0
.Lunused_entry:
    pc      1
    j       .Lcall_failed
.Linvalid_asn:
    lghi    %r7,63
    ssair   %r7
    j       .Lcall_failed
scheduler_call_end:

    .globl scheduler_callee_start
    .globl scheduler_callee_end
scheduler_callee_start:
    cghi    %r6,{preempt}
    je      .Lcallee_yield
    cghi    %r6,{primary_fault}
    je      .Lcallee_load
    cghi    %r6,{secondary_fault}
    je      .Lcallee_secondary
    // THREAD_CONFIG must copy from this Space before rejecting handle zero.
    lgr     %r8,%r2
    lghi    %r1,{thread_config}
    lghi    %r2,0
    lghi    %r3,0
    lghi    %r4,0
    lghi    %r5,0
    larl    %r6,.Lcallee_configuration
    svc     0
    cghi    %r2,{invalid_handle}
    jne     .Lcallee_failed
    lgr     %r2,%r8
    lghi    %r7,29
    vlvgg   %v31,%r7,0
    sar     %a2,%r7
    lghi    %r1,{signal_wait}
    lghi    %r3,0
    lghi    %r4,0
    lghi    %r5,0
    lghi    %r6,0
    svc     0
    ltgr    %r2,%r2
    jnz     .Lcallee_failed
    cghi    %r3,{signal_bits}
    jne     .Lcallee_failed
    cghi    %r7,29
    jne     .Lcallee_failed
    ear     %r8,%a2
    chi     %r8,29
    jne     .Lcallee_failed
    vlgvg   %r8,%v31,0
    cghi    %r8,29
    jne     .Lcallee_failed
    lghi    %r0,{call_result}
    pr
.Lcallee_failed:
    .short  0
.Lcallee_yield:
    lghi    %r1,{yield_selector}
    lghi    %r2,0
    lghi    %r3,0
    lghi    %r4,0
    lghi    %r5,0
    lghi    %r6,0
    svc     0
.Lcallee_spin:
    j       .Lcallee_spin
.Lcallee_secondary:
    lghi    %r7,1
    sar     %a7,%r7
    sacf    256
.Lcallee_load:
    // The caller's entry address is absent from both callee operands.
    llilf   %r7,{caller_entry}
    lg      %r7,0(%r7)
    j       .Lcallee_failed
    .balign 8
.Lcallee_configuration:
    .quad   {configuration_version}
    .zero   {configuration_rest}
scheduler_callee_end:

    .section .note.GNU-stack,"",@progbits
