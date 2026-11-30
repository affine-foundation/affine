// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

//! Read-only ECKD service protocol. A session has one client and one
//! supervisor-provided DMA Region, mapped read-only in the client.

use crate::syscall;
use affine_abi::{device::EckdReadRecords, object::Handle, status::StatusCode, syscall::PORT_CALL};

const READ: u64 = 1;
const READ_RECORDS: u64 = 2;

#[derive(Clone, Copy)]
pub struct Read {
    pub cylinder: u16,
    pub head: u8,
    pub record: u8,
    pub count: u16,
}

impl Read {
    fn from_words(address: u64, count: u16) -> Result<Self, StatusCode> {
        let read = Self {
            cylinder: (address >> 16) as u16,
            head: (address >> 8) as u8,
            record: address as u8,
            count,
        };
        if address >> 31 != 0 || read.head >= 15 || read.record == 0 || read.count == 0 {
            return Err(StatusCode::INVALID_ARGUMENT);
        }
        Ok(read)
    }

    /// Read a record into the session buffer. The next read can overwrite it.
    pub fn call(self, port: Handle, deadline: u64) -> Result<u16, StatusCode> {
        self.request(
            port,
            READ,
            u64::from(self.count),
            u64::from(self.count),
            deadline,
        )
    }

    fn request(
        self,
        port: Handle,
        operation: u64,
        count: u64,
        total: u64,
        deadline: u64,
    ) -> Result<u16, StatusCode> {
        let address =
            u64::from(self.cylinder) << 16 | u64::from(self.head) << 8 | u64::from(self.record);
        let [status, length, reserved] =
            syscall::call(PORT_CALL, port, [operation, address, count, deadline])?;
        let status =
            StatusCode::from_raw(u32::try_from(status).map_err(|_| StatusCode::INTERNAL_FAILURE)?);
        if reserved != 0 || length > total || (!status.is_success() && length != 0) {
            return Err(StatusCode::INTERNAL_FAILURE);
        }
        if status.is_success() {
            Ok(length as u16)
        } else {
            Err(status)
        }
    }
}

#[derive(Clone, Copy)]
pub struct ReadRecords {
    pub read: Read,
    pub records: u8,
}

impl ReadRecords {
    pub fn from_words([operation, address, lengths]: [u64; 3]) -> Result<Self, StatusCode> {
        let records = match operation {
            READ if lengths >> 16 == 0 => 1,
            READ_RECORDS if lengths >> 24 == 0 => (lengths >> 16) as u8,
            READ | READ_RECORDS => return Err(StatusCode::INVALID_ARGUMENT),
            _ => return Err(StatusCode::UNSUPPORTED),
        };
        let batch = Self {
            read: Read::from_words(address, lengths as u16)?,
            records,
        };
        batch.total().map(|_| batch)
    }

    pub fn total(self) -> Result<u16, StatusCode> {
        EckdReadRecords::checked_total(self.read.record, self.read.count, self.records)
            .ok_or(StatusCode::INVALID_ARGUMENT)
    }

    pub fn call(self, port: Handle, deadline: u64) -> Result<u16, StatusCode> {
        let lengths = u64::from(self.records) << 16 | u64::from(self.read.count);
        let total = self.total()?;
        let completed =
            self.read
                .request(port, READ_RECORDS, lengths, u64::from(total), deadline)?;
        if self.records > 1 && completed != total {
            return Err(StatusCode::INTERNAL_FAILURE);
        }
        Ok(completed)
    }
}
