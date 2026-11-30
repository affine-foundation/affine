// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

use crate::{
    syscall,
    workload::{DASD_LABEL, DASD_OWNER, DASD_READ, DASD_RECORD_BYTES},
};
use affine_abi::{
    object::Handle,
    status::StatusCode,
    syscall::{DEVICE_CSS_INFO, PORT_CALL, PORT_RECV, TIME_NOW},
};
use affine_zx::dasd::{Read, ReadRecords};

pub(super) fn read(mode: u64, port: Handle, buffer: u64, device: u64) -> Result<(), StatusCode> {
    let [now, ..] = syscall::call(TIME_NOW, Handle::from_raw(0), [0; 4])?;
    let deadline = now + 2_000_000_000;
    if syscall::call(DEVICE_CSS_INFO, Handle::from_raw(device), [0; 4])
        != Err(StatusCode::INVALID_HANDLE)
        || syscall::call(PORT_RECV, port, [0; 4]) != Err(StatusCode::MISSING_RIGHT)
    {
        return Err(StatusCode::INTERNAL_FAILURE);
    }
    if mode == DASD_READ {
        let result = syscall::call(PORT_CALL, port, [0, 0, 0, deadline])?;
        if result != [u64::from(StatusCode::UNSUPPORTED.raw()), 0, 0] {
            return Err(StatusCode::INTERNAL_FAILURE);
        }
        let out_of_bounds = Read {
            cylinder: 0,
            head: 0,
            record: 3,
            count: u16::MAX,
        };
        if out_of_bounds.call(port, deadline) != Err(StatusCode::INVALID_ADDRESS) {
            return Err(StatusCode::INTERNAL_FAILURE);
        }
        let outside = Read {
            head: 1,
            count: 4096,
            ..out_of_bounds
        };
        if outside.call(port, deadline) != Err(StatusCode::MISSING_RIGHT)
            || (ReadRecords {
                read: outside,
                records: 2,
            })
            .call(port, deadline)
                != Err(StatusCode::MISSING_RIGHT)
        {
            return Err(StatusCode::INTERNAL_FAILURE);
        }
    }
    let read = Read {
        cylinder: 0,
        head: 0,
        record: 3,
        count: DASD_RECORD_BYTES,
    };
    let result = read.call(port, deadline);
    if mode != DASD_READ {
        return if result == Err(StatusCode::SERVER_GONE) {
            Ok(())
        } else {
            Err(StatusCode::INTERNAL_FAILURE)
        };
    }
    if result? != DASD_RECORD_BYTES {
        return Err(StatusCode::INTERNAL_FAILURE);
    }
    let bytes = buffer as *const u8;
    for (offset, expected) in [(0, DASD_LABEL.as_slice()), (40, DASD_OWNER.as_slice())] {
        for (index, byte) in expected.iter().copied().enumerate() {
            // This page was mapped read-only and the service replied after DMA ended.
            if unsafe { bytes.add(offset + index).read_volatile() } != byte {
                return Err(StatusCode::INTERNAL_FAILURE);
            }
        }
    }
    let blocks = Read {
        record: 4,
        count: 4096,
        ..read
    };
    if (ReadRecords {
        read: blocks,
        records: 3,
    })
    .call(port, deadline)
        != Err(StatusCode::INVALID_ADDRESS)
        || (ReadRecords {
            read: blocks,
            records: 2,
        })
        .call(port, deadline)?
            != 8192
        || (0..8192).any(|offset| unsafe { bytes.add(offset).read_volatile() } != 0)
    {
        return Err(StatusCode::INTERNAL_FAILURE);
    }
    // The fixture's first track ends at record 12. The chain must fail when
    // its second read has no record to consume.
    let ends_at_track_boundary = ReadRecords {
        read: Read {
            record: 12,
            ..blocks
        },
        records: 2,
    };
    if ends_at_track_boundary.call(port, deadline) != Err(StatusCode::DEVICE_ERROR) {
        return Err(StatusCode::INTERNAL_FAILURE);
    }
    Ok(())
}
