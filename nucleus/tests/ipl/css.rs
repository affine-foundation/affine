// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

use super::{
    Addressing, Command, Completion, Configuration, Error, QuarantinedConfiguration, ROUTE_BITS,
    ResetError, SUBCLASS, Schib, StartError, State, SubchannelId, TABLE, Transfer, checked_slot,
    configure, irq, read_configuration, reserve,
};
use crate::{
    hal::zarch::cpu::clock::{TimingFacilities, TodTicks, timer::TimerInterrupt},
    mm::pool::Pool,
    sync::KernelContext,
};
use affine_uf::device::{CssDeviceInfo, CssScan};

const TIMEOUT: TodTicks = TodTicks::from_ns_ceil(500_000_000).unwrap();

pub(crate) fn run(context: &mut KernelContext<'_>, pool: &Pool<'_, '_>) {
    let mut cursor = 0;
    let console = loop {
        match super::super::scan(cursor).unwrap() {
            CssScan::Device(device) if device.set == 0 && device.device_number == 0x0009 => {
                break device;
            }
            CssScan::Device(device) => cursor = device.id() + 1,
            CssScan::Continue(next) => cursor = next,
            CssScan::End => panic!("MISSING CSS TEST CONSOLE"),
        }
    };
    let timing = TimingFacilities::detect(&context.cpu().facilities);
    let await_status = |context: &mut KernelContext<'_>, transfer: &Transfer<'_, '_>| {
        let start = timing.read_tod().unwrap().value.0;
        irq::with_disabled(|| {
            while !transfer.ready(context) {
                let elapsed = timing.read_tod().unwrap().value.0.wrapping_sub(start);
                let remaining = TIMEOUT.0.saturating_sub(elapsed);
                assert!(remaining != 0, "CSS COMPLETION TIMED OUT");
                TimerInterrupt::wait(context, TodTicks(remaining)).unwrap();
            }
        });
    };
    let before = pool.usage(context).unwrap();
    let check = |error: Error| -> ! { crate::sys::panic::terminate(Some(error.record(console))) };
    let start = |context: &mut KernelContext<'_>, addressing| {
        Transfer::start_with_addressing(context, pool, console, Command::SenseId, addressing)
            .unwrap_or_else(|error| match error {
                StartError::Failed(error) | StartError::UnverifiedConfiguration(error, _) => {
                    check(error)
                }
            })
    };
    let run = |context: &mut KernelContext<'_>, addressing, cancel| {
        let transfer = start(context, addressing);
        if cancel {
            transfer
                .cancel(context)
                .unwrap_or_else(|error| check(error));
        }
        await_status(context, &transfer);
        match transfer.finish(context) {
            Ok(result) => result.unwrap_or_else(|error| check(error)),
            Err((_, error)) => check(error),
        }
    };
    let Completion::SenseId { data, length } = run(context, Addressing::Direct, false) else {
        panic!("MISSING SENSE ID");
    };
    assert!(length >= 7);
    assert_eq!(&data[..3], &[0xFF, 0x32, 0x15]);
    let same_id = |completion| {
        matches!(completion, Completion::SenseId {
        data: actual, length: actual_length
    } if actual == data && actual_length == length)
    };
    assert!(same_id(run(context, Addressing::Format2Idaw, false)));
    let transfer = start(context, Addressing::Direct);
    await_status(context, &transfer);
    let mut quarantine = transfer.quarantine(context);
    let start_tick = timing.read_tod().unwrap().value.0;
    loop {
        match quarantine.reset(context) {
            Ok(()) => break,
            Err((pending, ResetError::Pending)) => quarantine = pending,
            Err((_, ResetError::Hardware(error))) => check(error),
        }
        let elapsed = timing.read_tod().unwrap().value.0.wrapping_sub(start_tick);
        assert!(elapsed < TIMEOUT.0, "CSS RESET TIMED OUT");
        TimerInterrupt::wait(context, TodTicks::from_ns_ceil(1_000_000).unwrap()).unwrap();
    }
    let cancelled = run(context, Addressing::Direct, true);
    assert!(matches!(cancelled, Completion::Cancelled) || same_id(cancelled));
    check_configuration_reset(context, console);
    assert!(same_id(run(context, Addressing::Direct, false)));
    assert_eq!(
        pool.usage(context).unwrap().charged_bytes,
        before.charged_bytes
    );
}

fn check_configuration_reset(context: &mut KernelContext<'_>, console: CssDeviceInfo) {
    let id = SubchannelId {
        set: console.set,
        number: console.subchannel,
    };
    let device_number = console.device_number;
    let paths = console.installed_paths & console.available_paths;
    let reserve_quarantine = || {
        let mut slots = TABLE.0.borrow_mut();
        let token = reserve(id, &mut slots).unwrap();
        checked_slot(&mut slots, token)
            .route
            .as_mut()
            .unwrap()
            .state = State::UnverifiedConfiguration;
        QuarantinedConfiguration(Configuration {
            id,
            device_number,
            token,
            paths,
        })
    };

    irq::with_disabled(|| {
        // Simulate failed readback after MSCH took effect, with no SSCH.
        let quarantine = reserve_quarantine();
        let foreign = Schib::routing(
            quarantine.0.token.get() ^ (1 << ROUTE_BITS),
            SUBCLASS,
            true,
            paths,
        );
        assert!(configure(id, device_number, &foreign).is_ok());
        let Err((quarantine, ResetError::Hardware(Error::Readback))) = quarantine.reset(context)
        else {
            panic!("CSS RESET ACCEPTED FOREIGN ROUTING");
        };
        assert_eq!(reserve(id, &mut TABLE.0.borrow_mut()), Err(Error::Busy));
        assert!(
            read_configuration(id, device_number)
                .unwrap()
                .routing_matches(&foreign)
        );

        assert!(configure(id, device_number, &quarantine.0.enabled()).is_ok());
        let old_token = quarantine.0.token;
        assert!(quarantine.reset(context).is_ok());
        let disabled = read_configuration(id, device_number).unwrap();
        assert!(!disabled.enabled() && disabled.status().idle());

        // An earlier disable may also have succeeded despite failed readback.
        let already_disabled = reserve_quarantine();
        assert_ne!(already_disabled.0.token, old_token);
        assert!(already_disabled.reset(context).is_ok());
    });
}
