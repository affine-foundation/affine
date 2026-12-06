// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum TaskState {
    Open = 0,
    Closing = 1,
    Closed = 2,
}

impl TaskState {
    pub const fn from_raw(raw: u8) -> Option<Self> {
        match raw {
            0 => Some(Self::Open),
            1 => Some(Self::Closing),
            2 => Some(Self::Closed),
            _ => None,
        }
    }
}
