// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

use core::arch::asm;

/// Resolve a virtual operand in the current PSW address space.
pub(super) fn real_address(operand: *const u8) -> Option<u64> {
    let address: u64;
    let condition: u32;
    // SAFETY: LRAG reports a successful DAT translation in condition code zero.
    unsafe {
        asm!(
            "lrag {address},0({operand})",
            "ipm {condition}",
            "srl {condition},28",
            address = out(reg) address,
            condition = out(reg) condition,
            operand = in(reg_addr) operand,
            options(nostack, readonly),
        );
    }
    (condition & 3 == 0).then_some(address)
}

#[inline]
#[allow(unused_assignments)]
pub fn translate_in_place(buf: &mut [u8], table: &[u8; 256]) {
    if buf.is_empty() {
        return;
    }
    let mut ptr = buf.as_mut_ptr();
    let mut len = buf.len();

    // SAFETY:
    // TR indexes the table with each input byte. Both operands stay borrowed
    // for the duration of the translation.
    unsafe {
        asm!(
        "srlg  %r0, {len}, 8",
        "ltgr  %r0, %r0",
        "jz    2f",
        "1:",
        "tr    0(256, {ptr}), 0({tbl})",
        "la    {ptr}, 256({ptr})",
        "brctg %r0, 1b",
        "2:",
        "nill  {len}, 255",
        "jz    4f",
        "aghi  {len}, -1",
        "exrl  {len}, 3f",
        "j     4f",
        "3:",
        "tr    0(1, {ptr}), 0({tbl})",
        "4:",
        ptr = inout(reg_addr) ptr,
        len = inout(reg) len,
        tbl = in(reg_addr) table.as_ptr(),
        out("r0") _,
        options(nostack),
        );
    }
}
