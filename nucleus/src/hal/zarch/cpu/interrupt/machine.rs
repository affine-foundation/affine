// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

use super::io::IoInterruption;
use crate::hal::zarch::cpu::{crash, lowcore};
use crate::sys::panic::{terminate, terminate_with};
use affine_messages::ids;
use core::ptr;

pub(super) fn terminate_unhandled_io(interruption: IoInterruption) -> ! {
    let _ = interruption;
    terminate(Some(ids::AFNHLCP055E))
}

pub(super) extern "C" fn machine_check() -> ! {
    let lc = lowcore::current();
    let code = unsafe { ptr::addr_of!((*lc).mcck_interruption_code).read_volatile() };
    terminate_with(Some(ids::AFNHLCP054E(code)), crash::machine_check(code));
}

pub(super) extern "C" fn unexpected_restart() -> ! {
    terminate(Some(ids::AFNHLCP057E))
}
