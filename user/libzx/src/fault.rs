// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

use affine_abi::{
    object::{Handle, Rights},
    status::StatusCode,
    syscall::FAULT_MAP_RETRY,
};

/// Fill the missing fault page and retry through the current Thread's reply.
pub fn map_and_retry(
    reply: u64,
    space: Handle,
    region: Handle,
    offset: u64,
    rights: Rights,
) -> Result<(), StatusCode> {
    crate::syscall::call(
        FAULT_MAP_RETRY,
        Handle::from_raw(reply),
        [space.raw(), region.raw(), offset, u64::from(rights.bits())],
    )
    .map(|_| ())
}
