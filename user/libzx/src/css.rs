// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

use crate::syscall;
use affine_abi::{
    device::{
        CSS_ECKD_READ, CSS_ECKD_READ_RECORDS, CSS_SENSE_ID, DEVICE_COMPLETE, DMA_FROM_DEVICE,
        EckdExtent, EckdRead, EckdReadRecords,
    },
    object::{Handle, Rights},
    status::StatusCode,
    syscall::{
        DEVICE_BIND, DEVICE_DERIVE_EXTENT, DEVICE_MAP_DMA, DEVICE_SUBMIT_TIMED, PORT_RECV,
        SIGNAL_LABEL, TRANSFER_QUERY,
    },
};

pub fn submit(
    device: Handle,
    command: u64,
    address: u64,
    length: u64,
    timeout_ns: u64,
) -> Result<u64, StatusCode> {
    syscall::call(
        DEVICE_SUBMIT_TIMED,
        device,
        [command, address, length, timeout_ns],
    )
    .map(|[ticket, ..]| ticket)
}

pub fn receive(
    port: Handle,
    device: Handle,
    ticket: u64,
    badge: u64,
    wait_until_ns: u64,
) -> Result<Result<[u64; 3], StatusCode>, StatusCode> {
    let signal = syscall::call_registers(PORT_RECV, port.raw(), [0, 0, 0, wait_until_ns])?;
    if signal != [SIGNAL_LABEL, badge, DEVICE_COMPLETE, 0] {
        return Err(StatusCode::INTERNAL_FAILURE);
    }
    Ok(syscall::call(TRANSFER_QUERY, device, [ticket, 0, 0, 0]))
}

pub fn bind_3390(
    device: Handle,
    completion: Handle,
    badge: u64,
    timeout_ns: u64,
    wait_until_ns: u64,
) -> Result<(), StatusCode> {
    syscall::call(DEVICE_BIND, device, [completion.raw(), badge, 0, 0])?;
    let ticket = submit(device, CSS_SENSE_ID, 0, 0, timeout_ns)?;
    let [length, first, _] = receive(completion, device, ticket, badge, wait_until_ns)??;
    if length < 7 || first.to_be_bytes()[4..6] != [0x33, 0x90] {
        return Err(StatusCode::UNSUPPORTED);
    }
    Ok(())
}

pub fn map_from_device(
    device: Handle,
    region: Handle,
    offset: u64,
    length: u64,
) -> Result<u64, StatusCode> {
    syscall::call(
        DEVICE_MAP_DMA,
        device,
        [region.raw(), offset, length, DMA_FROM_DEVICE],
    )
    .map(|[token, ..]| token)
}

pub fn read_3390(device: Handle, read: EckdRead, timeout_ns: u64) -> Result<u64, StatusCode> {
    let bytes = read.encode();
    submit(
        device,
        CSS_ECKD_READ,
        bytes.as_ptr().addr() as u64,
        bytes.len() as u64,
        timeout_ns,
    )
}

pub fn read_3390_records(
    device: Handle,
    read: EckdReadRecords,
    timeout_ns: u64,
) -> Result<u64, StatusCode> {
    let bytes = read.encode();
    submit(
        device,
        CSS_ECKD_READ_RECORDS,
        bytes.as_ptr().addr() as u64,
        bytes.len() as u64,
        timeout_ns,
    )
}

pub fn derive_extent(
    device: Handle,
    slot: u32,
    rights: Rights,
    extent: EckdExtent,
) -> Result<Handle, StatusCode> {
    syscall::call(
        DEVICE_DERIVE_EXTENT,
        device,
        [
            u64::from(slot),
            u64::from(rights.bits()),
            u64::from(extent.first()),
            u64::from(extent.tracks()),
        ],
    )
    .map(|[handle, ..]| Handle::from_raw(handle))
}
