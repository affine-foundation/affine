// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

use super::fixup;
use core::arch::asm;

const HOME: u64 = 0x00c1;
const PRIMARY: u64 = 0x0001;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AccessFault {
    Protection,
    Translation,
}

#[derive(Clone, Copy)]
pub enum Direction {
    FromUser,
    ToUser,
}

pub unsafe fn copy(
    direction: Direction,
    home: u64,
    primary: u64,
    length: usize,
) -> Result<(), AccessFault> {
    let (destination, source, controls) = match direction {
        Direction::FromUser => (home, primary, (HOME << 16) | PRIMARY),
        Direction::ToUser => (primary, home, (PRIMARY << 16) | HOME),
    };
    let result: u32;
    // SAFETY:
    // Translation exceptions nullify MVCOS. A protection exception can
    // leave the old PSW at the instruction or at the following halfword.
    unsafe {
        asm!(
            "2: mvcos 0({destination}),0({source}),{length}",
            "3: lhi {result},0",
            "j 6f",
            "4: lhi {result},1",
            "j 6f",
            "5: lhi {result},2",
            "6:",
            fixup::entry!("2b", "4b", "0x04"),
            fixup::entry!("3b", "4b", "0x04"),
            fixup::entry!("2b", "5b", "0x10"),
            fixup::entry!("2b", "5b", "0x11"),
            fixup::entry!("2b", "5b", "0x05"),
            fixup::entry!("2b", "5b", "0x38"),
            fixup::entry!("2b", "5b", "0x39"),
            fixup::entry!("2b", "5b", "0x3a"),
            fixup::entry!("2b", "5b", "0x3b"),
            fixup::entry!("3b", "5b", "0x05"),
            fixup::entry!("3b", "5b", "0x10"),
            fixup::entry!("3b", "5b", "0x11"),
            fixup::entry!("3b", "5b", "0x38"),
            fixup::entry!("3b", "5b", "0x39"),
            fixup::entry!("3b", "5b", "0x3a"),
            fixup::entry!("3b", "5b", "0x3b"),
            destination = in(reg_addr) destination,
            source = in(reg_addr) source,
            length = in(reg) length,
            in("r0") controls,
            result = lateout(reg) result,
            options(nostack),
        );
    }
    match result {
        0 => Ok(()),
        1 => Err(AccessFault::Protection),
        _ => Err(AccessFault::Translation),
    }
}
