// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

#![allow(dead_code)]

use crate::hal::zarch::cpu::types;
use core::arch::asm;

pub const DIAG_CONSOLE_FN: u16 = 0x008;

#[inline(always)]
pub unsafe fn diagnose<const CODE: u16>(r1: &mut u64, r2: &mut u64) -> u8 {
    const {
        assert!(CODE <= 0x0FFF, "DIAG code must fit in 12-bit displacement");
    }
    let cc: u32;
    unsafe {
        asm!(
            "diag {r1}, {r2}, {code}",
            "ipm  {cc}",
            "srl  {cc}, 28",
            r1 = inout(reg) *r1,
            r2 = inout(reg) *r2,
            cc = out(reg) cc,
            code = const CODE,
            options(nostack),
        );
    }
    (cc & 0x3) as u8
}

#[inline(always)]
pub unsafe fn diagnose_pairs<const CODE: u16>(
    rx: &mut types::RegisterPair,
    ry: &mut types::RegisterPair,
) -> u8 {
    const {
        assert!(CODE <= 0x0FFF, "DIAG code must fit in 12-bit displacement");
    }
    let cc: u32;
    unsafe {
        asm!(
            "diag %r2, %r4, {code}",
            "ipm  {cc}",
            "srl  {cc}, 28",
            inout("r2") rx.even,
            inout("r3") rx.odd,
            inout("r4") ry.even,
            inout("r5") ry.odd,
            cc = out(reg) cc,
            code = const CODE,
            options(nostack),
        );
    }
    (cc & 0x3) as u8
}

/// Issue DIAG 8 with an EBCDIC message buffer (no response).
#[inline]
pub unsafe fn diag8(ebcdic_msg: &[u8]) {
    let mut r2 = ebcdic_msg.as_ptr() as u64;
    let mut r3 = ebcdic_msg.len() as u64;
    unsafe {
        let _ = diagnose::<DIAG_CONSOLE_FN>(&mut r2, &mut r3);
    }
}