// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

#![allow(dead_code)]

pub const CACHE_LINE_SIZE: usize = 256;
pub const STACK_FRAME_SIZE: usize = 160;
pub const STACK_SIZE: usize = 0x4000;
pub const IPL_STACK_SIZE: usize = 0x1_0000;
pub const MCCK_STACK_SIZE: usize = STACK_SIZE;
pub const ASYNC_STACK_SIZE: usize = 0x1000_0;
pub const NODAT_STACK_SIZE: usize = 0x2000;
pub const SF_GPRS: usize = 48;
pub const SF_RETADDR: usize = 112;

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StackFrame {
    backchain: u64,
    eos: u64,
    glue: [u64; 4],
    gprs: [u64; 10],
    fp_area: [u64; 4],
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RegisterPair {
    pub even: u64,
    pub odd: u64,
}

impl RegisterPair {
    #[inline]
    pub const fn as_u128(self) -> u128 {
        ((self.even as u128) << 64) | (self.odd as u128)
    }
}

const _: () = {
    assert!(size_of::<RegisterPair>() == 16);
    assert!(size_of::<StackFrame>() == STACK_FRAME_SIZE);
};
