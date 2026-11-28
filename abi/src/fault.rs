// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

/// High bit of the reply token returned by PORT_RECV for a fault.
pub const REPLY_TOKEN_BIT: u64 = 1 << 63;

#[repr(u8)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Class {
    Page = 1,
    Window = 2,
    Arithmetic = 3,
    Instruction = 4,
    Hardware = 5,
}

bitflags::bitflags! {
    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    pub struct Flags: u8 {
        const INSTRUCTION_VALID = 1 << 0;
        /// The address names the containing page. Its byte offset is unknown.
        const ADDRESS_VALID = 1 << 1;
        const FETCH = 1 << 2;
        const STORE = 1 << 3;
        const EXECUTE = 1 << 4;
        const RETRYABLE = 1 << 5;
    }

    /// Actions delegated by THREAD_SET_FAULT. LeaveStopped is always allowed.
    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    pub struct Actions: u8 {
        const RETRY = 1 << 0;
        const EDIT = 1 << 1;
        const TERMINATE = 1 << 2;
    }

    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    pub struct EditMask: u8 {
        const INSTRUCTION = 1 << 0;
        const STACK = 1 << 1;
    }
}

/// Register frame accepted by FAULT_REPLY with RESUME_WITH_EDITS.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Edits {
    pub instruction: Option<u64>,
    pub stack: Option<u64>,
}

impl Edits {
    pub const VERSION: u64 = 1;

    pub fn encode(self) -> [u64; 3] {
        let mut mask = EditMask::empty();
        mask.set(EditMask::INSTRUCTION, self.instruction.is_some());
        mask.set(EditMask::STACK, self.stack.is_some());
        [
            (Self::VERSION << 32) | u64::from(mask.bits()),
            self.instruction.unwrap_or(0),
            self.stack.unwrap_or(0),
        ]
    }

    pub fn decode([descriptor, instruction, stack]: [u64; 3]) -> Option<Self> {
        if descriptor >> 32 != Self::VERSION {
            return None;
        }
        let mask = EditMask::from_bits(u8::try_from(descriptor as u32).ok()?)?;
        if mask.is_empty()
            || (!mask.contains(EditMask::INSTRUCTION) && instruction != 0)
            || (!mask.contains(EditMask::STACK) && stack != 0)
        {
            return None;
        }
        Some(Self {
            instruction: mask.contains(EditMask::INSTRUCTION).then_some(instruction),
            stack: mask.contains(EditMask::STACK).then_some(stack),
        })
    }
}

pub const RETRY: u64 = 0;
pub const RESUME_WITH_EDITS: u64 = 1;
pub const LEAVE_STOPPED: u64 = 2;
pub const TERMINATE: u64 = 3;
