// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

use crate::hal::zarch::cpu::psw::PSW_MASK_DISABLED_WAIT;
use crate::hal::zarch::init::protocol::Protocol;
use crate::affine_global_initialize;
use core::arch::global_asm;

pub const AFFINE_BOOT_STACK_SIZE: u64 = 0x4000;

global_asm!(
    include_str!("../asm/head64.S"),
    psw_mask_disabled_wait = const PSW_MASK_DISABLED_WAIT,
    boot_stack_size = const AFFINE_BOOT_STACK_SIZE,
);

#[unsafe(export_name = "rs!__affine_start_kernel64")]
extern "C" fn __affine_start_kernel64(protocol: *const Protocol) -> ! {
    assert!(!protocol.is_null());
    assert!(protocol.is_aligned());
    let proto = unsafe { &*protocol };
    assert!(proto.is_valid());
    affine_global_initialize();
}
