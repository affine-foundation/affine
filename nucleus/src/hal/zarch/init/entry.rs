// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

use crate::hal::zarch::cpu::{interrupt, types};
use crate::hal::zarch::init::{protocol, start};
use crate::mm::boot::BootMemoryLayout;
use crate::sys::{execution, logging::log, panic::terminate};
use affine_messages::Diagnostic;
use core::arch::global_asm;

global_asm!(
    include_str!("../asm/head64.S"),
    hal_entry = sym hal_entry_nucleus64,
    hal_early_setup = sym interrupt::hal_early_setup,
    ipl_stack_size = const types::IPL_STACK_SIZE,
);

#[unsafe(export_name = "rs!hal_entry_nucleus64")]
extern "C" fn hal_entry_nucleus64(protocol: *const protocol::Protocol) -> ! {
    // Only the IPL CPU enters here. The frame allocator shares the finalized
    // ledger with every scheduler, so its backing lives for the entire IPL.
    static mut LAYOUT: BootMemoryLayout = BootMemoryLayout::EMPTY;
    let ipl = match unsafe { start::initialize(protocol, &mut *(&raw mut LAYOUT)) } {
        Ok(initialized) => initialized,
        Err(error) => terminate(Some(error.record())),
    };
    log!(AFNHLIN003I);
    unsafe { execution::start(ipl) }
}
