// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

use super::instruction::CommandOrb;
use crate::{
    hal::zarch::cpu::{facility::Facility, storage_key},
    mm::{
        boot::PAGE_SIZE,
        frames::FrameRun,
        pool::{Pool, PoolError},
    },
    sync::KernelContext,
};
use affine_abi::{address::PhysAddr, device::CONSOLE_WRITE_MAX};
use core::{mem::offset_of, ptr};

const ADDRESS_LIMIT: PhysAddr = PhysAddr::new(1 << 31);
const SENSE_ID: u8 = 0xE4;
const WRITE_AUTO_CARRIER_RETURN: u8 = 0x09;
const SUPPRESS_INCORRECT_LENGTH: u8 = 0x20;
#[cfg(feature = "ipl-tests")]
const INDIRECT_DATA_ADDRESS: u8 = 0x04;
const COMMAND_FORMAT_1: u32 = 1 << 23;
const CSS_STORAGE_KEY: u8 = 7;
const STORAGE_KEY_SHIFT: u32 = 4;
const KEY_FETCH_PROTECT: u8 = 0x08;
const IDAW_FORMAT_2: u32 = 1 << 17;
pub(crate) const SENSE_ID_BYTES: usize = 32;

#[derive(Clone, Copy, Debug)]
pub(super) enum Addressing {
    Direct,
    #[cfg(feature = "ipl-tests")]
    Format2Idaw,
}

pub(crate) enum Command<'a> {
    SenseId,
    ConsoleWrite(&'a [u8]),
}

#[repr(C, align(8))]
struct Ccw {
    command: u8,
    flags: u8,
    count: u16,
    address: u32,
}

#[repr(C)]
struct CommandProgram {
    ccw: Ccw,
    idaw: u64,
    data: [u8; CONSOLE_WRITE_MAX],
}

const _: () = {
    assert!(size_of::<Ccw>() == 8);
    assert!(size_of::<CommandProgram>() <= PAGE_SIZE as usize);
    assert!(CONSOLE_WRITE_MAX >= SENSE_ID_BYTES);
};

pub(super) struct Storage<'a, 'ipl> {
    frame: FrameRun<'a, 'ipl>,
    saved_key: Option<u8>,
    pub(super) sense_id: bool,
    pub(super) count: u16,
}

impl<'a, 'ipl> Storage<'a, 'ipl> {
    pub(super) fn allocate(
        context: &mut KernelContext<'_>,
        pool: &Pool<'a, 'ipl>,
        command: Command<'_>,
        addressing: Addressing,
    ) -> Result<Self, PoolError> {
        let (command, flags, count, data, sense_id) = match command {
            Command::SenseId => (
                SENSE_ID,
                SUPPRESS_INCORRECT_LENGTH,
                SENSE_ID_BYTES as u16,
                &[][..],
                true,
            ),
            Command::ConsoleWrite(data) => {
                (WRITE_AUTO_CARRIER_RETURN, 0, data.len() as u16, data, false)
            }
        };
        let frame = pool.allocate_page_below(context, ADDRESS_LIMIT)?;
        let real = frame.physical().start();
        let saved_key = if context.cpu().facilities.has(Facility::SkeyRemoval) {
            None
        } else {
            // The new allocation is private to this command program.
            unsafe {
                let saved = storage_key::read(real);
                storage_key::write(
                    real,
                    (CSS_STORAGE_KEY << STORAGE_KEY_SHIFT) | KEY_FETCH_PROTECT,
                );
                Some(saved)
            }
        };
        let storage = Self {
            frame,
            saved_key,
            sense_id,
            count,
        };
        let data_address = storage.channel_address(offset_of!(CommandProgram, data));
        let (address, flags) = match addressing {
            Addressing::Direct => (data_address, flags),
            #[cfg(feature = "ipl-tests")]
            Addressing::Format2Idaw => (
                storage.channel_address(offset_of!(CommandProgram, idaw)),
                flags | INDIRECT_DATA_ADDRESS,
            ),
        };
        // The channel owns this private staged page until the request ends.
        unsafe {
            let pointer = storage.pointer();
            ptr::addr_of_mut!((*pointer).ccw).write(Ccw {
                command,
                flags,
                count,
                address,
            });
            ptr::addr_of_mut!((*pointer).idaw).write(u64::from(data_address));
            let buffer = ptr::addr_of_mut!((*pointer).data).cast::<u8>();
            if sense_id {
                buffer.write_bytes(0, usize::from(count));
            } else {
                buffer.copy_from_nonoverlapping(data.as_ptr(), data.len());
            }
        }
        Ok(storage)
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
                    u32::from(CSS_STORAGE_KEY) << 28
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

    /// CSS must have ended access to this allocation before the release.
    pub(super) unsafe fn release(self, context: &mut KernelContext<'_>) {
        unsafe {
            if let Some(saved_key) = self.saved_key {
                storage_key::write(self.frame.physical().start(), saved_key);
            }
            self.frame.release(context);
        }
    }
}
