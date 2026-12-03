// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

use super::{entry::InterruptFrame, machine};
use crate::{
    hal::zarch::cpu::psw::{self, PswMask, ZPsw},
    sync::KernelContext,
};

pub(crate) fn wait_for_external_call() -> ! {
    let wait = ZPsw {
        mask: PswMask::KERNEL_DAT
            .with_external_mask(true)
            .with_wait_state(true),
        address: 0,
    };
    unsafe { psw::lpswe(&wait) }
}

unsafe extern "C" {
    fn interrupt_wait(psw: &ZPsw);
    pub(super) fn interrupt_wait_return();
}

pub(super) fn resume(frame: &mut InterruptFrame) {
    if frame.psw.mask.wait_state() && frame.psw.address == interrupt_wait_return as *const () as u64
    {
        frame.psw.mask = frame
            .psw
            .mask
            .with_wait_state(false)
            .with_machine_check_mask(false);
    }
}

pub(crate) fn wait_for_interrupt() {
    wait(WAIT_MASK);
}

const WAIT_MASK: PswMask = PswMask::KERNEL_DAT
    .with_external_mask(true)
    .with_io_mask(true)
    .with_wait_state(true);

pub(crate) fn wait_for_scheduler_interrupt(context: &KernelContext<'_>) {
    wait(WAIT_MASK.with_machine_check_mask(machine::channel_report_enabled(context)));
}

pub(super) fn channel_report_return(psw: ZPsw) -> Option<ZPsw> {
    (psw.mask == WAIT_MASK.with_machine_check_mask(true)
        && psw.address == interrupt_wait_return as *const () as u64)
        .then_some(ZPsw {
            mask: WAIT_MASK.with_wait_state(false),
            address: psw.address,
        })
}

fn wait(mask: PswMask) {
    let psw = ZPsw {
        mask,
        address: interrupt_wait_return as *const () as u64,
    };
    unsafe { interrupt_wait(&psw) }
}

#[cfg(feature = "ipl-tests")]
pub fn wait_for_ipl_test(predicate: impl Fn() -> bool) {
    use crate::hal::zarch::cpu::irq;

    while !irq::with_disabled(|| {
        if predicate() {
            return true;
        }
        wait_for_interrupt();
        false
    }) {}
}
