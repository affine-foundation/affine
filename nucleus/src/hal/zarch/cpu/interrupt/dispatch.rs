// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

//! Non-allocating hard-interrupt registration and dispatch.
//!
//! Handlers receive an [`IrqContext`] token.  That token deliberately exposes
//! only CPU-local state, which keeps the hard-interrupt path from acquiring
//! ordinary kernel locks or allocating.  Registration is restricted to the
//! architecture bring-up path and uses a compare-and-swap per vector.

use super::{context::IrqContext, io::IoInterruption};
use core::sync::atomic::{AtomicUsize, Ordering};

pub(crate) const VECTOR_COUNT: usize = 256;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum DispatchResult {
    Handled,
    Unhandled,
}

pub(crate) type Handler = fn(&IrqContext, IoInterruption) -> DispatchResult;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum RegistrationError {
    VectorOutOfRange,
    AlreadyRegistered,
}

static HANDLERS: [AtomicUsize; VECTOR_COUNT] = [const { AtomicUsize::new(0) }; VECTOR_COUNT];

pub(in crate::hal::zarch) fn register(
    vector: u16,
    handler: Handler,
) -> Result<(), RegistrationError> {
    let Some(slot) = HANDLERS.get(usize::from(vector)) else {
        return Err(RegistrationError::VectorOutOfRange);
    };
    slot.compare_exchange(
        0,
        handler as *const () as usize,
        Ordering::Release,
        Ordering::Relaxed,
    )
    .map(|_| ())
    .map_err(|_| RegistrationError::AlreadyRegistered)
}

pub(crate) fn dispatch(context: &IrqContext, interruption: IoInterruption) -> DispatchResult {
    let Some(slot) = HANDLERS.get(usize::from(interruption.vector())) else {
        return DispatchResult::Unhandled;
    };
    let address = slot.load(Ordering::Acquire);
    if address == 0 {
        return DispatchResult::Unhandled;
    }
    // Registration stores a valid function pointer in this slot and never
    // removes it while a CPU can enter the handler. The acquire load pairs
    // with the release publication above.
    let handler: Handler = unsafe { core::mem::transmute(address) };
    handler(context, interruption)
}
