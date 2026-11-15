// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

use core::panic::PanicInfo;

#[panic_handler]
fn panic(_info: &PanicInfo) -> ! {
    loop {
        core::hint::spin_loop();
    }
}