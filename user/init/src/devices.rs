// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

use crate::syscall;
use affine_abi::{
    bootstrap::Manifest,
    device::{CONSOLE_WRITE_MAX, CSS_CONSOLE_WRITE, CSS_SENSE_ID, CssDeviceInfo, DEVICE_COMPLETE},
    object::{Handle, ObjectType, Rights},
    status::StatusCode,
    syscall::{
        CAP_DUP, CAP_REVOKE, DEVICE_BIND, DEVICE_CSS_INFO, DEVICE_FENCE, DEVICE_SUBMIT, OBJ_CLOSE,
        OBJ_CREATE, OBJ_INFO, PORT_RECV, SIGNAL_LABEL, TIME_NOW, TRANSFER_CANCEL, TRANSFER_QUERY,
    },
};

pub(super) fn check(manifest: &Manifest<'_>, funding: Handle) -> Result<(), StatusCode> {
    let query = |handle| syscall::call(DEVICE_CSS_INFO, handle, [0; 4]);
    if query(funding) != Err(StatusCode::WRONG_TYPE) {
        return Err(StatusCode::INTERNAL_FAILURE);
    }

    let mut previous = None;
    let mut console = None;
    for grant in manifest
        .grants()
        .filter(|grant| grant.kind() == Some(ObjectType::Device))
    {
        let handle = grant.handle;
        let rights = Rights::QUERY
            | Rights::DUP
            | Rights::REVOKE
            | Rights::MANAGE
            | Rights::READ
            | Rights::WRITE;
        let [kind, actual_rights, incarnation] = syscall::call(OBJ_INFO, handle, [0; 4])?;
        let words = query(handle)?;
        let info = CssDeviceInfo::from_words(words).ok_or(StatusCode::INTERNAL_FAILURE)?;
        let identity = (info.set, info.subchannel);
        if kind != ObjectType::Device as u64
            || actual_rights != u64::from(rights.bits())
            || incarnation == 0
            || previous.is_some_and(|previous| previous >= identity)
        {
            return Err(StatusCode::INTERNAL_FAILURE);
        }
        previous = Some(identity);
        if info.device_number == 0x0009 && info.set == 0 {
            console = Some(handle);
        }

        let index = u64::from(manifest.header.first_vacant);
        let [limited, ..] = syscall::call(CAP_DUP, handle, [index, 0, 0, 0])?;
        let limited = Handle::from_raw(limited);
        let result = query(limited);
        syscall::call(OBJ_CLOSE, limited, [0; 4])?;
        if result != Err(StatusCode::MISSING_RIGHT) || query(handle)? != words {
            return Err(StatusCode::INTERNAL_FAILURE);
        }
    }
    if let Some(console) = console {
        check_console(console, funding, manifest.header.first_vacant)?;
    }
    Ok(())
}

fn check_console(device: Handle, funding: Handle, slot: u32) -> Result<(), StatusCode> {
    const BADGE: u64 = 9;
    // EBCDIC 1047 for "ZXF.INIT CSS CONSOLE WRITE".
    const RECORD: &[u8] = &[
        0xe9, 0xe7, 0xc6, 0x4b, 0xc9, 0xd5, 0xc9, 0xe3, 0x40, 0xc3, 0xe2, 0xe2, 0x40, 0xc3, 0xd6,
        0xd5, 0xe2, 0xd6, 0xd3, 0xc5, 0x40, 0xe6, 0xd9, 0xc9, 0xe3, 0xc5,
    ];
    let [port, ..] = syscall::call(
        OBJ_CREATE,
        funding,
        [
            ObjectType::Port as u64,
            u64::from(slot),
            u64::from(Rights::READ.bits()),
            0,
        ],
    )?;
    let port = Handle::from_raw(port);
    let submit = |operation, address, length| {
        syscall::call(DEVICE_SUBMIT, device, [operation, address, length, 0])
            .map(|[ticket, _, _]| ticket)
    };
    let result = |ticket| syscall::call(TRANSFER_QUERY, device, [ticket, 0, 0, 0]);
    let receive = || {
        let [now, ..] = syscall::call(TIME_NOW, Handle::from_raw(0), [0; 4])?;
        let signal =
            syscall::call_registers(PORT_RECV, port.raw(), [0, 0, 0, now + 2_000_000_000])?;
        if signal != [SIGNAL_LABEL, BADGE, DEVICE_COMPLETE, 0] {
            return Err(StatusCode::INTERNAL_FAILURE);
        }
        Ok(())
    };
    let bind = || syscall::call(DEVICE_BIND, device, [port.raw(), BADGE, 0, 0]);
    let fence = || syscall::call(DEVICE_FENCE, device, [0; 4]);

    if submit(CSS_SENSE_ID, 0, 0) != Err(StatusCode::HANDLER_UNAVAILABLE) {
        return Err(StatusCode::INTERNAL_FAILURE);
    }
    bind()?;
    let ticket = submit(CSS_SENSE_ID, 0, 0)?;
    receive()?;
    let [length, first, _] = result(ticket)?;
    if length < 7 || first.to_be_bytes()[..3] != [0xFF, 0x32, 0x15] {
        return Err(StatusCode::INTERNAL_FAILURE);
    }
    if result(ticket) != Err(StatusCode::INVALID_HANDLE)
        || submit(CSS_CONSOLE_WRITE, 0, CONSOLE_WRITE_MAX as u64 + 1)
            != Err(StatusCode::INVALID_ARGUMENT)
        || submit(CSS_CONSOLE_WRITE, u64::MAX, 1) != Err(StatusCode::FAULT)
    {
        return Err(StatusCode::INTERNAL_FAILURE);
    }

    let ticket = submit(
        CSS_CONSOLE_WRITE,
        RECORD.as_ptr() as u64,
        RECORD.len() as u64,
    )?;
    receive()?;
    if result(ticket)? != [RECORD.len() as u64, 0, 0] {
        return Err(StatusCode::INTERNAL_FAILURE);
    }

    fence()?;
    bind()?;
    let ticket = submit(CSS_SENSE_ID, 0, 0)?;
    syscall::call(TRANSFER_CANCEL, device, [ticket, 0, 0, 0])?;
    receive()?;
    match result(ticket) {
        Ok([length, first, _]) if length >= 7 && first.to_be_bytes()[..3] == [0xFF, 0x32, 0x15] => {
        }
        Err(StatusCode::ABORTED | StatusCode::CANCELLED) => {}
        _ => return Err(StatusCode::INTERNAL_FAILURE),
    }
    let [delegated, ..] = syscall::call(
        CAP_DUP,
        device,
        [u64::from(slot + 1), u64::from(Rights::WRITE.bits()), 0, 0],
    )?;
    let delegated = Handle::from_raw(delegated);
    let [ticket, ..] = syscall::call(DEVICE_SUBMIT, delegated, [CSS_SENSE_ID, 0, 0, 0])?;
    syscall::call(CAP_REVOKE, device, [0; 4])?;
    if syscall::call(DEVICE_SUBMIT, delegated, [CSS_SENSE_ID, 0, 0, 0])
        != Err(StatusCode::INVALID_HANDLE)
    {
        return Err(StatusCode::INTERNAL_FAILURE);
    }
    receive()?;
    match result(ticket) {
        Ok([length, ..]) if length >= 7 => {}
        Err(StatusCode::ABORTED | StatusCode::CANCELLED) => {}
        _ => return Err(StatusCode::INTERNAL_FAILURE),
    }
    fence()?;
    syscall::call(OBJ_CLOSE, port, [0; 4])?;
    Ok(())
}
