// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

#![no_std]
#![no_main]

mod drivers;
mod hal;
mod libk;
mod mm;
mod sync;
mod sys;

#[cfg(feature = "ipl-tests")]
#[path = "../tests/ipl/mod.rs"]
mod ipl_tests;
