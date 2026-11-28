// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

use super::{fixup, inventory::CpuAddress, translate, types::RegisterPair};
use core::arch::asm;

pub const DIAG_CONSOLE_FN: u16 = 0x008;
pub const MAX_CONSOLE_COMMAND_LEN: usize = 240;
const DIAG_YIELD_FN: u16 = 0x044;
const DIAG_YIELD_TO_FN: u16 = 0x09c;

macro_rules! diagnose_instruction {
    ($code:expr, $rx:literal, $ry:literal $(, $($operands:tt)+)?) => {{
        const {
            assert!($code <= 0x0fff, "DIAG code must fit in 12 bits");
        }
        const INTERRUPTED: u32 = 4;
        let condition: u32;
        asm!(
            "lhi {condition},{interrupted}",
            concat!("diag ", $rx, ",", $ry, ",{code}"),
            "2: ipm {condition}",
            "srl {condition},28",
            "nill {condition},3",
            "3:",
            fixup::entry!("2b", "3b", "{operation}"),
            fixup::entry!("2b", "3b", "{specification}"),
            code = const $code,
            interrupted = const INTERRUPTED,
            operation = const fixup::OPERATION_EXCEPTION,
            specification = const fixup::SPECIFICATION_EXCEPTION,
            condition = out(reg) condition,
            $($($operands)+,)?
            options(nostack),
        );
        (condition != INTERRUPTED).then_some(condition as u8)
    }};
}

#[inline(always)]
pub unsafe fn diagnose<const CODE: u16>(rx: &mut u64, ry: &mut u64) -> Option<u8> {
    unsafe {
        diagnose_instruction!(
            CODE,
            "{rx}",
            "{ry}",
            rx = inout(reg) * rx,
            ry = inout(reg) * ry
        )
    }
}

#[inline(always)]
pub unsafe fn diagnose_pairs<const CODE: u16>(
    rx: &mut RegisterPair,
    ry: &mut RegisterPair,
) -> Option<u8> {
    unsafe {
        diagnose_instruction!(
            CODE, "%r2", "%r4",
            inout("r2") rx.even,
            inout("r3") rx.odd,
            inout("r4") ry.even,
            inout("r5") ry.odd
        )
    }
}

pub unsafe fn console_command(ebcdic: &[u8]) {
    let Some(mut address) = translate::real_address(ebcdic.as_ptr()) else {
        return;
    };
    let mut length = ebcdic.len() as u64;
    unsafe {
        diagnose::<DIAG_CONSOLE_FN>(&mut address, &mut length);
    }
}

pub(super) fn yield_slice() -> bool {
    unsafe { diagnose_instruction!(DIAG_YIELD_FN, "%r0", "%r0").is_some() }
}

pub(super) fn yield_to(cpu: CpuAddress) -> bool {
    unsafe {
        diagnose_instruction!(
            DIAG_YIELD_TO_FN, "{target}", "%r0",
            target = in(reg) u64::from(cpu.get())
        )
        .is_some()
    }
}
