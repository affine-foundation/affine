// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

use affine_abi::{object::Handle, status::StatusCode};

pub use affine_zx::syscall::{call_registers, exit};

pub fn call(selector: u64, handle: Handle, args: [u64; 4]) -> Result<[u64; 3], StatusCode> {
    affine_zx::syscall::call(selector, handle, args)
}
