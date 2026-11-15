// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

use crate::hal::zarch::cpu::psw;
use crate::hal::zarch::cpu::types;
use crate::hal::zarch::cpu::facility;
use crate::hal::zarch::cpu::ctlreg;
use crate::hal::zarch::init::protocol;
use crate::affine_global_initialize;
use core::arch::global_asm;

global_asm!(
    include_str!("../asm/head64.S"),
    psw_mask_disabled_wait = const psw::PswMask::DISABLED_WAIT.into_bits(),
    boot_stack_size = const types::STACK_SIZE,
);

#[unsafe(export_name = "rs!__affine_start_kernel64")]
extern "C" fn __affine_start_kernel64(protocol: *const protocol::Protocol) -> ! {
    assert!(!protocol.is_null());
    assert!(protocol.is_aligned());
    let proto = unsafe { &*protocol };
    assert!(proto.is_valid());

    facility::init(None);
    ctlreg::init();
    affine_global_initialize();
}
