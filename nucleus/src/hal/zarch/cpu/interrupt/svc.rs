// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

use super::entry::InterruptFrame;
use crate::{
    hal::zarch::cpu::{lowcore, percpu, user::UserEntry},
    sync::KernelContext,
    sys::{panic::terminate, syscall},
};
use affine_abi::{object::Handle, status::StatusCode};
use affine_messages::ids;
use core::ptr;

pub(super) extern "C" fn svc(frame: &mut InterruptFrame) {
    let Some(cpu) = percpu::current().filter(|_| frame.psw.mask.problem_state()) else {
        terminate(Some(ids::AFNHLCP056E));
    };
    let lc = lowcore::current();
    let code = unsafe { ptr::addr_of!((*lc).svc_interruption_code).read_volatile() };
    let user = unsafe { UserEntry::capture(cpu, frame) };
    let signal_deadline = cpu.signal_timers.deadline();
    let (result, event) = if code == 0 {
        let [_, selector, handle, arg0, arg1, arg2, arg3, ..] = frame.gprs;
        let call = syscall::Call {
            selector,
            handle: Handle::from_raw(handle),
            args: [arg0, arg1, arg2, arg3],
        };
        unsafe {
            KernelContext::enter(cpu, |context| {
                syscall::dispatch(context, call, user.is_some())
            })
        }
    } else {
        (
            Err(StatusCode::UNSUPPORTED),
            crate::hal::zarch::cpu::user::Event::Interrupted,
        )
    };
    let (status, values) = match result {
        Ok(values) => (StatusCode::OK, values),
        Err(status) => (status, [0; 3]),
    };
    frame.gprs[2] = u64::from(status.raw());
    frame.gprs[3..=5].copy_from_slice(&values);
    if let Some(user) = user {
        user.finish_svc(frame, event, cpu, signal_deadline);
    }
}
