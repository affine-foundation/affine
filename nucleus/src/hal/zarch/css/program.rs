// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

use super::{
    dma::{CSS_KEY, DmaDestination, MAX_IDAWS, STAGING_KEY},
    eckd::{ReadKind, ReadProgram, RecordAddress},
    instruction::CommandOrb,
};
use crate::{
    hal::zarch::cpu::{facility::Facility, storage_key},
    mm::{
        boot::PAGE_SIZE,
        frames::FrameRun,
        pool::{Pool, PoolError},
    },
    sync::KernelContext,
};
use affine_uf::{
    address::PhysAddr,
    device::{CONSOLE_WRITE_MAX, CSS_3270_MAX, CSS_CTC_MAX, CSS_ECKD_MAX_RECORDS},
};
use core::{mem::offset_of, ptr};

const ADDRESS_LIMIT: PhysAddr = PhysAddr::new(1 << 31);
const SENSE_ID: u8 = 0xE4;
const WRITE_AUTO_CARRIER_RETURN: u8 = 0x09;
const ERASE_WRITE: u8 = 0x05;
const READ_MODIFIED: u8 = 0x06;
const CTC_WRITE: u8 = 0x01;
const CTC_READ: u8 = 0x02;
const CTC_SET_EXTENDED: u8 = 0xC3;
pub(super) const SUPPRESS_INCORRECT_LENGTH: u8 = 0x20;
#[cfg(feature = "ipl-tests")]
const INDIRECT_DATA_ADDRESS: u8 = 0x04;
const COMMAND_FORMAT_1: u32 = 1 << 23;
const IDAW_FORMAT_2: u32 = 1 << 17;
pub(crate) const SENSE_ID_BYTES: usize = 32;
pub(crate) const STAGED_DATA_BYTES: usize = 3072;
const MAX_RECORDS: usize = CSS_ECKD_MAX_RECORDS as usize;
const MAX_COMMANDS: usize = 2 + MAX_RECORDS;
// Each record boundary can repeat its containing page in the next IDAW list.
const PROGRAM_IDAWS: usize = MAX_IDAWS + MAX_RECORDS - 1;

#[derive(Clone, Copy, Debug)]
pub(super) enum Addressing {
    Direct,
    #[cfg(feature = "ipl-tests")]
    Format2Idaw,
}

pub(crate) enum Command<'a> {
    SenseId,
    ConsoleWrite(&'a [u8]),
    TerminalWrite(&'a [u8]),
    TerminalRead(u16),
    CtcWrite(&'a [u8]),
    CtcRead(u16),
    CtcSetExtended,
    EckdRead(RecordAddress, ReadKind, u16, DmaDestination),
}

#[repr(C, align(8))]
pub(super) struct Ccw {
    command: u8,
    flags: u8,
    count: u16,
    address: u32,
}

impl Ccw {
    pub(super) const fn new(command: u8, flags: u8, count: u16, address: u32) -> Self {
        Self {
            command,
            flags,
            count,
            address,
        }
    }
}

#[repr(C)]
struct CommandProgram {
    ccw: [Ccw; MAX_COMMANDS],
    idaws: [u64; PROGRAM_IDAWS],
    extent: [u8; 16],
    locate: [u8; 16],
    data: [u8; STAGED_DATA_BYTES],
}

const _: () = {
    assert!(size_of::<Ccw>() == 8);
    assert!(size_of::<CommandProgram>() <= PAGE_SIZE as usize);
    assert!(CONSOLE_WRITE_MAX >= SENSE_ID_BYTES);
    assert!(CONSOLE_WRITE_MAX <= STAGED_DATA_BYTES);
    assert!(CSS_3270_MAX <= STAGED_DATA_BYTES);
    assert!(CSS_CTC_MAX <= STAGED_DATA_BYTES);
};

pub(super) struct Storage<'a, 'ipl> {
    frame: FrameRun<'a, 'ipl>,
    saved_key: Option<u8>,
    nonquiescing: bool,
    pub(super) kind: Kind,
    pub(super) count: u16,
    pub(super) eckd_end: Option<u32>,
}

#[derive(Clone, Copy)]
pub(super) enum Kind {
    SenseId,
    Write,
    Read(ReadKind),
    TerminalRead,
    CtcRead,
}

impl<'a, 'ipl> Storage<'a, 'ipl> {
    pub(super) fn allocate(
        context: &mut KernelContext<'_>,
        pool: &Pool<'a, 'ipl>,
        command: Command<'_>,
        addressing: Addressing,
    ) -> Result<Self, PoolError> {
        let (count, kind, records) = match &command {
            Command::SenseId => (SENSE_ID_BYTES as u16, Kind::SenseId, 1),
            Command::ConsoleWrite(data) => (data.len() as u16, Kind::Write, 1),
            Command::TerminalWrite(data) | Command::CtcWrite(data) => {
                (data.len() as u16, Kind::Write, 1)
            }
            Command::TerminalRead(count) => (*count, Kind::TerminalRead, 1),
            Command::CtcRead(count) => (*count, Kind::CtcRead, 1),
            Command::CtcSetExtended => (1, Kind::Write, 1),
            Command::EckdRead(_, mode, record_bytes, target) => (
                target.count(),
                Kind::Read(*mode),
                target.records(*record_bytes).len(),
            ),
        };
        assert!(
            (1..=MAX_RECORDS).contains(&records),
            "INVALID CSS RECORD COUNT"
        );
        let frame = pool.allocate_page_below(context, ADDRESS_LIMIT)?;
        let real = frame.physical().start();
        let facilities = &context.cpu().facilities;
        let nonquiescing = facilities.has(Facility::NonquiescingKeySetting);
        let saved_key = if facilities.has(Facility::SkeyRemoval) {
            None
        } else {
            // The new allocation is private to this command program.
            unsafe {
                let saved = storage_key::read(real);
                set_key(real, STAGING_KEY, nonquiescing);
                Some(saved)
            }
        };
        let storage = Self {
            frame,
            saved_key,
            nonquiescing,
            kind,
            count,
            eckd_end: matches!(kind, Kind::Read(_))
                .then(|| real.get() as u32 + ((2 + records) * size_of::<Ccw>()) as u32),
        };
        match command {
            Command::SenseId => storage.stage(SENSE_ID, SUPPRESS_INCORRECT_LENGTH, &[], addressing),
            Command::ConsoleWrite(data) => {
                storage.stage(WRITE_AUTO_CARRIER_RETURN, 0, data, addressing)
            }
            Command::TerminalWrite(data) => storage.stage(ERASE_WRITE, 0, data, addressing),
            Command::TerminalRead(_) => {
                storage.stage(READ_MODIFIED, SUPPRESS_INCORRECT_LENGTH, &[], addressing)
            }
            Command::CtcWrite(data) => storage.stage(CTC_WRITE, 0, data, addressing),
            Command::CtcRead(_) => {
                storage.stage(CTC_READ, SUPPRESS_INCORRECT_LENGTH, &[], addressing)
            }
            Command::CtcSetExtended => {
                storage.stage(CTC_SET_EXTENDED, SUPPRESS_INCORRECT_LENGTH, &[], addressing)
            }
            Command::EckdRead(record, kind, bytes, target) => {
                storage.stage_eckd(record, kind, bytes, target)
            }
        }
        Ok(storage)
    }

    fn stage(&self, command: u8, flags: u8, data: &[u8], addressing: Addressing) {
        let data_address = self.channel_address(offset_of!(CommandProgram, data));
        let (address, flags) = match addressing {
            Addressing::Direct => (data_address, flags),
            #[cfg(feature = "ipl-tests")]
            Addressing::Format2Idaw => (
                self.channel_address(offset_of!(CommandProgram, idaws)),
                flags | INDIRECT_DATA_ADDRESS,
            ),
        };
        unsafe {
            let pointer = self.pointer();
            ptr::addr_of_mut!((*pointer).ccw)
                .cast::<Ccw>()
                .write(Ccw::new(command, flags, self.count, address));
            ptr::addr_of_mut!((*pointer).idaws)
                .cast::<u64>()
                .write(u64::from(data_address));
            let buffer = ptr::addr_of_mut!((*pointer).data).cast::<u8>();
            if data.is_empty() {
                buffer.write_bytes(0, usize::from(self.count));
            } else {
                buffer.copy_from_nonoverlapping(data.as_ptr(), data.len());
            }
        }
    }

    fn stage_eckd(
        &self,
        record: RecordAddress,
        kind: ReadKind,
        count: u16,
        target: DmaDestination,
    ) {
        let destinations = target.records(count);
        let records = destinations.len();
        let program = ReadProgram::new(
            record,
            kind,
            count,
            records as u8,
            self.channel_address(offset_of!(CommandProgram, extent)),
            self.channel_address(offset_of!(CommandProgram, locate)),
        );
        unsafe {
            let pointer = self.pointer();
            let commands = ptr::addr_of_mut!((*pointer).ccw).cast::<Ccw>();
            commands.cast::<[Ccw; 2]>().write(program.setup);
            ptr::addr_of_mut!((*pointer).extent).write(program.extent);
            ptr::addr_of_mut!((*pointer).locate).write(program.locate);
            let idaws = ptr::addr_of_mut!((*pointer).idaws).cast::<u64>();
            let mut next = 0;
            for (index, destination) in destinations.enumerate() {
                let list = self
                    .channel_address(offset_of!(CommandProgram, idaws) + next * size_of::<u64>());
                for address in destination.addresses() {
                    assert!(next < PROGRAM_IDAWS, "CSS IDAW LIST EXCEEDS STAGING");
                    idaws.add(next).write(address);
                    next += 1;
                }
                commands.add(2 + index).write(ReadProgram::read(
                    kind,
                    count,
                    list,
                    index + 1 < records,
                ));
            }
        }
    }

    fn channel_address(&self, offset: usize) -> u32 {
        (self.frame.physical().start().get() + offset as u64) as u32
    }

    fn pointer(&self) -> *mut CommandProgram {
        self.frame.virtual_range().start().get() as *mut CommandProgram
    }

    pub(super) fn orb(&self, parameter: u32, paths: u8) -> CommandOrb {
        CommandOrb {
            parameter,
            control: COMMAND_FORMAT_1
                | IDAW_FORMAT_2
                | (u32::from(paths) << 8)
                | if self.saved_key.is_some() {
                    u32::from(CSS_KEY) << 28
                } else {
                    0
                },
            program: self.channel_address(offset_of!(CommandProgram, ccw)),
        }
    }

    /// CSS must have ended access to this allocation before the read.
    pub(super) unsafe fn identity(&self) -> [u8; SENSE_ID_BYTES] {
        unsafe {
            ptr::addr_of!((*self.pointer()).data)
                .cast::<[u8; SENSE_ID_BYTES]>()
                .read_volatile()
        }
    }

    /// CSS has ended access to the page and the completed result owns it.
    pub(super) unsafe fn input(&self, length: u16) -> &[u8] {
        unsafe {
            let data = ptr::addr_of!((*self.pointer()).data);
            core::slice::from_raw_parts(data.cast::<u8>(), usize::from(length))
        }
    }

    /// CSS must have ended access to this allocation before the release.
    pub(super) unsafe fn release(self, context: &mut KernelContext<'_>) {
        unsafe {
            if let Some(saved_key) = self.saved_key {
                set_key(self.frame.physical().start(), saved_key, self.nonquiescing);
            }
            self.frame.release(context);
        }
    }
}

// The caller owns the frame exclusively, before publication or after a fence.
unsafe fn set_key(frame: PhysAddr, key: u8, nonquiescing: bool) {
    unsafe {
        if nonquiescing {
            storage_key::write::<{ storage_key::NONQUIESCING }>(frame, key);
        } else {
            storage_key::write::<{ storage_key::QUIESCING }>(frame, key);
        }
    }
}
