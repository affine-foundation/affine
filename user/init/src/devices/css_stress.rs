// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

use super::{
    TRANSFER_TIMEOUT_NS,
    console::{Console, now, wait_without_completion},
    eckd, submit,
};
use crate::{NULL, syscall};
use affine_abi::{
    bootstrap::Manifest,
    device::{CSS_SENSE_ID, CssDeviceInfo, EckdRead, EckdReadRecords},
    object::{Handle, Rights},
    status::StatusCode,
    syscall::{
        CAP_DUP, CAP_REVOKE, DEVICE_CSS_INFO, DEVICE_FENCE, DEVICE_RESET, DEVICE_UNMAP_DMA, MACHINE_INFO,
        MACHINE_INFO_RESTART_LIMITS, OBJ_CLOSE, POOL_USAGE, SPACE_MAP, SPACE_QUERY, SPACE_UNMAP,
        TRANSFER_QUERY,
    },
};
use affine_zx::css;

const OUTPUT: u64 = 0x00A0_0000;
const UNMAP_ALIASES: u64 = 0x00C0_0000;
const BLOCK: usize = 4096;
const SAMPLES: usize = 9;
const BATCH: u64 = 64;
const SHORT_TIMEOUT_NS: u64 = 250_000_000;
const LONG_TIMEOUT_NS: u64 = 1_750_000_000;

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
    let info = io.info()?;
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

    console.write(format_args!("ROOT TASK CSS BENCH READY"))?;
    wait_without_completion(io.port, 500_000_000)?;
    let (direct, staged) = benchmark(&io, token)?;
    console.write(format_args!(
        "ROOT TASK CSS BENCH 4096 B 576 OPS EACH DIRECT {direct} NS STAGED {staged} NS"
    ))?;
    let (separate, chained) = benchmark_chaining(&io, token)?;
    console.write(format_args!(
        "ROOT TASK CSS CHAIN BENCH 8192 B 576 PAIRS EACH SEPARATE {separate} NS CHAINED {chained} NS"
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
    let [batch @ 1..=64, _, _] =
        syscall::call(MACHINE_INFO, NULL, [MACHINE_INFO_RESTART_LIMITS, 0, 0, 0])?
    else {
        return Err(StatusCode::INTERNAL_FAILURE);
    };
    let pages = batch + 1;
    for index in 0..pages {
        map(UNMAP_ALIASES + index * page, 0, Rights::READ)?;
    }
    console.write(format_args!(
        "ROOT TASK CSS TIMEOUT READY {:04X} {:02X}", info.subchannel, info.set
    ))?;
    wait_without_completion(io.port, 500_000_000)?;
    let ticket = css::read_3390(disk, block(token, 0, 4), LONG_TIMEOUT_NS)?;
    // The fixture delays ending status by 1.25 s. A Port wait can expire
    // independently and leave the same ticket active for a subsequent wait.
    wait_without_completion(io.port, 600_000_000)?;
    if reset() != Err(StatusCode::BUSY) {
        return Err(StatusCode::INTERNAL_FAILURE);
    }
    if syscall::call(SPACE_UNMAP, space, [UNMAP_ALIASES, pages * page, 0, 0])? != [pages, 0, 0]
        || reset() != Err(StatusCode::BUSY)
        || syscall::call(SPACE_QUERY, space, [UNMAP_ALIASES, 0, 0, 0])
            != Err(StatusCode::INVALID_ADDRESS)
    {
        return Err(StatusCode::INTERNAL_FAILURE);
    }
    io.check_read(ticket, BLOCK as u64)?;
    console.write(format_args!("ROOT TASK CSS UNMAP DURING DMA VERIFIED"))?;
    console.write(format_args!("ROOT TASK CSS LONG TIMEOUT VERIFIED"))?;

    let charged = || syscall::call(POOL_USAGE, funding, [0; 4]).map(|[_, used, _]| used);
    let before = charged()?;
    let started = now()?;
    let ticket = css::read_3390(disk, block(token, 0, 4), SHORT_TIMEOUT_NS)?;

    if reset() != Err(StatusCode::BUSY)
        || eckd::receive(io.port, disk, ticket)? != Err(StatusCode::UNKNOWN_OUTCOME)
        || reset() != Err(StatusCode::NOT_QUIESCENT)
        || syscall::call(DEVICE_FENCE, disk, [0; 4]) != Err(StatusCode::NOT_QUIESCENT)
        || syscall::call(DEVICE_UNMAP_DMA, disk, [token, 0, 0, 0]) != Err(StatusCode::NOT_QUIESCENT)
    {
        return Err(StatusCode::INTERNAL_FAILURE);
    }
    let elapsed = now()?.saturating_sub(started);
    if !(SHORT_TIMEOUT_NS..500_000_000).contains(&elapsed) {
        return Err(StatusCode::INTERNAL_FAILURE);
    }
    console.write(format_args!(
        "ROOT TASK CSS QUARANTINE {} MS",
        elapsed / 1_000_000
    ))?;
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
    console.write(format_args!("ROOT TASK CSS QUARANTINE VERIFIED"))?;

    let retained = charged()?;
    io.reset_when_quiescent()?;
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
    console.write(format_args!("ROOT TASK CSS RESET VERIFIED"))?;
    io.channel_report(&console, extent, region, funding, slot + 4, page)?;
    syscall::call(OBJ_CLOSE, io.port, [0; 4])?;
    console.close()
}

struct Disk {
    device: Handle,
    port: Handle,
}

impl Disk {
    fn info(&self) -> Result<CssDeviceInfo, StatusCode> {
        CssDeviceInfo::from_words(syscall::call(DEVICE_CSS_INFO, self.device, [0; 4])?)
            .ok_or(StatusCode::INTERNAL_FAILURE)
    }

    fn reset_when_quiescent(&self) -> Result<(), StatusCode> {
        let deadline = now()? + 1_000_000_000;
        loop {
            match syscall::call(DEVICE_RESET, self.device, [0; 4]) {
                Ok([0, 0, 0]) => return Ok(()),
                Err(StatusCode::NOT_QUIESCENT) if now()? < deadline => {
                    wait_without_completion(self.port, 10_000_000)?;
                }
                Err(error) => return Err(error),
                Ok(_) => return Err(StatusCode::INTERNAL_FAILURE),
            }
        }
    }

    fn channel_report(
        &self,
        console: &Console,
        extent: Handle,
        region: Handle,
        funding: Handle,
        slot: u64,
        page: u64,
    ) -> Result<(), StatusCode> {
        let disk = self.device;
        let info = self.info()?;
        eckd::attach_disk(disk, self.port)?;
        let binding = self.bind(region, page)?;
        console.write(format_args!(
            "ROOT TASK CSS CRW READY {:04X} {:02X}", info.subchannel, info.set
        ))?;
        wait_without_completion(self.port, 500_000_000)?;
        let ticket = css::read_3390(disk, block(binding, 0, 4), LONG_TIMEOUT_NS)?;
        if eckd::receive(self.port, disk, ticket)? != Err(StatusCode::UNKNOWN_OUTCOME) {
            return Err(StatusCode::INTERNAL_FAILURE);
        }
        let pinned = || -> Result<(), StatusCode> {
            if eckd::split_region(region, page, slot, funding) != Err(StatusCode::BUSY)
                || syscall::call(DEVICE_FENCE, disk, [0; 4]) != Err(StatusCode::NOT_QUIESCENT)
            {
                return Err(StatusCode::INTERNAL_FAILURE);
            }
            Ok(())
        };
        pinned()?;
        console.write(format_args!("ROOT TASK CSS CRW PEER IO VERIFIED"))?;
        wait_without_completion(self.port, 1_500_000_000)?;
        pinned()?;
        console.write(format_args!("ROOT TASK CSS CRW PIN VERIFIED"))?;
        self.reset_when_quiescent()?;
        let upper = eckd::split_region(region, page, slot, funding)?;
        eckd::merge_regions(region, upper)?;
        eckd::attach_disk(disk, self.port)?;
        let binding = self.bind(region, page)?;
        self.check_read(self.read(binding, 0)?, BLOCK as u64)?;
        syscall::call(DEVICE_FENCE, disk, [0; 4])?;
        eckd::merge_regions(extent, region)?;
        console.write(format_args!("ROOT TASK CSS CRW RESET VERIFIED"))
    }

    fn bind(&self, region: Handle, length: u64) -> Result<u64, StatusCode> {
        css::map_from_device(self.device, region, 0, length)
    }

    fn read(&self, binding: u64, offset: u64) -> Result<u64, StatusCode> {
        css::read_3390(self.device, block(binding, offset, 4), TRANSFER_TIMEOUT_NS)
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
        css::read_3390_records(io.device, unaligned, TRANSFER_TIMEOUT_NS)?,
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
            io.check_read(
                css::read_3390_records(io.device, batch, TRANSFER_TIMEOUT_NS)?,
                2 * BLOCK as u64,
            )
        } else {
            io.check_read(
                css::read_3390(io.device, first, TRANSFER_TIMEOUT_NS)?,
                BLOCK as u64,
            )?;
            io.check_read(
                css::read_3390(io.device, second, TRANSFER_TIMEOUT_NS)?,
                BLOCK as u64,
            )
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
