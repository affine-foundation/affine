// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

use super::entry::InterruptFrame;
use crate::hal::zarch::cpu::psw::{self, PswMask, ZPsw};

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
        frame.psw.mask = frame.psw.mask.with_wait_state(false);
    }
}

pub(crate) fn wait_for_interrupt() {
    let wait = ZPsw {
        mask: PswMask::KERNEL_DAT
            .with_external_mask(true)
            .with_io_mask(true)
            .with_wait_state(true),
        address: interrupt_wait_return as *const () as u64,
    };
    unsafe { interrupt_wait(&wait) }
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
