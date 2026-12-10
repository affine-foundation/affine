// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

use super::program::{Ccw, SUPPRESS_INCORRECT_LENGTH};

const DEFINE_EXTENT: u8 = 0x63;
const LOCATE_RECORD: u8 = 0x47;
const READ_DATA: u8 = 0x06;
const READ_KEY_DATA: u8 = 0x0E;
const CHAIN_COMMAND: u8 = 0x40;
const INDIRECT_DATA_ADDRESS: u8 = 0x04;
const INHIBIT_WRITE: u8 = 0x40;
const EXTENDED_CKD: u8 = 0xC0;
const TRANSFER_LENGTH_VALID: u8 = 0x80;

#[derive(Clone, Copy, Eq, PartialEq)]
pub(crate) enum ReadKind {
    Data,
    KeyData,
    Batch,
}

#[derive(Clone, Copy)]
pub(crate) struct RecordAddress {
    pub cylinder: u16,
    pub head: u8,
    pub record: u8,
}

pub(super) struct ReadProgram {
    pub setup: [Ccw; 2],
    pub extent: [u8; 16],
    pub locate: [u8; 16],
}

impl ReadProgram {
    pub fn new(
        record: RecordAddress,
        kind: ReadKind,
        count: u16,
        records: u8,
        extent: u32,
        locate: u32,
    ) -> Self {
        let cylinder = record.cylinder.to_be_bytes();
        let track = [cylinder[0], cylinder[1], 0, record.head];

        let mut bounds = [0; 16];
        bounds[0] = INHIBIT_WRITE;
        bounds[1] = EXTENDED_CKD;
        bounds[8..12].copy_from_slice(&track);
        bounds[12..16].copy_from_slice(&track);

        let mut position = [0; 16];
        position[0] = READ_DATA;
        position[3] = records;
        position[4..8].copy_from_slice(&track);
        position[8..12].copy_from_slice(&track);
        position[12] = record.record;
        // 0xff tells the control unit that no rotational sector is specified.
        position[13] = 0xff;
        // The single-record operations give a DMA capacity, not a record length.
        if kind == ReadKind::Batch {
            position[1] = TRANSFER_LENGTH_VALID;
            position[14..16].copy_from_slice(&count.to_be_bytes());
        }

        Self {
            setup: [
                Ccw::new(DEFINE_EXTENT, CHAIN_COMMAND, 16, extent),
                Ccw::new(LOCATE_RECORD, CHAIN_COMMAND, 16, locate),
            ],
            extent: bounds,
            locate: position,
        }
    }

    pub fn read(kind: ReadKind, count: u16, idaws: u32, chained: bool) -> Ccw {
        let (command, flags) = match kind {
            ReadKind::Data => (READ_DATA, SUPPRESS_INCORRECT_LENGTH),
            ReadKind::KeyData => (READ_KEY_DATA, SUPPRESS_INCORRECT_LENGTH),
            ReadKind::Batch => (READ_DATA, if chained { CHAIN_COMMAND } else { 0 }),
        };
        Ccw::new(command, INDIRECT_DATA_ADDRESS | flags, count, idaws)
    }
}
