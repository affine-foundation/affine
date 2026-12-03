// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

use super::{
    external::external,
    io::handle as io,
    machine::{machine_check, unexpected_restart},
    program::program,
    svc::svc,
};
use crate::hal::zarch::cpu::{
    lowcore::{self, Lowcore},
    psw::{PswMask, ZPsw},
    types,
};
use core::{arch::global_asm, mem::offset_of, ptr};

#[repr(C)]
#[derive(Clone, Copy)]
pub(in crate::hal::zarch::cpu) struct InterruptFrame {
    pub(in crate::hal::zarch::cpu) psw: ZPsw,
    pub(in crate::hal::zarch::cpu) gprs: [u64; 16],
    pub(in crate::hal::zarch::cpu) access_regs: [u32; 16],
}

const _: () = assert!((types::STACK_FRAME_SIZE + size_of::<InterruptFrame>()).is_multiple_of(16));

unsafe extern "C" {
    fn external_entry();
    fn program_entry();
    fn machine_check_entry();
    fn io_entry();
    fn svc_entry();
    fn unexpected_restart_entry();
    static bsp_irq_stack_top: u8;
    static bsp_emergency_stack_top: u8;
}

global_asm!(
    include_str!("../../asm/interrupt.S"),
    irq_gprs = const offset_of!(Lowcore, irq_gprs),
    program_gprs = const offset_of!(Lowcore, program_gprs),
    program_old_psw = const offset_of!(Lowcore, program_old_psw),
    external_old_psw = const offset_of!(Lowcore, external_old_psw),
    io_old_psw = const offset_of!(Lowcore, io_old_psw),
    svc_old_psw = const offset_of!(Lowcore, svc_old_psw),
    mcck_gprs = const offset_of!(Lowcore, gpregs_save_area),
    mcck_control_regs = const offset_of!(Lowcore, cregs_save_area),
    mcck_access_regs = const offset_of!(Lowcore, access_regs_save_area),
    mcck_fpc = const offset_of!(Lowcore, fpt_creg_save_area),
    mcck_cpu_timer = const offset_of!(Lowcore, cpu_timer_save_area),
    mcck_comparator = const offset_of!(Lowcore, clock_comp_save_area),
    mcck_return_psw = const offset_of!(Lowcore, return_mcck_psw),
    interrupt_frame_size = const size_of::<InterruptFrame>(),
    frame_psw = const types::STACK_FRAME_SIZE + offset_of!(InterruptFrame, psw),
    frame_gprs = const types::STACK_FRAME_SIZE + offset_of!(InterruptFrame, gprs),
    frame_access_regs = const types::STACK_FRAME_SIZE + offset_of!(InterruptFrame, access_regs),
    psw_size = const size_of::<ZPsw>(),
    gprs_size = const size_of::<[u64; 16]>(),
    problem_state_byte = const PswMask::new().with_problem_state(true).into_bits().to_be_bytes()[1],
    program = sym program,
    irq_stack = const offset_of!(Lowcore, async_stack),
    emergency_stack = const offset_of!(Lowcore, mcck_stack),
    frame = const types::STACK_FRAME_SIZE,
    irq_stack_size = const types::STACK_SIZE,
    emergency_stack_size = const types::MCCK_STACK_SIZE,
    external = sym external,
    io = sym io,
    svc = sym svc,
    machine_check = sym machine_check,
    unexpected_restart = sym unexpected_restart,
);

#[unsafe(export_name = "rs!hal_early_setup")]
pub(in crate::hal::zarch) extern "C" fn hal_early_setup() {
    unsafe {
        install(
            lowcore::current(),
            ptr::addr_of!(bsp_irq_stack_top).addr() as u64,
            ptr::addr_of!(bsp_emergency_stack_top).addr() as u64,
        );
    }
}

pub(in crate::hal::zarch::cpu) unsafe fn install(
    lc: *mut Lowcore,
    irq_stack: u64,
    emergency_stack: u64,
) {
    let vector = |handler: unsafe extern "C" fn()| ZPsw {
        mask: PswMask::KERNEL_DAT,
        address: handler as *const () as u64,
    };
    unsafe {
        ptr::addr_of_mut!((*lc).async_stack).write_volatile(irq_stack);
        ptr::addr_of_mut!((*lc).mcck_stack).write_volatile(emergency_stack);
        ptr::addr_of_mut!((*lc).program_new_psw).write_volatile(vector(program_entry));
        ptr::addr_of_mut!((*lc).external_new_psw).write_volatile(vector(external_entry));
        ptr::addr_of_mut!((*lc).mcck_new_psw).write_volatile(vector(machine_check_entry));
        ptr::addr_of_mut!((*lc).io_new_psw).write_volatile(vector(io_entry));
        ptr::addr_of_mut!((*lc).svc_new_psw).write_volatile(vector(svc_entry));
        ptr::addr_of_mut!((*lc).restart_new_psw).write_volatile(vector(unexpected_restart_entry));
    }
}
