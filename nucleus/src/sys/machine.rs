// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

use crate::mm::boot::PAGE_SIZE;
use affine_abi::machine::{ExecutionFlags, INTERFACE_VERSION, MachineInfo};
use core::sync::atomic::{AtomicU64, Ordering};

static EXECUTION_FLAGS: AtomicU64 = AtomicU64::new(0);

/// IPL publishes the execution policy before entering any user context.
pub(super) fn initialize(
    development: bool,
    root_initialized: bool,
    execute_protection: bool,
    root_verified: bool,
) {
    let mut flags = ExecutionFlags::empty();
    flags.set(ExecutionFlags::DEVELOPMENT_ALLOWED, development);
    flags.set(
        ExecutionFlags::ROOT_LAYOUT_VALIDATED | ExecutionFlags::ROOT_BACKING_INITIALIZED,
        root_initialized,
    );
    flags.set(
        ExecutionFlags::INSTRUCTION_EXECUTION_PROTECTION,
        execute_protection,
    );
    flags.set(ExecutionFlags::ROOT_SIGNATURE_VERIFIED, root_verified);
    EXECUTION_FLAGS.store(flags.bits(), Ordering::Release);
}

pub(super) fn publish_art() {
    EXECUTION_FLAGS.fetch_or(ExecutionFlags::ART_VERIFIED.bits(), Ordering::Release);
}

pub(super) fn art_verified() -> bool {
    EXECUTION_FLAGS.load(Ordering::Acquire) & ExecutionFlags::ART_VERIFIED.bits() != 0
}

pub(super) fn info() -> MachineInfo {
    MachineInfo {
        version: INTERFACE_VERSION,
        execution: ExecutionFlags::from_bits_retain(EXECUTION_FLAGS.load(Ordering::Acquire)),
        base_page_bytes: PAGE_SIZE,
    }
}
