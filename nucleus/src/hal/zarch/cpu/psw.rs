// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

#![allow(dead_code)]

use bitflags::bitflags;
use bitfield_struct::{bitenum, bitfield};
use core::arch::asm;

#[bitenum]
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AddressSpaceControl {
    #[fallback]
    Primary = 0,
    AccessRegister = 1,
    Secondary = 2,
    Home = 3,
}

#[bitenum]
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AddressingMode {
    #[fallback]
    Invalid = 0b10,
    Amode64 = 0b11,
    Amode31 = 0b01,
    Amode24 = 0b00,
}

bitflags! {
    #[repr(transparent)]
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
    pub struct PgmMask: u8 {
        const FIXED_POINT_OVERFLOW   = 1 << 3; // bit 20
        const DECIMAL_OVERFLOW       = 1 << 2; // bit 21
        const HFP_EXPONENT_UNDERFLOW = 1 << 1; // bit 22
        const HFP_SIGNIFICANCE       = 1 << 0; // bit 23
    }
}

impl PgmMask {
    pub const fn into_bits(self) -> u8 {
        self.bits()
    }
}

#[bitfield(u64, order = Msb)]
#[derive(PartialEq, Eq)]
pub struct PswMask {
    #[bits(1)]  _r0: u8,                         // bit 0
    pub per_mask: bool,                          // bit 1
    #[bits(3)]  _r1: u8,                         // bits 2..=4
    pub dat_mode: bool,                          // bit 5
    pub io_mask: bool,                           // bit 6
    pub external_mask: bool,                     // bit 7
    #[bits(4)]  pub psw_key: u8,                 // bits 8..=11
    #[bits(1)]  _r2: bool,                       // bit 12
    pub machine_check_mask: bool,                // bit 13
    pub wait_state: bool,                        // bit 14
    pub problem_state: bool,                     // bit 15
    #[bits(2)]  pub address_space_control: AddressSpaceControl, // bits 16..=17
    #[bits(2)]  pub condition_code: u8,                         // bits 18..=19
    #[bits(4, from = PgmMask::from_bits_retain, default = PgmMask::empty())]
        pub pgm_mask: PgmMask,                       // bits 20..=23
    #[bits(7)]  _r3: u8,                             // bits 24..=30
    #[bits(2)]  pub addressing_mode: AddressingMode, // bits 31..=32
    #[bits(31)] _r4: u32,                            // bits 33..=63
}

impl PswMask {
    pub const KERNEL: Self = Self::new()
        .with_addressing_mode(AddressingMode::Amode64);
    pub const KERNEL_DAT: Self = Self::KERNEL
        .with_dat_mode(true)
        .with_address_space_control(AddressSpaceControl::Home);
    pub const DISABLED_WAIT: Self = Self::KERNEL
        .with_wait_state(true);
}

#[repr(C, align(8))]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct ZPsw {
    pub mask:    PswMask,
    pub address: u64,
}

const _: () = {
    assert!(size_of::<ZPsw>() == 16);
    assert!(align_of::<ZPsw>() >= 8);
};

#[inline(always)]
pub unsafe fn lpswe(psw: &ZPsw) -> ! {
    unsafe {
        asm!(
            "lpswe 0({psw})",
            psw = in(reg_addr) psw,
            options(noreturn, nostack)
        )
    }
}

#[inline(always)]
pub fn disabled_wait() -> ! {
    unsafe {
        lpswe(&ZPsw {
            mask: PswMask::DISABLED_WAIT,
            address: 0,
        })
    }
}
