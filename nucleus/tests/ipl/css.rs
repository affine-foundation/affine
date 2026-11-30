// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

use super::{Addressing, Command, Completion, Error, ResetError, Transfer, irq};
use crate::{
    hal::zarch::cpu::clock::{TimingFacilities, TodTicks, timer::TimerInterrupt},
    mm::pool::Pool,
    sync::KernelContext,
};

const TIMEOUT: TodTicks = TodTicks::from_ns_ceil(500_000_000).unwrap();

pub(crate) fn run(context: &mut KernelContext<'_>, pool: &Pool<'_, '_>) {
    let mut console = None;
    super::super::discover(context, |_, device| {
        if device.device_number == 0x0009 {
            console = Some(device);
        }
        console.is_none()
    })
    .unwrap();
    let console = console.expect("MISSING CSS TEST CONSOLE");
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
            .unwrap_or_else(|error| check(error))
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
    let id = run(context, Addressing::Direct, false);
    let Completion::SenseId { data, length } = id else {
        panic!("MISSING SENSE ID");
    };
    assert!(length >= 7);
    assert_eq!(&data[..3], &[0xFF, 0x32, 0x15]);
    assert_eq!(run(context, Addressing::Format2Idaw, false), id);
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
    assert!(cancelled == Completion::Cancelled || cancelled == id);
    assert_eq!(run(context, Addressing::Direct, false), id);
    assert_eq!(
        pool.usage(context).unwrap().charged_bytes,
        before.charged_bytes
    );
}
