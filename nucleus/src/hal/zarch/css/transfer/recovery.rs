// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

use super::{
    CPUS, Condition, Configuration, Error, READY, SUBCLASS, Schib, Scsw, TABLE, Transfer,
    checked_slot, instruction, irq, read_configuration,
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

/// Owns an unverified route with no outstanding channel program.
#[must_use]
pub(crate) struct QuarantinedConfiguration(pub(super) Configuration);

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
            let route = checked_slot(&mut slots, self.configuration.token)
                .route
                .as_mut()
                .unwrap();
            let recovery = match route.state {
                super::State::Complete(_) | super::State::Cancelled => State::Ended,
                super::State::Running(_) | super::State::Unreachable(..) => State::WaitingForEnd,
                _ => unreachable!("CSS REQUEST WAS ALREADY QUARANTINED"),
            };
            route.state = super::State::Quarantined(recovery);
            route.listening = false;
            super::ATTENTION.fetch_and(!(1 << self.slot()), Ordering::Relaxed);
            READY.fetch_and(!(1 << self.slot()), Ordering::Relaxed);
        });
        Quarantined(self)
    }
}

impl QuarantinedConfiguration {
    pub(crate) fn slot(&self) -> usize {
        self.0.slot()
    }

    pub(crate) fn reset(self, context: &KernelContext<'_>) -> Result<(), (Self, ResetError)> {
        assert_eq!(context.cpu().logical_id, CPUS.bsp_id());
        let configuration = &self.0;
        let result = irq::with_disabled(|| {
            let mut slots = TABLE.0.borrow_mut();
            let slot = checked_slot(&mut slots, configuration.token);
            assert!(matches!(
                slot.route.unwrap().state,
                super::State::UnverifiedConfiguration
            ));
            let current = read_configuration(configuration.id, configuration.device_number)
                .ok_or(ResetError::Hardware(Error::Readback))?;
            if !current.status().idle() {
                return Err(ResetError::Pending);
            }
            if current.enabled() {
                if !current.routing_matches(&configuration.enabled()) {
                    return Err(ResetError::Hardware(Error::Readback));
                }
                configuration.disable().map_err(ResetError::Hardware)?;
            }
            slot.route = None;
            Ok(())
        });
        result.map_err(|error| (self, error))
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
        let configuration = &self.0.configuration;
        let mut slots = TABLE.0.borrow_mut();
        let slot = checked_slot(&mut slots, configuration.token);
        let route = slot.route.as_mut().unwrap();
        let super::State::Quarantined(state) = &mut route.state else {
            unreachable!("CSS RESET WITHOUT QUARANTINE");
        };
        if matches!(state, State::WaitingForEnd | State::Clearing) {
            return Err(ResetError::Pending);
        }

        let config = read_configuration(configuration.id, configuration.device_number)
            .ok_or(ResetError::Hardware(Error::Readback))?;
        let disabled = Schib::routing(0, SUBCLASS, false, configuration.paths);
        if config.routing_matches(&disabled) && config.status().idle() {
            // An earlier MSCH can succeed even if its readback fails.
            slot.route = None;
            return Ok(());
        }
        if !config.routing_matches(&configuration.enabled()) {
            return Err(ResetError::Hardware(Error::Readback));
        }

        if matches!(state, State::Ended) {
            // Hyperion can publish clear status before its worker ends. Issue
            // the clear only after the original request has ended.
            let condition = instruction::clear(configuration.id);
            if condition != Condition::Accepted {
                return Err(ResetError::Hardware(Error::Clear(condition.code())));
            }
            *state = State::Clearing;
            return Err(ResetError::Pending);
        }

        configuration.disable().map_err(ResetError::Hardware)?;
        slot.route = None;
        Ok(())
    }
}
