// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

use super::{
    ATTENTION, Addressing, CPUS, Command, Condition, Configuration, CssDeviceInfo, Error,
    KernelContext, Ordering, Pool, QuarantinedConfiguration, StartError, State, Status, Storage,
    TABLE, Transfer, checked_slot, consume_status, instruction, irq, read_configuration,
};
use affine_uf::device::{CSS_3270_MAX, CSS_CTC_MAX};

#[must_use]
pub(crate) struct Listener(Configuration);

impl Listener {
    pub(crate) fn open(
        context: &KernelContext<'_>,
        device: CssDeviceInfo,
    ) -> Result<Self, StartError> {
        assert_eq!(context.cpu().logical_id, CPUS.bsp_id());
        irq::with_disabled(|| {
            let mut slots = TABLE.0.borrow_mut();
            let configuration = Configuration::open(device, &mut slots)?;
            let slot = checked_slot(&mut slots, configuration.token);
            slot.route.as_mut().unwrap().listening = true;
            Ok(Self(configuration))
        })
    }

    pub(crate) fn slot(&self) -> usize {
        self.0.slot()
    }

    pub(crate) fn attention(&self, context: &KernelContext<'_>) -> u8 {
        assert_eq!(context.cpu().logical_id, CPUS.bsp_id());
        irq::with_disabled(|| {
            let mut slots = TABLE.0.borrow_mut();
            let route = checked_slot(&mut slots, self.0.token)
                .route
                .as_mut()
                .unwrap();
            ATTENTION.fetch_and(!(1 << self.slot()), Ordering::Relaxed);
            core::mem::take(&mut route.attention)
        })
    }

    pub(crate) fn start<'a, 'ipl>(
        &self,
        context: &mut KernelContext<'_>,
        pool: &Pool<'a, 'ipl>,
        command: Command<'_>,
    ) -> Result<Transfer<'a, 'ipl>, Error> {
        assert_eq!(context.cpu().logical_id, CPUS.bsp_id());
        match &command {
            Command::SenseId | Command::CtcSetExtended => {}
            Command::TerminalWrite(bytes) if (1..=CSS_3270_MAX).contains(&bytes.len()) => {}
            Command::TerminalRead(count) if (1..=CSS_3270_MAX).contains(&usize::from(*count)) => {}
            Command::CtcWrite(bytes) if (1..=CSS_CTC_MAX).contains(&bytes.len()) => {}
            Command::CtcRead(count) if (1..=CSS_CTC_MAX).contains(&usize::from(*count)) => {}
            _ => return Err(Error::InvalidCommand),
        }
        let configuration = self.0;
        let storage =
            Storage::allocate(context, pool, command, Addressing::Direct).map_err(Error::Pool)?;
        let start = irq::with_disabled(|| {
            let current = read_configuration(configuration.id, configuration.device_number)
                .ok_or(Error::Offline)?;
            if !current.routing_matches(&configuration.enabled()) {
                return Err(Error::Offline);
            }
            let mut slots = TABLE.0.borrow_mut();
            let route = checked_slot(&mut slots, configuration.token)
                .route
                .as_mut()
                .unwrap();
            assert!(
                matches!(route.state, State::Idle),
                "CSS LISTENER WAS ACTIVE"
            );
            let sequence = route.sequence.checked_add(1).ok_or(Error::Busy)?;
            let condition = instruction::start(
                configuration.id,
                &storage.orb(configuration.token.get(), configuration.paths),
            );
            match condition {
                Condition::Accepted => {
                    route.sequence = sequence;
                    route.state = State::Running(Status::default());
                    Ok((u64::from(configuration.token.get()) << 32) | u64::from(sequence))
                }
                Condition::StatusPending => {
                    consume_status(route, self.slot());
                    Err(Error::Busy)
                }
                Condition::Busy => Err(Error::Busy),
                Condition::NotOperational => Err(Error::Start(condition.code())),
            }
        });
        match start {
            Ok(ticket) => Ok(Transfer {
                configuration,
                storage,
                ticket,
                listening: true,
            }),
            Err(error) => {
                // SSCH never acquired the command storage.
                unsafe { storage.release(context) };
                Err(error)
            }
        }
    }

    pub(crate) fn close(
        self,
        context: &KernelContext<'_>,
    ) -> Result<(), (QuarantinedConfiguration, Error)> {
        assert_eq!(context.cpu().logical_id, CPUS.bsp_id());
        let configuration = self.0;
        irq::with_disabled(|| {
            let mut slots = TABLE.0.borrow_mut();
            let slot = checked_slot(&mut slots, configuration.token);
            let route = slot.route.as_mut().unwrap();
            assert!(
                matches!(route.state, State::Idle),
                "CSS LISTENER WAS ACTIVE"
            );
            route.listening = false;
            ATTENTION.fetch_and(!(1 << self.slot()), Ordering::Relaxed);
            let result = match read_configuration(configuration.id, configuration.device_number) {
                Some(current) if !current.enabled() && current.status().idle() => Ok(()),
                Some(current) if current.routing_matches(&configuration.enabled()) => {
                    configuration.disable()
                }
                _ => Err(Error::Readback),
            };
            if let Err(error) = result {
                route.state = State::UnverifiedConfiguration;
                return Err((QuarantinedConfiguration(configuration), error));
            }
            slot.route = None;
            Ok(())
        })
    }
}
