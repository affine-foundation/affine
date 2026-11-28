// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

//! Channel-subsystem interruption decoding and dispatch.

use super::{context::IrqContext, dispatch, entry::InterruptFrame, wait};
use crate::hal::zarch::cpu::{
    lowcore,
    user::{Event, UserEntry},
};
use core::ptr;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct IoInterruption {
    pub subchannel_set: u8,
    pub subchannel: u16,
    pub parameter: u32,
    pub interruption_id: u32,
}

impl IoInterruption {
    pub(crate) fn decode(bytes: &[u8]) -> Self {
        assert_eq!(bytes.len(), 12);
        let sid = u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
        Self {
            subchannel_set: ((sid >> 17) & 0x3) as u8,
            subchannel: (sid & 0xffff) as u16,
            parameter: u32::from_be_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]),
            interruption_id: u32::from_be_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]),
        }
    }

    pub(crate) fn read() -> Self {
        let bytes =
            unsafe { ptr::addr_of!((*lowcore::current()).io_interruption_code).read_volatile() };
        Self::decode(&bytes)
    }

    pub(crate) const fn is_adapter(self) -> bool {
        self.interruption_id & (1 << 31) != 0
    }

    pub(crate) const fn interruption_subclass(self) -> u8 {
        ((self.interruption_id >> 27) & 0x7) as u8
    }

    pub(crate) const fn vector(self) -> u16 {
        0x80 | self.interruption_subclass() as u16
    }
}

pub(super) extern "C" fn handle(frame: &mut InterruptFrame) {
    let context = IrqContext::enter();
    let interruption = IoInterruption::read();
    if dispatch::dispatch(&context, interruption) == dispatch::DispatchResult::Unhandled {
        super::machine::terminate_unhandled_io(interruption);
    }
    if let Some(user) = context
        .cpu()
        .and_then(|cpu| unsafe { UserEntry::capture(cpu, frame) })
    {
        user.finish(frame, Event::Interrupted);
    } else {
        wait::resume(frame);
    }
}
