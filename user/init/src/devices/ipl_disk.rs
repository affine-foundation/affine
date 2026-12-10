// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

use super::{TRANSFER_TIMEOUT_NS, eckd};
use affine_uf::{
    bootstrap::{IplDevice, Manifest, SIGNED_ROOT_MAGIC},
    css,
    device::{CssDeviceInfo, EckdExtent, EckdRead, EckdReadRecords},
    object::{Handle, Rights},
    status::StatusCode,
    syscall::{self, DEVICE_CSS_INFO, DEVICE_FENCE, OBJ_CLOSE, SPACE_MAP, SPACE_UNMAP},
};

const ADDRESS: u64 = 0x00A0_0000;
const BLOCK: u16 = 4096;
const DSCB_BYTES: u16 = 44 + 96;
const PARAMETER_KEY: &[u8] = &[
    0xc5, 0xe3, 0xc3, 0x4b, 0xe9, 0xe7, 0xc6, 0x4b, 0xd7, 0xc1, 0xd9, 0xd4,
];
const ROOT_KEY: &[u8] = &[0xe9, 0xe7, 0xc6, 0x4b, 0xc9, 0xd5, 0xc9, 0xe3];

pub(super) fn check(
    manifest: &Manifest<'_>,
    inventory: Handle,
    funding: Handle,
    space: Handle,
    page: u64,
    fixture_id: u32,
) -> Result<(), StatusCode> {
    let IplDevice::Css {
        device_type: 0x3390,
        device,
    } = manifest.ipl_device()
    else {
        return Err(StatusCode::INTERNAL_FAILURE);
    };
    if device.device_number != 0x0100 || device.id() <= fixture_id {
        return Err(StatusCode::INTERNAL_FAILURE);
    }
    let slot = u64::from(manifest.header.first_vacant);
    let disk = css::acquire(inventory, funding, slot + 2, device)?;
    let observed = CssDeviceInfo::from_words(syscall::call(DEVICE_CSS_INFO, disk, [0; 4])?)
        .ok_or(StatusCode::INTERNAL_FAILURE)?;
    if observed.id() != device.id() || observed.device_number != device.device_number {
        return Err(StatusCode::INTERNAL_FAILURE);
    }

    let (extent, region) = eckd::prepare_region(manifest, funding, page, 2, slot)?;
    let port = eckd::bind_disk(disk, funding, slot + 1)?;
    let binding = css::map_from_device(disk, region, 0, page)?;
    syscall::call(
        SPACE_MAP,
        space,
        [ADDRESS, region.raw(), 0, u64::from(Rights::READ.bits())],
    )?;

    let data = |cylinder, head, record, count| EckdRead {
        binding,
        offset: 0,
        cylinder,
        head,
        record,
        count,
    };
    let read = |request| {
        eckd::receive(
            port,
            disk,
            css::read_3390(disk, request, TRANSFER_TIMEOUT_NS)?,
        )
    };
    let keyed = |request| {
        eckd::receive(
            port,
            disk,
            css::read_3390_key_data(disk, request, TRANSFER_TIMEOUT_NS)?,
        )?
    };
    expect_count(read(data(0, 0, 3, 80))??, 80)?;
    if snapshot::<10>(0) != [0xe5, 0xd6, 0xd3, 0xf1, 0xe9, 0xe7, 0xc6, 0xf0, 0xf0, 0x40] {
        return Err(StatusCode::INTERNAL_FAILURE);
    }
    let [c_hi, c_lo, h_hi, head, first] = snapshot::<5>(11);
    if h_hi != 0 || head >= 15 || first == 0 {
        return Err(StatusCode::INTERNAL_FAILURE);
    }
    let cylinder = u16::from_be_bytes([c_hi, c_lo]);

    // The test packager writes the VTOC headers and four dataset descriptors
    // on one track. Read the bounded fixture record range through the SDK.
    let mut parameter = None;
    let mut root = None;
    for record in first..first.checked_add(6).ok_or(StatusCode::INTERNAL_FAILURE)? {
        expect_count(keyed(data(cylinder, head, record, DSCB_BYTES))?, DSCB_BYTES)?;
        let dscb = snapshot::<{ DSCB_BYTES as usize }>(0);
        if dscb[44] != 0xf1 {
            continue;
        }
        let [c_hi, c_lo, 0, dataset_head] = dscb[0x6b..0x6f] else {
            return Err(StatusCode::INTERNAL_FAILURE);
        };
        let location = (u16::from_be_bytes([c_hi, c_lo]), dataset_head);
        let key = &dscb[..44];
        for (prefix, output) in [(PARAMETER_KEY, &mut parameter), (ROOT_KEY, &mut root)] {
            if key.starts_with(prefix) && key[prefix.len()..].iter().all(|&b| b == 0x40) {
                *output = Some(location);
            }
        }
    }
    let (root_cyl, root_head) = root.ok_or(StatusCode::INTERNAL_FAILURE)?;
    expect_count(read(data(root_cyl, root_head, 1, BLOCK))??, BLOCK)?;
    if snapshot::<8>(0) != *SIGNED_ROOT_MAGIC || snapshot::<4>(72) != *b"\x7fELF" {
        return Err(StatusCode::INTERNAL_FAILURE);
    }

    let (parm_cyl, parm_head) = parameter.ok_or(StatusCode::INTERNAL_FAILURE)?;
    let [length, 0, 0] = read(data(parm_cyl, parm_head, 1, BLOCK))?? else {
        return Err(StatusCode::INTERNAL_FAILURE);
    };
    const MODULE: &[u8] = b" sysmodule=ZXF.INIT\n";
    if !(MODULE.len() as u64..u64::from(BLOCK)).contains(&length)
        || snapshot::<{ MODULE.len() }>(length as usize - MODULE.len()) != *MODULE
    {
        return Err(StatusCode::INTERNAL_FAILURE);
    }
    expect_count(read(data(parm_cyl, parm_head, 2, BLOCK))??, 0)?;
    if snapshot::<{ MODULE.len() }>(length as usize - MODULE.len()) != *MODULE
        || read(data(parm_cyl, parm_head, 255, BLOCK))? != Err(StatusCode::DEVICE_ERROR)
    {
        return Err(StatusCode::INTERNAL_FAILURE);
    }
    let batch = css::read_3390_records(
        disk,
        EckdReadRecords {
            read: data(parm_cyl, parm_head, 1, BLOCK),
            records: 1,
        },
        TRANSFER_TIMEOUT_NS,
    )?;
    if eckd::receive(port, disk, batch)? != Err(StatusCode::DEVICE_ERROR) {
        return Err(StatusCode::INTERNAL_FAILURE);
    }

    let scope = EckdExtent::new(u32::from(parm_cyl) * 15 + u32::from(parm_head), 1)
        .ok_or(StatusCode::INTERNAL_FAILURE)?;
    let derived = css::derive_extent(disk, (slot + 3) as u32, Rights::WRITE, scope)?;
    if css::read_3390_key_data(derived, data(0, 0, 3, 84), TRANSFER_TIMEOUT_NS)
        != Err(StatusCode::MISSING_RIGHT)
    {
        return Err(StatusCode::INTERNAL_FAILURE);
    }

    syscall::call(OBJ_CLOSE, derived, [0; 4])?;
    syscall::call(DEVICE_FENCE, disk, [0; 4])?;
    syscall::call(SPACE_UNMAP, space, [ADDRESS, page, 0, 0])?;
    syscall::call(OBJ_CLOSE, port, [0; 4])?;
    syscall::call(OBJ_CLOSE, disk, [0; 4])?;
    eckd::merge_regions(extent, region)
}

fn snapshot<const N: usize>(offset: usize) -> [u8; N] {
    core::array::from_fn(|index| unsafe {
        ((ADDRESS as usize + offset + index) as *const u8).read_volatile()
    })
}

fn expect_count(result: [u64; 3], count: u16) -> Result<(), StatusCode> {
    if result == [u64::from(count), 0, 0] {
        Ok(())
    } else {
        Err(StatusCode::INTERNAL_FAILURE)
    }
}
