// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

use super::dma;
use crate::{
    hal::zarch::css::{Command, ReadKind, RecordAddress, STAGED_DATA_BYTES},
    mm::dat::AddressSpace,
    sync::KernelContext,
};
use affine_uf::{
    address::VirtAddr,
    device::{
        CONSOLE_WRITE_MAX, CSS_3270_ERASE_WRITE, CSS_3270_MAX, CSS_3270_READ_MODIFIED,
        CSS_CONSOLE_WRITE, CSS_CTC_MAX, CSS_CTC_READ, CSS_CTC_SET_EXTENDED, CSS_CTC_WRITE,
        CSS_ECKD_READ, CSS_ECKD_READ_KEY_DATA, CSS_ECKD_READ_RECORDS, CSS_SENSE_ID, EckdExtent,
        EckdRead, EckdReadRecords,
    },
    status::StatusCode,
};
use core::num::NonZeroU64;

#[derive(Clone, Copy, Default, Eq, PartialEq)]
pub(super) enum DeviceClass {
    #[default]
    Unknown,
    Console,
    Terminal3270,
    Eckd3390,
    Ctc,
}

impl DeviceClass {
    pub(super) fn is_ctc(self) -> bool {
        self == Self::Ctc
    }

    pub(super) fn supports_dma(self) -> bool {
        self == Self::Eckd3390
    }
}

pub(super) enum Submission<'a> {
    Command(Command<'a>),
    Eckd {
        read: EckdRead,
        kind: ReadKind,
        total: u16,
    },
}

impl<'a> Submission<'a> {
    pub(super) fn decode(
        context: &mut KernelContext<'_>,
        space: &AddressSpace<'_, '_>,
        class: DeviceClass,
        extent: Option<EckdExtent>,
        listening: bool,
        [operation, address, length]: [u64; 3],
        bytes: &'a mut [u8; STAGED_DATA_BYTES],
    ) -> Result<Self, StatusCode> {
        let request = match operation {
            CSS_SENSE_ID if address == 0 && length == 0 => Self::Command(Command::SenseId),
            CSS_3270_ERASE_WRITE | CSS_3270_READ_MODIFIED if extent.is_some() => {
                return Err(StatusCode::MISSING_RIGHT);
            }
            CSS_3270_ERASE_WRITE | CSS_3270_READ_MODIFIED
                if class != DeviceClass::Terminal3270 || !listening =>
            {
                return Err(StatusCode::UNSUPPORTED);
            }
            CSS_3270_ERASE_WRITE if (1..=CSS_3270_MAX as u64).contains(&length) => {
                let bytes = &mut bytes[..length as usize];
                space
                    .copy_from_user(context, bytes, VirtAddr::new(address))
                    .map_err(|_| StatusCode::FAULT)?;
                Self::Command(Command::TerminalWrite(bytes))
            }
            CSS_3270_READ_MODIFIED
                if address == 0 && (1..=CSS_3270_MAX as u64).contains(&length) =>
            {
                Self::Command(Command::TerminalRead(length as u16))
            }
            CSS_CONSOLE_WRITE if extent.is_some() => return Err(StatusCode::MISSING_RIGHT),
            CSS_CONSOLE_WRITE if class != DeviceClass::Console => {
                return Err(StatusCode::UNSUPPORTED);
            }
            CSS_CONSOLE_WRITE if (1..=CONSOLE_WRITE_MAX as u64).contains(&length) => {
                let bytes = &mut bytes[..length as usize];
                space
                    .copy_from_user(context, bytes, VirtAddr::new(address))
                    .map_err(|_| StatusCode::FAULT)?;
                Self::Command(Command::ConsoleWrite(bytes))
            }
            CSS_ECKD_READ | CSS_ECKD_READ_KEY_DATA | CSS_ECKD_READ_RECORDS
                if class != DeviceClass::Eckd3390 =>
            {
                return Err(StatusCode::UNSUPPORTED);
            }
            CSS_ECKD_READ | CSS_ECKD_READ_KEY_DATA | CSS_ECKD_READ_RECORDS
                if length == EckdRead::BYTES as u64 =>
            {
                let mut descriptor = [0; EckdRead::BYTES];
                space
                    .copy_from_user(context, &mut descriptor, VirtAddr::new(address))
                    .map_err(|_| StatusCode::FAULT)?;
                let (read, kind, total) = if operation == CSS_ECKD_READ_RECORDS {
                    let batch =
                        EckdReadRecords::decode(descriptor).ok_or(StatusCode::INVALID_ARGUMENT)?;
                    (
                        batch.read,
                        ReadKind::Batch,
                        batch.total_bytes().ok_or(StatusCode::INVALID_ARGUMENT)?,
                    )
                } else {
                    let read = EckdRead::decode(descriptor).ok_or(StatusCode::INVALID_ARGUMENT)?;
                    let kind = if operation == CSS_ECKD_READ_KEY_DATA {
                        ReadKind::KeyData
                    } else {
                        ReadKind::Data
                    };
                    (read, kind, read.count)
                };
                if extent.is_some_and(|extent| !extent.contains_track(read.cylinder, read.head)) {
                    return Err(StatusCode::MISSING_RIGHT);
                }
                Self::Eckd { read, kind, total }
            }
            CSS_CTC_READ | CSS_CTC_WRITE | CSS_CTC_SET_EXTENDED if extent.is_some() => {
                return Err(StatusCode::MISSING_RIGHT);
            }
            CSS_CTC_READ | CSS_CTC_WRITE | CSS_CTC_SET_EXTENDED
                if !class.is_ctc() || !listening =>
            {
                return Err(StatusCode::UNSUPPORTED);
            }
            CSS_CTC_WRITE if (1..=CSS_CTC_MAX as u64).contains(&length) => {
                let bytes = &mut bytes[..length as usize];
                space
                    .copy_from_user(context, bytes, VirtAddr::new(address))
                    .map_err(|_| StatusCode::FAULT)?;
                Self::Command(Command::CtcWrite(bytes))
            }
            CSS_CTC_READ if address == 0 && (1..=CSS_CTC_MAX as u64).contains(&length) => {
                Self::Command(Command::CtcRead(length as u16))
            }
            CSS_CTC_SET_EXTENDED if address == 0 && length == 0 => {
                Self::Command(Command::CtcSetExtended)
            }
            _ => return Err(StatusCode::INVALID_ARGUMENT),
        };
        Ok(request)
    }

    pub(super) fn command(
        self,
        dma: Option<&dma::Binding<'_, '_>>,
        cspace: NonZeroU64,
    ) -> Result<(Command<'a>, bool), StatusCode> {
        let command = match self {
            Self::Command(command) => (command, false),
            Self::Eckd { read, kind, total } => {
                let binding = dma
                    .filter(|binding| binding.matches(read.binding, cspace))
                    .ok_or(StatusCode::INVALID_HANDLE)?;
                binding.check_live()?;
                let target = binding.buffer.target(read.offset, total)?;
                let address = RecordAddress {
                    cylinder: read.cylinder,
                    head: read.head,
                    record: read.record,
                };
                (Command::EckdRead(address, kind, read.count, target), true)
            }
        };
        Ok(command)
    }
}

pub(super) fn device_class(data: &[u8], length: u16) -> DeviceClass {
    if length < 7 || data[0] != 0xFF {
        return DeviceClass::Unknown;
    }
    let unit = u16::from_be_bytes([data[1], data[2]]);
    let device = u16::from_be_bytes([data[4], data[5]]);
    match (unit, device) {
        (0x1052 | 0x3215, 0x1052 | 0x3215) => DeviceClass::Console,
        (0x3274 | 0x3174, 0x3278 | 0x3279) => DeviceClass::Terminal3270,
        (0x3990 | 0x2105 | 0x2107 | 0x1750, 0x3390) => DeviceClass::Eckd3390,
        (0x3088, 0x0000) if data[3] == 0x1E => DeviceClass::Ctc,
        _ => DeviceClass::Unknown,
    }
}
