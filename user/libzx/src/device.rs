// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

use affine_abi::{device::DeviceInfo, object::Handle, status::StatusCode, syscall::DEVICE_QUERY};

/// Read the endpoint's guest-visible interface and supported submission modes.
pub fn query(device: Handle) -> Result<DeviceInfo, StatusCode> {
    let words = crate::syscall::call(DEVICE_QUERY, device, [0; 4])?;
    DeviceInfo::from_words(words).ok_or(StatusCode::UNSUPPORTED)
}
