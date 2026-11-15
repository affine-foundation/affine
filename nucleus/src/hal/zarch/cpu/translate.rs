// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

use core::arch::asm;

#[inline]
#[allow(unused_assignments)]
pub fn translate_in_place(buf: &mut [u8], table: *const u8) {
    if buf.is_empty() {
        return;
    }
    let mut ptr = buf.as_mut_ptr();
    let mut len = buf.len();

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
        tbl = in(reg_addr) table,
        out("r0") _,
        options(nostack),
        );
    }
}
