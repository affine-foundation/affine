// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

use super::{
    console::{Console, now, wait_without_completion},
    eckd, submit,
};
use crate::syscall;
use affine_abi::{
    bootstrap::Manifest,
    device::{CSS_SENSE_ID, EckdRead, EckdReadRecords},
    object::{Handle, Rights},
    status::StatusCode,
    syscall::{
        CAP_DUP, CAP_REVOKE, DEVICE_FENCE, DEVICE_RESET, DEVICE_UNMAP_DMA, OBJ_CLOSE, POOL_USAGE,
        SPACE_MAP, SPACE_UNMAP, TRANSFER_QUERY,
    },
};
use affine_zx::css;

const OUTPUT: u64 = 0x00A0_0000;
const BLOCK: usize = 4096;
const SAMPLES: usize = 9;
const BATCH: u64 = 64;

pub(super) fn run(
    disk: Handle,
    console: Handle,
    manifest: &Manifest<'_>,
    funding: Handle,
    space: Handle,
    page: u64,
) -> Result<(), StatusCode> {
    if page != BLOCK as u64 {
        return Err(StatusCode::UNSUPPORTED);
    }
    let slot = u64::from(manifest.header.first_vacant);
    let (extent, region) = eckd::prepare_region(manifest, funding, page, 3, slot)?;
    let io = Disk {
        device: disk,
        port: eckd::bind_disk(disk, funding, slot + 1)?,
    };
    let console = Console::open(console, funding, slot + 2)?;
    let token = io.bind(region, 3 * page)?;
    let map = |address, offset, rights: Rights| {
        syscall::call(
            SPACE_MAP,
            space,
            [address, region.raw(), offset, u64::from(rights.bits())],
        )
    };
    map(OUTPUT, 0, Rights::READ | Rights::WRITE)?;
    map(OUTPUT + page, page, Rights::READ | Rights::WRITE)?;
    map(OUTPUT + 2 * page, 2 * page, Rights::READ | Rights::WRITE)?;

    console.write(format_args!("ZXF.INIT CSS BENCH READY"))?;
    wait_without_completion(io.port, 500_000_000)?;
    let (direct, staged) = benchmark(&io, token)?;
    console.write(format_args!(
        "ZXF.INIT CSS BENCH 4096 B 576 OPS EACH DIRECT {direct} NS STAGED {staged} NS"
    ))?;
    let (separate, chained) = benchmark_chaining(&io, token)?;
    console.write(format_args!(
        "ZXF.INIT CSS CHAIN BENCH 8192 B 576 PAIRS EACH SEPARATE {separate} NS CHAINED {chained} NS"
    ))?;
    syscall::call(DEVICE_UNMAP_DMA, disk, [token, 0, 0, 0])?;

    let reset = || syscall::call(DEVICE_RESET, disk, [0; 4]);
    let [query_only, ..] = syscall::call(
        CAP_DUP,
        disk,
        [slot + 3, u64::from(Rights::QUERY.bits()), 0, 0],
    )?;
    let query_only = Handle::from_raw(query_only);
    if syscall::call(DEVICE_RESET, query_only, [0; 4]) != Err(StatusCode::MISSING_RIGHT)
        || syscall::call(DEVICE_RESET, disk, [1, 0, 0, 0]) != Err(StatusCode::INVALID_ARGUMENT)
    {
        return Err(StatusCode::INTERNAL_FAILURE);
    }
    syscall::call(OBJ_CLOSE, query_only, [0; 4])?;
    let [derived, ..] = syscall::call(
        CAP_DUP,
        region,
        [slot + 3, u64::from(Rights::WRITE.bits()), 0, 0],
    )?;
    let token = io.bind(Handle::from_raw(derived), 2 * page)?;
    console.write(format_args!("ZXF.INIT CSS TIMEOUT READY"))?;
    wait_without_completion(io.port, 500_000_000)?;
    let charged = || syscall::call(POOL_USAGE, funding, [0; 4]).map(|[_, used, _]| used);
    let before = charged()?;
    let ticket = io.read(token, 0)?;

    if reset() != Err(StatusCode::BUSY)
        || eckd::receive(io.port, disk, ticket)? != Err(StatusCode::UNKNOWN_OUTCOME)
        || reset() != Err(StatusCode::NOT_QUIESCENT)
        || syscall::call(DEVICE_FENCE, disk, [0; 4]) != Err(StatusCode::NOT_QUIESCENT)
        || syscall::call(DEVICE_UNMAP_DMA, disk, [token, 0, 0, 0]) != Err(StatusCode::NOT_QUIESCENT)
    {
        return Err(StatusCode::INTERNAL_FAILURE);
    }
    let after = charged()?;
    if after != before + page {
        return Err(StatusCode::INTERNAL_FAILURE);
    }
    syscall::call(CAP_REVOKE, region, [0; 4])?;
    syscall::call(SPACE_UNMAP, space, [OUTPUT, 3 * page, 0, 0])?;
    let still_pinned = || -> Result<(), StatusCode> {
        if eckd::split_region(region, page, slot + 3, funding) != Err(StatusCode::BUSY)
            || eckd::merge_regions(extent, region) != Err(StatusCode::BUSY)
            || map(OUTPUT, 0, Rights::READ | Rights::EXEC) != Err(StatusCode::BUSY)
            || syscall::call(DEVICE_FENCE, disk, [0; 4]) != Err(StatusCode::NOT_QUIESCENT)
            || syscall::call(TRANSFER_QUERY, disk, [ticket, 0, 0, 0])
                != Err(StatusCode::INVALID_HANDLE)
        {
            return Err(StatusCode::INTERNAL_FAILURE);
        }
        Ok(())
    };
    still_pinned()?;
    // The original ending interrupt arrives here. Quarantine must persist
    // across it and the Port must receive exactly one terminal notification.
    wait_without_completion(io.port, 1_500_000_000)?;
    still_pinned()?;
    console.write(format_args!("ZXF.INIT CSS QUARANTINE VERIFIED"))?;

    let retained = charged()?;
    let deadline = now()? + 1_000_000_000;
    loop {
        match reset() {
            Ok([0, 0, 0]) => break,
            Err(StatusCode::NOT_QUIESCENT) if now()? < deadline => {
                wait_without_completion(io.port, 10_000_000)?;
            }
            Err(error) => return Err(error),
            Ok(_) => return Err(StatusCode::INTERNAL_FAILURE),
        }
    }
    if charged()? + page > retained
        || syscall::call(DEVICE_UNMAP_DMA, disk, [token, 0, 0, 0])
            != Err(StatusCode::INVALID_HANDLE)
        || submit(disk, CSS_SENSE_ID, 0, 0) != Err(StatusCode::HANDLER_UNAVAILABLE)
        || syscall::call(TRANSFER_QUERY, disk, [ticket, 0, 0, 0]) != Err(StatusCode::INVALID_HANDLE)
    {
        return Err(StatusCode::INTERNAL_FAILURE);
    }
    let upper = eckd::split_region(region, page, slot + 4, funding)?;
    eckd::merge_regions(region, upper)?;
    map(OUTPUT, 0, Rights::READ | Rights::EXEC)?;
    syscall::call(SPACE_UNMAP, space, [OUTPUT, 0, 0, 0])?;

    eckd::attach_disk(disk, io.port)?;
    let replacement = io.bind(region, page)?;
    if io.read(token, 0) != Err(StatusCode::INVALID_HANDLE) {
        return Err(StatusCode::INTERNAL_FAILURE);
    }
    let ticket = io.read(replacement, 0)?;
    if eckd::receive(io.port, disk, ticket)?? != [BLOCK as u64, 0, 0] {
        return Err(StatusCode::INTERNAL_FAILURE);
    }
    syscall::call(DEVICE_FENCE, disk, [0; 4])?;
    eckd::merge_regions(extent, region)?;
    console.write(format_args!("ZXF.INIT CSS RESET VERIFIED"))?;
    syscall::call(OBJ_CLOSE, io.port, [0; 4])?;
    console.close()
}

struct Disk {
    device: Handle,
    port: Handle,
}

impl Disk {
    fn bind(&self, region: Handle, length: u64) -> Result<u64, StatusCode> {
        css::map_from_device(self.device, region, 0, length)
    }

    fn read(&self, binding: u64, offset: u64) -> Result<u64, StatusCode> {
        css::read_3390(self.device, block(binding, offset, 4))
    }

    fn check_read(&self, ticket: u64, length: u64) -> Result<(), StatusCode> {
        if eckd::receive(self.port, self.device, ticket)?? == [length, 0, 0] {
            Ok(())
        } else {
            Err(StatusCode::INTERNAL_FAILURE)
        }
    }
}

fn block(binding: u64, offset: u64, record: u8) -> EckdRead {
    EckdRead {
        binding,
        offset,
        cylinder: 0,
        head: 0,
        record,
        count: BLOCK as u16,
    }
}

fn benchmark_chaining(io: &Disk, token: u64) -> Result<(u64, u64), StatusCode> {
    let output = OUTPUT as *mut u8;
    let first = block(token, 0, 4);
    let second = block(token, BLOCK as u64, 5);
    // Both lists cross a page boundary and reference the shared middle page.
    let unaligned = EckdReadRecords {
        read: block(token, 1, 4),
        records: 2,
    };
    unsafe { output.write_bytes(0xA5, 2 * BLOCK + 2) };
    io.check_read(
        css::read_3390_records(io.device, unaligned)?,
        2 * BLOCK as u64,
    )?;
    if (1..=2 * BLOCK).any(|index| unsafe { output.add(index).read_volatile() } != 0)
        || unsafe {
            output.read_volatile() != 0xA5 || output.add(2 * BLOCK + 1).read_volatile() != 0xA5
        }
    {
        return Err(StatusCode::INTERNAL_FAILURE);
    }
    let read = |chained| {
        if chained {
            let batch = EckdReadRecords {
                read: first,
                records: 2,
            };
            io.check_read(css::read_3390_records(io.device, batch)?, 2 * BLOCK as u64)
        } else {
            io.check_read(css::read_3390(io.device, first)?, BLOCK as u64)?;
            io.check_read(css::read_3390(io.device, second)?, BLOCK as u64)
        }
    };
    for chained in [false, true] {
        unsafe { output.write_bytes(0xA5, 2 * BLOCK) };
        read(chained)?;
        if (0..2 * BLOCK).any(|index| unsafe { output.add(index).read_volatile() } != 0) {
            return Err(StatusCode::INTERNAL_FAILURE);
        }
    }
    sample_pair(read)
}

fn benchmark(io: &Disk, token: u64) -> Result<(u64, u64), StatusCode> {
    let output = OUTPUT as *mut u8;
    let scratch = (OUTPUT + BLOCK as u64) as *mut u8;
    let read = |staged: bool| {
        let offset = if staged { BLOCK as u64 } else { 0 };
        let ticket = io.read(token, offset)?;
        io.check_read(ticket, BLOCK as u64)?;
        if staged {
            unsafe { scratch.copy_to_nonoverlapping(output, BLOCK) };
        }
        Ok(())
    };
    for staged in [false, true] {
        unsafe {
            output.write_bytes(0xA5, BLOCK);
            scratch.write_bytes(0xA5, BLOCK);
        }
        read(staged)?;
        if (0..BLOCK).any(|i| unsafe { output.add(i).read_volatile() } != 0) {
            return Err(StatusCode::INTERNAL_FAILURE);
        }
    }
    sample_pair(read)
}

fn sample_pair(read: impl Fn(bool) -> Result<(), StatusCode>) -> Result<(u64, u64), StatusCode> {
    let batch = |second| {
        let start = now()?;
        for _ in 0..BATCH {
            read(second)?;
        }
        Ok::<_, StatusCode>((now()? - start) / BATCH)
    };
    let mut first = [0; SAMPLES];
    let mut second = [0; SAMPLES];
    for i in 0..SAMPLES {
        if i % 2 == 0 {
            first[i] = batch(false)?;
            second[i] = batch(true)?;
        } else {
            second[i] = batch(true)?;
            first[i] = batch(false)?;
        }
    }
    first.sort_unstable();
    second.sort_unstable();
    Ok((first[SAMPLES / 2], second[SAMPLES / 2]))
}
