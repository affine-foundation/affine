// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

use affine_abi::{object::Handle, status::StatusCode};
use core::arch::asm;

pub fn call_registers(
    selector: u64,
    argument: u64,
    args: [u64; 4],
) -> Result<[u64; 4], StatusCode> {
    let [arg0, arg1, arg2, arg3] = args;
    let status: u64;
    let (value0, value1, value2, value3);
    unsafe {
        asm!(
            "svc 0",
            lateout("r0") _,
            inlateout("r1") selector => _,
            inlateout("r2") argument => status,
            inlateout("r3") arg0 => value0,
            inlateout("r4") arg1 => value1,
            inlateout("r5") arg2 => value2,
            inlateout("r6") arg3 => value3,
            options(nostack),
        );
    }
    let status = StatusCode::from_raw(status as u32);
    if status.is_success() {
        Ok([value0, value1, value2, value3])
    } else {
        Err(status)
    }
}

pub fn call(selector: u64, handle: Handle, args: [u64; 4]) -> Result<[u64; 3], StatusCode> {
    let [value0, value1, value2, _] = call_registers(selector, handle.raw(), args)?;
    Ok([value0, value1, value2])
}

pub fn exit(value: u64) -> ! {
    unsafe {
        asm!(
            "svc 0",
            ".short 0",
            in("r1") affine_abi::syscall::THREAD_EXIT,
            in("r2") 0_u64,
            in("r3") value,
            in("r4") 0_u64,
            in("r5") 0_u64,
            in("r6") 0_u64,
            options(noreturn, nostack),
        )
    }
}
