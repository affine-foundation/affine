// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

use crate::syscall;
use affine_abi::{
    address::VirtAddr,
    object::{Handle, Rights},
    status::StatusCode,
    syscall::{SPACE_MAP, SPACE_UNMAP},
};
use affine_zx::Window;

const PRIMARY_ALIAS: VirtAddr = VirtAddr::new(0x0000_0001_0000_0000);
const SOURCE: [u8; 32] = *b"AFFINE WINDOW ACCESSOR TEST DATA";

pub fn verify(space: Handle, region: Handle, page_size: u64) -> Result<(), StatusCode> {
    let mut window = Window::bind(region, 0, 0, page_size, true).map_err(status)?;
    let info = window.info().map_err(status)?;
    if info.offset != 0 || info.length != page_size || info.alet == 0 {
        return Err(StatusCode::INTERNAL_FAILURE);
    }
    window.write(127, &SOURCE).map_err(status)?;
    let mut result = [0; SOURCE.len()];
    window.read(127, &mut result).map_err(status)?;
    if result != SOURCE {
        return Err(StatusCode::INTERNAL_FAILURE);
    }
    window.unbind().map_err(status)?;

    syscall::call(
        SPACE_MAP,
        space,
        [
            PRIMARY_ALIAS.get(),
            region.raw(),
            0,
            u64::from((Rights::READ | Rights::WRITE).bits()),
        ],
    )?;
    let mapped = unsafe {
        core::slice::from_raw_parts(PRIMARY_ALIAS.get() as *const u8, 127 + SOURCE.len())
    };
    let matches = mapped[127..127 + SOURCE.len()] == SOURCE;
    syscall::call(SPACE_UNMAP, space, [PRIMARY_ALIAS.get(), 0, 0, 0])?;
    if !matches {
        return Err(StatusCode::INTERNAL_FAILURE);
    }
    Ok(())
}

pub(super) fn status(error: affine_zx::WindowError) -> StatusCode {
    match error {
        affine_zx::WindowError::Status(status) => status,
        affine_zx::WindowError::OutOfRange => StatusCode::INVALID_ADDRESS,
        affine_zx::WindowError::ReadOnly => StatusCode::MISSING_RIGHT,
        affine_zx::WindowError::Unbound => StatusCode::NOT_QUIESCENT,
    }
}
