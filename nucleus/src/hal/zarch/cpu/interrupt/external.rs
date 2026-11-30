// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

use super::{context::IrqContext, entry::InterruptFrame};
use crate::hal::zarch::cpu::{
    clock::timer::TimerInterrupt,
    interrupt::wait,
    inventory::CpuAddress,
    ipi, lowcore, sclp,
    user::{Event, UserEntry},
};
use crate::sys::panic::terminate;
use affine_messages::ids;
use core::ptr;

enum ExternalInterruption {
    Call(CpuAddress),
    ServiceSignal(u32),
    Timer(TimerInterrupt),
    Unsupported(u16),
}

impl ExternalInterruption {
    const EXTERNAL_CALL: u16 = 0x1202;

    fn read() -> Self {
        let lc = lowcore::current();
        let code = unsafe { ptr::addr_of!((*lc).external_interruption_code).read_volatile() };
        match code {
            TimerInterrupt::CLOCK_COMPARATOR_CODE => Self::Timer(TimerInterrupt::ClockComparator),
            TimerInterrupt::CPU_TIMER_CODE => Self::Timer(TimerInterrupt::CpuTimer),
            sclp::SERVICE_SIGNAL_CODE => {
                let parameter =
                    unsafe { ptr::addr_of!((*lc).external_int_parameter).read_volatile() };
                Self::ServiceSignal(parameter)
            }
            Self::EXTERNAL_CALL => {
                let sender = unsafe { ptr::addr_of!((*lc).cpu_addr).read_volatile() };
                Self::Call(CpuAddress::new(sender))
            }
            code => Self::Unsupported(code),
        }
    }

    fn dispatch(self, context: &IrqContext) -> bool {
        match self {
            Self::Call(sender) => {
                ipi::handle_external_call(context, sender);
                false
            }
            Self::ServiceSignal(parameter) => {
                sclp::handle_service_signal(parameter);
                false
            }
            Self::Timer(source) => source.handle(context),
            Self::Unsupported(code) => terminate(Some(ids::AFNHLCP053E(code))),
        }
    }
}

pub(super) extern "C" fn external(frame: &mut InterruptFrame) {
    let context = IrqContext::enter();
    let user = context
        .cpu()
        .and_then(|cpu| unsafe { UserEntry::capture(cpu, frame) });
    let expired = ExternalInterruption::read().dispatch(&context);
    if let Some(user) = user {
        user.finish(
            frame,
            if expired {
                Event::SliceExpired
            } else {
                Event::Interrupted
            },
        );
    } else if expired {
        terminate(Some(ids::AFNSYEX008E));
    } else {
        wait::resume(frame);
    }
}
