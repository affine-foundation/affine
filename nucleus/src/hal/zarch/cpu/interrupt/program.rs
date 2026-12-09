// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

use super::entry::InterruptFrame;
use crate::hal::zarch::cpu::{
    crash, fixup, lowcore, percpu,
    program_fault::ProgramFault,
    user::{Event, UserEntry},
};
use crate::sys::{panic::terminate_with, syscall};
use affine_messages::ids;
use core::ptr;

pub(super) extern "C" fn program(frame: &mut InterruptFrame) {
    let lc = lowcore::current();
    let interruption = unsafe { ptr::addr_of!((*lc).pgm_interruption_id).read_volatile() };
    if let Some(cpu) = percpu::current()
        && let Some(user) = unsafe { UserEntry::capture(cpu, frame) }
    {
        let fault = ProgramFault::capture(
            interruption,
            frame.psw.address,
            &frame.access_regs,
            &cpu.facilities,
            |asce| unsafe { syscall::fault_space_incarnation(cpu, asce) },
        );
        user.finish(frame, Event::Fault(fault));
        return;
    }
    if fixup::apply(&mut frame.psw, interruption as u16) {
        return;
    }
    #[cfg(feature = "ipl-tests")]
    if ipl_user::complete(frame, interruption as u16) {
        return;
    }
    terminate_with(
        Some(ids::AFNHLCP052E(interruption, frame.psw.address)),
        crash::program(frame, interruption),
    );
}

#[cfg(feature = "ipl-tests")]
#[path = "../../../../../tests/ipl/program.rs"]
pub mod ipl_tests;

#[cfg(feature = "ipl-tests")]
#[path = "../../../../../tests/ipl/user.rs"]
pub mod ipl_user;
