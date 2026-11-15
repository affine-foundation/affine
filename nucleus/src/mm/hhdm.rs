// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

#![allow(dead_code)]

pub const KERNEL_VIRTUAL_OFFSET: u64 = 0xFFFF_8000_0000_0000;

pub const fn to_phys(virt: u64) -> u64 {
    virt - KERNEL_VIRTUAL_OFFSET
}

pub const fn to_virt(phys: u64) -> u64 {
    phys + KERNEL_VIRTUAL_OFFSET
}