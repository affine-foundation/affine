// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

//! z/Architecture system-mask operations.
//!
//! STNSM stores the current PSW system-mask byte and then ANDs it with its
//! immediate operand. STOSM stores the current byte and then ORs it. SSM is
//! used for exact restoration on exit from a masked scope.

use core::arch::asm;

const EXTERNAL_MASK: u8 = 0x01;
const EXTERNAL_AND_IO_MASKS: u8 = 0x03;

struct RestoreMask(u8);

impl Drop for RestoreMask {
    fn drop(&mut self) {
        // STNSM captured this byte from the executing CPU at scope entry.
        unsafe {
            asm!("ssm 0({ptr})", ptr = in(reg_addr) &self.0, options(nostack));
        }
    }
}

/// Mask external and I/O interrupts for one scope on the executing CPU.
/// The operation runs to completion on this CPU with context switching deferred.
#[inline(always)]
pub(crate) fn with_disabled<R>(operation: impl FnOnce() -> R) -> R {
    let _restore = RestoreMask(store_and_mask::<{ !EXTERNAL_AND_IO_MASKS }>());
    operation()
}

#[inline(always)]
fn store_and_mask<const MASK: u8>() -> u8 {
    let mut saved = 0u8;
    // STNSM writes one byte and applies the mask on the executing CPU.
    unsafe {
        asm!(
            "stnsm 0({ptr}), {mask}",
            ptr = in(reg_addr) &mut saved,
            mask = const MASK,
            options(nostack),
        );
    }
    saved
}

#[inline(always)]
pub fn disable() {
    store_and_mask::<{ !EXTERNAL_AND_IO_MASKS }>();
}

/// All enabled external subclasses must have initialized local handlers.
pub(crate) unsafe fn with_external_enabled<R>(operation: impl FnOnce() -> R) -> R {
    with_enabled::<EXTERNAL_MASK, _>(operation)
}

/// All enabled external and I/O subclasses must have initialized handlers.
pub(crate) unsafe fn with_async_enabled<R>(operation: impl FnOnce() -> R) -> R {
    with_enabled::<EXTERNAL_AND_IO_MASKS, _>(operation)
}

fn with_enabled<const MASK: u8, R>(operation: impl FnOnce() -> R) -> R {
    let mut saved = 0u8;
    unsafe {
        asm!(
            "stosm 0({ptr}), {mask}",
            ptr = in(reg_addr) &mut saved,
            mask = const MASK,
            options(nostack),
        );
    }
    let _restore = RestoreMask(saved);
    operation()
}

pub fn external_enabled() -> bool {
    save_flags() & EXTERNAL_MASK != 0
}

#[inline(always)]
fn save_flags() -> u8 {
    store_and_mask::<{ u8::MAX }>()
}
