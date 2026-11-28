// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

use affine_abi::address::PhysAddr;
use core::arch::asm;

pub(in crate::hal::zarch) const QUIESCING: u8 = 0;
pub(in crate::hal::zarch) const NONQUIESCING: u8 = 8;

/// Read the key of a real frame. The storage-key-removal facility must be
/// absent and the address must designate storage outside the prefix area.
pub(in crate::hal::zarch) unsafe fn read(frame: PhysAddr) -> u8 {
    let key: u64;
    unsafe {
        asm!(
            "iske {key},{frame}",
            key = lateout(reg) key,
            frame = in(reg) frame.get(),
            options(nostack, preserves_flags),
        );
    }
    key as u8
}

/// The caller owns the frame and has excluded access through existing
/// nonzero storage keys. The storage-key-removal facility must be absent.
/// NONQUIESCING additionally requires facility 14 and exclusive access
/// to the frame by the executing CPU.
pub(in crate::hal::zarch) unsafe fn write<const MODE: u8>(frame: PhysAddr, key: u8) {
    const {
        assert!(MODE == QUIESCING || MODE == NONQUIESCING);
    }
    unsafe {
        asm!(
            "sske {key},{frame},{mode}",
            mode = const MODE,
            key = in(reg) u64::from(key),
            frame = in(reg) frame.get(),
            options(nostack, preserves_flags),
        );
    }
}
