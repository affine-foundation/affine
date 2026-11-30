// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

use super::{
    CPUS, Condition, Error, READY, SUBCLASS, Schib, Scsw, TABLE, Transfer, checked_slot, disable,
    instruction, irq, read_configuration,
};
use crate::sync::KernelContext;
use core::sync::atomic::Ordering;

#[derive(Clone, Copy)]
pub(super) enum State {
    WaitingForEnd,
    Ended,
    Clearing,
    Cleared,
}

impl State {
    pub(super) fn accept(&mut self, status: Scsw) {
        match self {
            Self::WaitingForEnd if status.start_ended() => *self = Self::Ended,
            Self::Clearing => match status.clear_result() {
                Some(true) => *self = Self::Cleared,
                Some(false) => *self = Self::Ended,
                None => {}
            },
            _ => {}
        }
    }
}

/// Owns the command frame and its route while the hardware is uncertain.
#[must_use]
pub(crate) struct Quarantined<'a, 'ipl>(Transfer<'a, 'ipl>);

#[derive(Debug)]
pub(crate) enum ResetError {
    Pending,
    Hardware(Error),
}

impl<'a, 'ipl> Transfer<'a, 'ipl> {
    pub(crate) fn quarantine(self, context: &KernelContext<'_>) -> Quarantined<'a, 'ipl> {
        assert_eq!(context.cpu().logical_id, CPUS.bsp_id());
        irq::with_disabled(|| {
            let mut slots = TABLE.0.borrow_mut();
            let route = checked_slot(&mut slots, self.token).route.as_mut().unwrap();
            let recovery = match route.state {
                super::State::Complete(_) | super::State::Cancelled => State::Ended,
                super::State::Running(_) | super::State::Unreachable(..) => State::WaitingForEnd,
                _ => unreachable!("CSS REQUEST WAS ALREADY QUARANTINED"),
            };
            route.state = super::State::Quarantined(recovery);
            READY.fetch_and(!(1 << self.slot()), Ordering::Relaxed);
        });
        Quarantined(self)
    }
}

impl Quarantined<'_, '_> {
    pub(crate) fn slot(&self) -> usize {
        self.0.slot()
    }

    pub(crate) fn reset(self, context: &mut KernelContext<'_>) -> Result<(), (Self, ResetError)> {
        assert_eq!(context.cpu().logical_id, CPUS.bsp_id());
        if let Err(error) = irq::with_disabled(|| self.reset_subchannel()) {
            return Err((self, error));
        }
        unsafe { self.0.storage.release(context) };
        Ok(())
    }

    fn reset_subchannel(&self) -> Result<(), ResetError> {
        let transfer = &self.0;
        let mut slots = TABLE.0.borrow_mut();
        let slot = checked_slot(&mut slots, transfer.token);
        let route = slot.route.as_mut().unwrap();
        let super::State::Quarantined(state) = &mut route.state else {
            unreachable!("CSS RESET WITHOUT QUARANTINE");
        };
        if matches!(state, State::WaitingForEnd | State::Clearing) {
            return Err(ResetError::Pending);
        }

        let config = read_configuration(transfer.id, transfer.device_number)
            .ok_or(ResetError::Hardware(Error::Readback))?;
        let disabled = Schib::routing(0, SUBCLASS, false, transfer.paths);
        if config.routing_matches(&disabled) && config.status().idle() {
            // An earlier MSCH can succeed even if its readback fails.
            slot.route = None;
            return Ok(());
        }
        let enabled = Schib::routing(transfer.token.get(), SUBCLASS, true, transfer.paths);
        if !config.routing_matches(&enabled) {
            return Err(ResetError::Hardware(Error::Readback));
        }

        if matches!(state, State::Ended) {
            // Hyperion can publish clear status before its worker ends. Issue
            // the clear only after the original request has ended.
            let condition = instruction::clear(transfer.id);
            if condition != Condition::Accepted {
                return Err(ResetError::Hardware(Error::Clear(condition.code())));
            }
            *state = State::Clearing;
            return Err(ResetError::Pending);
        }

        disable(transfer.id, transfer.device_number, transfer.paths)
            .map_err(ResetError::Hardware)?;
        slot.route = None;
        Ok(())
    }
}
