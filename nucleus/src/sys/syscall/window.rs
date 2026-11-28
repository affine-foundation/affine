// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

use super::handlers::decode_rights;
use super::*;
use affine_abi::{object::Rights, syscall::WINDOW_INFO_ACCESS};

pub(super) fn bind<'a, 'ipl>(
    objects: &mut ObjectAccess<'_, 'a, 'ipl>,
    art: &mut ArtContext<'a, 'ipl>,
    thread: crate::sys::objects::PublishedThread,
    context: &mut KernelContext<'_>,
    call: Call,
) -> Reply {
    let [slot, offset, length, rights] = call.args;
    let slot = usize::try_from(slot).map_err(|_| StatusCode::INVALID_ARGUMENT)?;
    if art.is_lend_slot(slot) {
        return Err(StatusCode::NO_WINDOW_SLOT);
    }
    let requested = decode_rights(rights)?;
    let alet = objects.window_bind(
        context,
        art,
        thread,
        call.handle,
        slot,
        offset,
        length,
        requested,
    )?;
    Ok([alet, 0, 0])
}

pub(super) fn unbind(
    art: &mut ArtContext<'_, '_>,
    context: &mut KernelContext<'_>,
    call: Call,
) -> Reply {
    if call.args != [0; 4] {
        return Err(StatusCode::INVALID_ARGUMENT);
    }
    let slot = usize::try_from(call.handle.raw()).map_err(|_| StatusCode::INVALID_ARGUMENT)?;
    if art.is_lend_slot(slot) {
        return Err(StatusCode::NO_WINDOW_SLOT);
    }
    art.unbind(context, slot).map_err(StatusCode::from)?;
    Ok([0; 3])
}

pub(super) fn info(art: &ArtContext<'_, '_>, call: Call) -> Reply {
    let [query @ (0 | WINDOW_INFO_ACCESS), 0, 0, 0] = call.args else {
        return Err(StatusCode::INVALID_ARGUMENT);
    };
    let slot = usize::try_from(call.handle.raw()).map_err(|_| StatusCode::INVALID_ARGUMENT)?;
    let view = art
        .view(slot)
        .map_err(|_| StatusCode::INVALID_ARGUMENT)?
        .ok_or(StatusCode::INVALID_HANDLE)?;
    if query == WINDOW_INFO_ACCESS {
        let mut rights = Rights::READ | Rights::WINDOW;
        rights.set(Rights::WRITE, view.writable);
        Ok([u64::from(view.alet), view.length, u64::from(rights.bits())])
    } else {
        Ok([view.region_incarnation, view.offset, view.length])
    }
}
