// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

use affine_uf::{css, device};

mod console;
mod ctc;
#[cfg(feature = "css-stress")]
mod css_stress;
mod eckd;
mod service;
mod terminal;
use affine_uf::{
    bootstrap::Manifest,
    device::{
        CONSOLE_WRITE_MAX, CSS_CONSOLE_WRITE, CSS_SENSE_ID, CssDeviceInfo, DeviceInfo,
        DeviceInterface, DeviceModes,
    },
    object::{Handle, ObjectType, Rights},
    status::StatusCode,
    syscall::{
        self,         CAP_DUP, CAP_REVOKE, DEVICE_BIND, DEVICE_CSS_INFO, DEVICE_FENCE, DEVICE_QUERY, DEVICE_SUBMIT,
        DEVICE_SUBMIT_TIMED, OBJ_CLOSE,
        OBJ_CREATE, OBJ_INFO, POOL_USAGE, TRANSFER_CANCEL, TRANSFER_QUERY,
    },
};

const TRANSFER_TIMEOUT_NS: u64 = 750_000_000;
const COMPLETION_WAIT_NS: u64 = 2_000_000_000;

fn submit(device: Handle, command: u64, address: u64, length: u64) -> Result<u64, StatusCode> {
    css::submit(device, command, address, length, TRANSFER_TIMEOUT_NS)
}

fn receive(
    port: Handle,
    device: Handle,
    ticket: u64,
    badge: u64,
) -> Result<Result<[u64; 3], StatusCode>, StatusCode> {
    css::receive(
        port,
        device,
        ticket,
        badge,
        console::now()?.saturating_add(COMPLETION_WAIT_NS),
    )
}

pub(super) fn check(
    manifest: &Manifest<'_>,
    funding: Handle,
    space: Handle,
    page: u64,
    client_cpu: u64,
) -> Result<(), StatusCode> {
    let query = |handle| syscall::call(DEVICE_CSS_INFO, handle, [0; 4]);
    if query(funding) != Err(StatusCode::WRONG_TYPE)
        || device::query(funding) != Err(StatusCode::WRONG_TYPE)
    {
        return Err(StatusCode::INTERNAL_FAILURE);
    }

    let mut previous = None;
    let mut console = None;
    let mut disk = None;
    let mut display = None;
    let mut ctc_pair = [None; 2];
    for grant in manifest
        .grants()
        .filter(|grant| grant.kind() == Some(ObjectType::Device))
    {
        let handle = grant.handle;
        let info = device::query(handle)?;
        if info != (DeviceInfo {
            interface: DeviceInterface::ChannelSubsystem,
            modes: DeviceModes::CSS_COMMAND,
        }) || syscall::call(DEVICE_QUERY, handle, [1, 0, 0, 0]) != Err(StatusCode::INVALID_ARGUMENT)
        {
            return Err(StatusCode::INTERNAL_FAILURE);
        }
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
        if info.set == 0 {
            match info.device_number {
                0x0009 => console = Some(handle),
                0x001F => display = Some(handle),
                0x0110 => disk = Some(handle),
                0x0120 | 0x0121 => ctc_pair[usize::from(info.device_number - 0x0120)] = Some(handle),
                _ => {}
            }
        }

        let index = u64::from(manifest.header.first_vacant);
        let [limited, ..] = syscall::call(CAP_DUP, handle, [index, 0, 0, 0])?;
        let limited = Handle::from_raw(limited);
        let result = query(limited);
        let generic_result = device::query(limited);
        syscall::call(OBJ_CLOSE, limited, [0; 4])?;
        if result != Err(StatusCode::MISSING_RIGHT)
            || generic_result != Err(StatusCode::MISSING_RIGHT)
            || query(handle)? != words
        {
            return Err(StatusCode::INTERNAL_FAILURE);
        }
    }
    if let Some(console) = console {
        check_console(console, funding, manifest.header.first_vacant)?;
    }
    let other_io = || {
        if let Some(display) = display {
            terminal::check(display, funding, manifest.header.first_vacant)?;
        }
        if let Some(disk) = disk {
            eckd::check(disk, manifest, funding, space, page)?;
        }
        Ok(())
    };
    if let [Some(left), Some(right)] = ctc_pair {
        if display.is_none() || disk.is_none() {
            return Err(StatusCode::DEVICE_ERROR);
        }
        let header = &manifest.header;
        let reserved = header.vacant_count.checked_sub(2).ok_or(StatusCode::OUT_OF_POOL)?;
        let first = header.first_vacant + reserved;
        ctc::check(
            [left, right],
            console.ok_or(StatusCode::DEVICE_ERROR)?,
            funding,
            first,
            other_io,
        )?;
    } else {
        other_io()?;
    }
    #[cfg(feature = "css-stress")]
    css_stress::run(
        disk.ok_or(StatusCode::DEVICE_ERROR)?,
        console.ok_or(StatusCode::DEVICE_ERROR)?,
        manifest,
        funding,
        space,
        page,
    )?;
    if let Some(disk) = disk {
        service::check(disk, console, manifest, funding, space, page, client_cpu)?;
    }
    Ok(())
}

pub(super) fn report_benchmark(
    manifest: &Manifest<'_>,
    funding: Handle,
    slot: u32,
    results: crate::benchmark::Results,
) -> Result<(), StatusCode> {
    let mut device = None;
    for grant in manifest.grants().filter(|grant| grant.kind() == Some(ObjectType::Device)) {
        let words = syscall::call(DEVICE_CSS_INFO, grant.handle, [0; 4])?;
        let info = CssDeviceInfo::from_words(words).ok_or(StatusCode::INTERNAL_FAILURE)?;
        if info.set == 0 && info.device_number == 0x0009 {
            device = Some(grant.handle);
            break;
        }
    }
    let console = console::Console::open(device.ok_or(StatusCode::DEVICE_ERROR)?, funding, slot.into())?;
    let report = |label, sample: crate::benchmark::Samples| {
        console.write(format_args!(
            "ROOT TASK {label} MEDIAN {} NS MAX {} NS", sample.median, sample.maximum
        ))
    };
    for (label, sample) in ["MACHINE INFO", "THREAD YIELD"].into_iter().zip(results.dispatch) {
        report(label, sample)?;
    }
    for (label, sample) in ["PORT CALL REPLY", "PORT CALL REPLY RECEIVE"].into_iter().zip(results.ports) {
        report(label, sample)?;
    }
    if let Some(sample) = results.remote {
        report("PORT REMOTE REPLY RECEIVE", sample)?;
    }
    if let Some(samples) = results.art {
        for (label, sample) in ["ART WINDOW", "PRIMARY MAPPING", "PRIMARY MVCOS"]
            .into_iter()
            .zip(samples)
        {
            report(label, sample)?;
        }
    } else {
        console.write(format_args!("ROOT TASK ART UNAVAILABLE"))?;
    }
    console.close()
}

fn check_console(device: Handle, funding: Handle, slot: u32) -> Result<(), StatusCode> {
    const BADGE: u64 = 9;
    // EBCDIC 1047 for "ROOT TASK CSS CONSOLE WRITE".
    const RECORD: &[u8] = &[
        0xd9, 0xd6, 0xd6, 0xe3, 0x40, 0xe3, 0xc1, 0xe2, 0xd2, 0x40, 0xc3, 0xe2, 0xe2, 0x40,
        0xc3, 0xd6, 0xd5, 0xe2, 0xd6, 0xd3, 0xc5, 0x40, 0xe6, 0xd9, 0xc9, 0xe3, 0xc5,
    ];
    let usage = || syscall::call(POOL_USAGE, funding, [0; 4]);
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
    let submit = |operation, address, length| submit(device, operation, address, length);
    let receive = |ticket| receive(port, device, ticket, BADGE);
    let result = |ticket| syscall::call(TRANSFER_QUERY, device, [ticket, 0, 0, 0]);
    let bind = || syscall::call(DEVICE_BIND, device, [port.raw(), BADGE, 0, 0]);
    let fence = || syscall::call(DEVICE_FENCE, device, [0; 4]);

    if submit(CSS_SENSE_ID, 0, 0) != Err(StatusCode::HANDLER_UNAVAILABLE) {
        return Err(StatusCode::INTERNAL_FAILURE);
    }
    bind()?;
    let before = usage()?;
    for timeout in [0, u64::MAX] {
        if syscall::call(DEVICE_SUBMIT_TIMED, device, [CSS_SENSE_ID, 0, 0, timeout])
            != Err(StatusCode::INVALID_ARGUMENT)
        {
            return Err(StatusCode::INTERNAL_FAILURE);
        }
    }
    let [ticket, ..] = syscall::call(DEVICE_SUBMIT, device, [CSS_SENSE_ID, 0, 0, 0])?;
    let [length, first, _] = receive(ticket)??;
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
    if receive(ticket)?? != [RECORD.len() as u64, 0, 0] {
        return Err(StatusCode::INTERNAL_FAILURE);
    }

    let after_write = usage()?;
    fence()?;
    bind()?;
    let ticket = submit(CSS_SENSE_ID, 0, 0)?;
    syscall::call(TRANSFER_CANCEL, device, [ticket, 0, 0, 0])?;
    match receive(ticket)? {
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
    let [ticket, ..] = syscall::call(
        DEVICE_SUBMIT_TIMED,
        delegated,
        [CSS_SENSE_ID, 0, 0, TRANSFER_TIMEOUT_NS],
    )?;
    syscall::call(CAP_REVOKE, device, [0; 4])?;
    if syscall::call(DEVICE_SUBMIT_TIMED, delegated, [CSS_SENSE_ID, 0, 0, TRANSFER_TIMEOUT_NS])
        != Err(StatusCode::INVALID_HANDLE)
    {
        return Err(StatusCode::INTERNAL_FAILURE);
    }
    match receive(ticket)? {
        Ok([length, ..]) if length >= 7 => {}
        Err(StatusCode::ABORTED | StatusCode::CANCELLED) => {}
        _ => return Err(StatusCode::INTERNAL_FAILURE),
    }
    fence()?;
    syscall::call(OBJ_CLOSE, port, [0; 4])?;
    if after_write != before {
        return Err(StatusCode::INTERNAL_FAILURE);
    }
    Ok(())
}
