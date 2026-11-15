// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

#![no_std]
#![no_main]

mod hal;
mod libk;
mod mm;
mod drivers;

pub fn affine_global_initialize() -> ! {
    loop {
        core::hint::spin_loop();
    }
}
