// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

use super::{receive as receive_result, submit};
use crate::{
    syscall,
    workload::{DASD_LABEL, DASD_OWNER, DASD_RECORD_BYTES},
};
use affine_abi::{
    bootstrap::Manifest,
    device::{CSS_ECKD_READ, DMA_FROM_DEVICE, EckdRead},
    object::{Handle, ObjectType, Rights},
    status::StatusCode,
    syscall::{
        CAP_DUP, CAP_REVOKE, DEVICE_FENCE, DEVICE_MAP_DMA, DEVICE_UNMAP_DMA, OBJ_CLOSE, OBJ_CREATE,
        REGION_INFO, REGION_MERGE, REGION_SPLIT, REGION_ZERO, SPACE_MAP, SPACE_PROTECT,
        SPACE_UNMAP, TRANSFER_CANCEL,
    },
};

const RECORD_BYTES: u16 = DASD_RECORD_BYTES;
const BADGE: u64 = 0x0110;
const ADDRESS: u64 = 0x00A0_0000;

pub(super) fn check(
    disk: Handle,
    manifest: &Manifest<'_>,
    funding: Handle,
    space: Handle,
    page: u64,
) -> Result<(), StatusCode> {
    let slot = u64::from(manifest.header.first_vacant);
    let (extent, region) = prepare_region(manifest, funding, page, 2, slot)?;
    let port = bind_disk(disk, funding, slot + 1)?;
    let submit = |command, address, length| submit(disk, command, address, length);
    let receive = |ticket| receive(port, disk, ticket);
    let offset = page - u64::from(RECORD_BYTES / 2);
    let map_dma = |owner: Handle, offset, length| {
        syscall::call(
            DEVICE_MAP_DMA,
            disk,
            [owner.raw(), offset, length, DMA_FROM_DEVICE],
        )
        .map(|[token, ..]| token)
    };
    let unmap_dma = |token| syscall::call(DEVICE_UNMAP_DMA, disk, [token, 0, 0, 0]);
    let map_page = |address, offset, rights: Rights| {
        syscall::call(
            SPACE_MAP,
            space,
            [address, region.raw(), offset, u64::from(rights.bits())],
        )
    };
    let read_exec = Rights::READ | Rights::EXEC;
    map_page(ADDRESS, 0, read_exec)?;
    if map_dma(region, offset, u64::from(RECORD_BYTES)) != Err(StatusCode::BUSY) {
        return Err(StatusCode::INTERNAL_FAILURE);
    }
    syscall::call(SPACE_UNMAP, space, [ADDRESS, 0, 0, 0])?;
    if map_dma(region, 2 * page - 1, 2) != Err(StatusCode::INVALID_ADDRESS) {
        return Err(StatusCode::INTERNAL_FAILURE);
    }

    let token = map_dma(region, offset, u64::from(RECORD_BYTES))?;
    if split_region(region, page, slot + 2, funding) != Err(StatusCode::BUSY)
        || map_page(ADDRESS, 0, read_exec) != Err(StatusCode::BUSY)
    {
        return Err(StatusCode::INTERNAL_FAILURE);
    }
    map_page(ADDRESS, 0, Rights::READ)?;
    map_page(ADDRESS + page, page, Rights::READ)?;
    if syscall::call(
        SPACE_PROTECT,
        space,
        [ADDRESS, region.raw(), u64::from(read_exec.bits()), 0],
    ) != Err(StatusCode::BUSY)
    {
        return Err(StatusCode::INTERNAL_FAILURE);
    }

    let read = |binding, offset| {
        let descriptor = EckdRead {
            binding,
            offset,
            cylinder: 0,
            head: 0,
            record: 3,
            count: RECORD_BYTES,
        }
        .encode();
        submit(
            CSS_ECKD_READ,
            descriptor.as_ptr() as u64,
            descriptor.len() as u64,
        )
    };
    if read(token, 1) != Err(StatusCode::INVALID_ADDRESS) {
        return Err(StatusCode::INTERNAL_FAILURE);
    }
    let ticket = read(token, 0)?;
    if receive(ticket)?? != [u64::from(RECORD_BYTES), 0, 0] {
        return Err(StatusCode::INTERNAL_FAILURE);
    }
    let dst = (ADDRESS + offset) as *const u8;
    for (start, expected) in [(0, DASD_LABEL.as_slice()), (40, DASD_OWNER.as_slice())] {
        for (index, byte) in expected.iter().copied().enumerate() {
            if unsafe { dst.add(start + index).read_volatile() } != byte {
                return Err(StatusCode::INTERNAL_FAILURE);
            }
        }
    }
    if unsafe { dst.sub(1).read_volatile() | dst.add(usize::from(RECORD_BYTES)).read_volatile() }
        != 0
    {
        return Err(StatusCode::INTERNAL_FAILURE);
    }
    unmap_dma(token)?;
    if read(token, 0) != Err(StatusCode::INVALID_HANDLE) {
        return Err(StatusCode::INTERNAL_FAILURE);
    }

    let token = map_dma(region, offset, u64::from(RECORD_BYTES))?;
    let ticket = read(token, 0)?;
    syscall::call(TRANSFER_CANCEL, disk, [ticket, 0, 0, 0])?;
    verify_cancel(receive(ticket)?)?;
    unmap_dma(token)?;

    let [derived, ..] = syscall::call(
        CAP_DUP,
        region,
        [slot + 2, u64::from(Rights::WRITE.bits()), 0, 0],
    )?;
    let token = map_dma(Handle::from_raw(derived), offset, u64::from(RECORD_BYTES))?;
    let ticket = read(token, 0)?;
    syscall::call(CAP_REVOKE, region, [0; 4])?;
    verify_cancel(receive(ticket)?)?;
    if read(token, 0) != Err(StatusCode::INVALID_HANDLE) {
        return Err(StatusCode::INTERNAL_FAILURE);
    }
    let token = map_dma(region, offset, u64::from(RECORD_BYTES))?;
    let ticket = read(token, 0)?;
    let fence = || syscall::call(DEVICE_FENCE, disk, [0; 4]);
    match fence() {
        Ok(_) => {}
        Err(StatusCode::NOT_QUIESCENT) => {
            verify_cancel(receive(ticket)?)?;
            fence()?;
        }
        Err(error) => return Err(error),
    }
    if unmap_dma(token) != Err(StatusCode::INVALID_HANDLE) {
        return Err(StatusCode::INTERNAL_FAILURE);
    }
    syscall::call(
        SPACE_PROTECT,
        space,
        [ADDRESS, region.raw(), u64::from(read_exec.bits()), 0],
    )?;
    syscall::call(SPACE_UNMAP, space, [ADDRESS, 2 * page, 0, 0])?;
    syscall::call(OBJ_CLOSE, port, [0; 4])?;
    merge_regions(extent, region)?;
    Ok(())
}

pub(super) fn prepare_region(
    manifest: &Manifest<'_>,
    funding: Handle,
    page: u64,
    pages: u64,
    slot: u64,
) -> Result<(Handle, Handle), StatusCode> {
    let bytes = pages * page;
    let mut candidate = None;
    for grant in manifest
        .grants()
        .filter(|grant| grant.kind() == Some(ObjectType::Region))
    {
        let [length, ..] = syscall::call(REGION_INFO, grant.handle, [0; 4])?;
        if length > bytes {
            candidate = Some((grant.handle, length));
        }
    }
    let (extent, length) = candidate.ok_or(StatusCode::OUT_OF_FRAMES)?;

    // The manifests list extents in ascending absolute address order.
    let region = split_region(extent, length - bytes, slot, funding)?;
    let mut next = split_region(region, page, slot + 1, funding)?;
    syscall::call(REGION_ZERO, region, [0; 4])?;
    for index in 2..pages {
        let tail = split_region(next, page, slot + index, funding)?;
        syscall::call(REGION_ZERO, next, [0; 4])?;
        merge_regions(region, next)?;
        next = tail;
    }
    syscall::call(REGION_ZERO, next, [0; 4])?;
    merge_regions(region, next)?;

    Ok((extent, region))
}

pub(super) fn split_region(
    source: Handle,
    offset: u64,
    slot: u64,
    funding: Handle,
) -> Result<Handle, StatusCode> {
    syscall::call(REGION_SPLIT, source, [offset, slot, funding.raw(), 0])
        .map(|[handle, ..]| Handle::from_raw(handle))
}

pub(super) fn merge_regions(lower: Handle, upper: Handle) -> Result<(), StatusCode> {
    syscall::call(REGION_MERGE, lower, [upper.raw(), 0, 0, 0]).map(|_| ())
}

pub(super) fn bind_disk(disk: Handle, funding: Handle, slot: u64) -> Result<Handle, StatusCode> {
    let [port, ..] = syscall::call(
        OBJ_CREATE,
        funding,
        [
            ObjectType::Port as u64,
            slot,
            u64::from(Rights::READ.bits()),
            0,
        ],
    )?;
    let port = Handle::from_raw(port);
    attach_disk(disk, port)?;
    Ok(port)
}

pub(super) fn attach_disk(disk: Handle, port: Handle) -> Result<(), StatusCode> {
    affine_zx::css::bind_3390(
        disk,
        port,
        BADGE,
        super::TRANSFER_TIMEOUT_NS,
        super::console::now()?.saturating_add(super::COMPLETION_WAIT_NS),
    )
}

pub(super) fn receive(
    port: Handle,
    disk: Handle,
    ticket: u64,
) -> Result<Result<[u64; 3], StatusCode>, StatusCode> {
    receive_result(port, disk, ticket, BADGE)
}

fn verify_cancel(result: Result<[u64; 3], StatusCode>) -> Result<(), StatusCode> {
    match result {
        Ok([count, 0, 0]) if count == u64::from(RECORD_BYTES) => Ok(()),
        Err(StatusCode::CANCELLED) => Ok(()),
        Err(error) => Err(error),
        _ => Err(StatusCode::INTERNAL_FAILURE),
    }
}
