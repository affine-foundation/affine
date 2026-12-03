// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

//! Terminal crash record read from the CPU's prefixed lowcore.

pub const MAGIC: [u8; 8] = *b"AFNCRASH";
pub const VERSION: u16 = 1;
pub const OFFSET: usize = 0x1400;
pub const SIZE: usize = 256;
pub const MAX_FRAMES: usize = 8;
pub const FLAGS_OFFSET: usize = 13;
pub const TEXT_OFFSET: usize = 128;
pub const DISABLED_WAIT: u64 = 0xAE_0000;
pub const PEER_STOP_FAILED: u64 = 0xAF_0000;

#[derive(Clone, Copy)]
#[repr(u8)]
pub enum Cause {
    KernelFatal = 0,
    Program = 1,
    MachineCheck = 2,
}

bitflags::bitflags! {
    #[derive(Clone, Copy)]
    pub struct Flags: u8 {
        const PSW_MASK = 1;
        const PSW_ADDRESS = 2;
        const GPRS = 4;
        const INTERRUPTED_TRACE = 8;
        const INCOMPLETE_TRACE = 16;
        const TRUNCATED_TEXT = 32;
    }
}

pub struct CrashRecord {
    pub cause: Cause,
    pub flags: Flags,
    pub psw_mask: u64,
    pub psw_address: u64,
    pub r15: u64,
    pub interruption: u64,
    pub r14: u64,
    pub trace_stack: u64,
    pub depth: u8,
    pub frames: [u64; MAX_FRAMES],
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum MachineCheckDisposition {
    Terminal = 0,
    ChannelReport = 1,
    Warning = 2,
    ExternalDamage = 3,
    Recovery = 4,
    Degradation = 5,
}

impl MachineCheckDisposition {
    pub const fn from_mcic(mcic: u64) -> Self {
        const SYSTEM_DAMAGE: u64 = 1 << 63;
        const PROCESSING_DAMAGE: u64 = 1 << 62;
        const SYSTEM_RECOVERY: u64 = 1 << 61;
        const TIMING_DAMAGE: u64 = 1 << 59;
        const EXTERNAL_DAMAGE: u64 = 1 << 58;
        const DEGRADATION: u64 = 1 << 56;
        const WARNING: u64 = 1 << 55;
        const CHANNEL_REPORT: u64 = 1 << 54;
        const SERVICE_PROCESSOR: u64 = 1 << 53;
        const CHANNEL_SUBSYSTEM: u64 = 1 << 52;
        if mcic
            & (SYSTEM_DAMAGE
                | PROCESSING_DAMAGE
                | TIMING_DAMAGE
                | SERVICE_PROCESSOR
                | CHANNEL_SUBSYSTEM)
            != 0
        {
            Self::Terminal
        } else if mcic & SYSTEM_RECOVERY != 0 {
            Self::Recovery
        } else if mcic & EXTERNAL_DAMAGE != 0 {
            Self::ExternalDamage
        } else if mcic & DEGRADATION != 0 {
            Self::Degradation
        } else if mcic & WARNING != 0 {
            Self::Warning
        } else if mcic & CHANNEL_REPORT != 0 {
            Self::ChannelReport
        } else {
            Self::Terminal
        }
    }
}

impl CrashRecord {
    pub const fn new(cause: Cause) -> Self {
        Self {
            cause,
            flags: Flags::empty(),
            psw_mask: 0,
            psw_address: 0,
            r15: 0,
            interruption: 0,
            r14: 0,
            trace_stack: 0,
            depth: 0,
            frames: [0; MAX_FRAMES],
        }
    }

    pub fn encode(&self) -> [u8; SIZE] {
        let mut bytes = [0; SIZE];
        bytes[..MAGIC.len()].copy_from_slice(&MAGIC);
        bytes[8..10].copy_from_slice(&VERSION.to_be_bytes());
        bytes[10..12].copy_from_slice(&(SIZE as u16).to_be_bytes());
        bytes[12] = self.cause as u8;
        bytes[FLAGS_OFFSET] = self.flags.bits();
        bytes[14] = self.depth;
        let header_words = [
            self.psw_mask,
            self.psw_address,
            self.r15,
            self.interruption,
            self.r14,
            self.trace_stack,
        ];
        for (word, value) in bytes[16..TEXT_OFFSET]
            .chunks_exact_mut(8)
            .zip(header_words.into_iter().chain(self.frames))
        {
            word.copy_from_slice(&value.to_be_bytes());
        }
        bytes
    }
}

const _: () = assert!(16 + (6 + MAX_FRAMES) * 8 == TEXT_OFFSET);
