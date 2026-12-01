// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

use super::{receive, submit};
use crate::syscall;
use affine_abi::{
    device::CSS_SENSE_ID,
    object::{Handle, ObjectType, Rights},
    status::StatusCode,
    syscall::{
        CAP_DUP, CAP_REVOKE, DEVICE_BIND, DEVICE_EVENTS, DEVICE_FENCE, DEVICE_LISTEN, OBJ_CLOSE,
        OBJ_CREATE, THREAD_YIELD, TRANSFER_QUERY,
    },
};

pub(super) fn check(device: Handle, funding: Handle, slot: u32) -> Result<(), StatusCode> {
    const BADGE: u64 = 0x1F;
    let rights = Rights::READ | Rights::DUP | Rights::REVOKE;
    let [port, ..] = syscall::call(
        OBJ_CREATE,
        funding,
        [
            ObjectType::Port as u64,
            u64::from(slot),
            u64::from(rights.bits()),
            0,
        ],
    )?;
    let port = Handle::from_raw(port);
    let [derived, ..] = syscall::call(
        CAP_DUP,
        port,
        [u64::from(slot + 1), u64::from(Rights::READ.bits()), 0, 0],
    )?;
    let bind = |port| syscall::call(DEVICE_BIND, device, [port, BADGE, 0, 0]);
    let listen = || syscall::call(DEVICE_LISTEN, device, [0; 4]);
    let sense = || submit(device, CSS_SENSE_ID, 0, 0);
    let collect = |ticket| receive(port, device, ticket, BADGE)?;
    let identity = |ticket| {
        let [length, first, _] = collect(ticket)?;
        if length < 7 || first.to_be_bytes()[4..6] != [0x32, 0x78] {
            return Err(StatusCode::DEVICE_ERROR);
        }
        Ok(())
    };

    bind(derived)?;
    identity(sense()?)?;
    listen()?;
    let first = sense()?;
    identity(first)?;
    let second = sense()?;
    if first == second
        || syscall::call(TRANSFER_QUERY, device, [first, 0, 0, 0])
            != Err(StatusCode::INVALID_HANDLE)
    {
        return Err(StatusCode::INTERNAL_FAILURE);
    }
    identity(second)?;

    // Revocation must retire the idle route without any device interrupt.
    syscall::call(CAP_REVOKE, port, [0; 4])?;
    let deadline = super::console::now()?.saturating_add(2_000_000_000);
    loop {
        match bind(port.raw()) {
            Ok(_) => break,
            Err(StatusCode::BUSY) if super::console::now()? < deadline => {
                syscall::call(THREAD_YIELD, Handle::from_raw(0), [0; 4])?;
            }
            Err(status) => return Err(status),
        }
    }
    if syscall::call(DEVICE_EVENTS, device, [0; 4]) != Err(StatusCode::INVALID_HANDLE) {
        return Err(StatusCode::INTERNAL_FAILURE);
    }
    identity(sense()?)?;
    listen()?;
    syscall::call(OBJ_CLOSE, port, [0; 4])?;
    let [replacement, ..] = syscall::call(
        OBJ_CREATE,
        funding,
        [
            ObjectType::Port as u64,
            u64::from(slot),
            u64::from(Rights::READ.bits()),
            0,
        ],
    )?;
    bind(replacement)?;
    let [length, ..] = receive(Handle::from_raw(replacement), device, sense()?, BADGE)??;
    if length < 7 {
        return Err(StatusCode::DEVICE_ERROR);
    }
    syscall::call(DEVICE_FENCE, device, [0; 4])?;
    syscall::call(OBJ_CLOSE, Handle::from_raw(replacement), [0; 4]).map(|_| ())
}
