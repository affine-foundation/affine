// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

use affine_uf::{
    address::VirtAddr,
    object::{Handle, Rights},
    status::StatusCode,
    syscall::{self,SPACE_MAP, SPACE_UNMAP},
};
use affine_uf::window::Window;

const PRIMARY_ALIAS: VirtAddr = VirtAddr::new(0x0000_0001_0000_0000);
const SOURCE: [u8; 32] = *b"AFFINE WINDOW ACCESSOR TEST DATA";

pub fn verify(space: Handle, region: Handle, page_size: u64) -> Result<(), StatusCode> {
    let map = |rights: Rights| {
        syscall::call(
            SPACE_MAP,
            space,
            [
                PRIMARY_ALIAS.get(),
                region.raw(),
                0,
                u64::from(rights.bits()),
            ],
        )
    };
    let unmap = || syscall::call(SPACE_UNMAP, space, [PRIMARY_ALIAS.get(), 0, 0, 0]);
    let read_execute = Rights::READ | Rights::EXEC;
    let mut window = Window::bind(region, 0, 0, page_size, true).map_err(status)?;
    let info = window.info().map_err(status)?;
    if info.offset != 0
        || info.length != page_size
        || info.alet == 0
        || map(read_execute) != Err(StatusCode::BUSY)
    {
        return Err(StatusCode::INTERNAL_FAILURE);
    }
    window.write(127, &SOURCE).map_err(status)?;
    let mut result = [0; SOURCE.len()];
    window.read(127, &mut result).map_err(status)?;
    if result != SOURCE {
        return Err(StatusCode::INTERNAL_FAILURE);
    }
    window.unbind().map_err(status)?;

    map(read_execute)?;
    if !matches!(
        Window::bind(region, 0, 0, page_size, true).map_err(status),
        Err(StatusCode::BUSY)
    ) {
        return Err(StatusCode::INTERNAL_FAILURE);
    }
    let mut read_only = Window::bind(region, 0, 0, page_size, false).map_err(status)?;
    read_only.read(127, &mut result).map_err(status)?;
    if result != SOURCE {
        return Err(StatusCode::INTERNAL_FAILURE);
    }
    read_only.unbind().map_err(status)?;
    unmap()?;

    map(Rights::READ | Rights::WRITE)?;
    let mapped = unsafe {
        core::slice::from_raw_parts(PRIMARY_ALIAS.get() as *const u8, 127 + SOURCE.len())
    };
    let matches = mapped[127..127 + SOURCE.len()] == SOURCE;
    unmap()?;
    if !matches {
        return Err(StatusCode::INTERNAL_FAILURE);
    }
    Ok(())
}

pub(super) fn status(error: affine_uf::window::WindowError) -> StatusCode {
    match error {
        affine_uf::window::WindowError::Status(status) => status,
        affine_uf::window::WindowError::OutOfRange => StatusCode::INVALID_ADDRESS,
        affine_uf::window::WindowError::ReadOnly => StatusCode::MISSING_RIGHT,
        affine_uf::window::WindowError::Unbound => StatusCode::NOT_QUIESCENT,
    }
}
