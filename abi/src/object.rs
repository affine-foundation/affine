// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

bitflags::bitflags! {
    /// Rights shared by object types. Each operation checks its own rights.
    #[repr(transparent)]
    #[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
    pub struct Rights: u32 {
        const READ   = 1 << 0;
        const WRITE  = 1 << 1;
        const EXEC   = 1 << 2;
        const DUP    = 1 << 3;
        const REVOKE = 1 << 4;
        const MANAGE = 1 << 5;
        const QUERY  = 1 << 6;
        /// Port badge mutation right. On Region capabilities the same
        /// type-specific bit is named `WINDOW`.
        const SET_BADGE = 1 << 8;
        const WINDOW = 1 << 8;
    }
}

#[repr(u32)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ObjectType {
    Pool = 1,
    Region = 2,
    Space = 3,
    CSpace = 4,
    Thread = 5,
    Budget = 6,
    Port = 7,
    Signal = 8,
    Device = 9,
}

impl ObjectType {
    pub const fn from_raw(raw: u64) -> Option<Self> {
        match raw {
            1 => Some(Self::Pool),
            2 => Some(Self::Region),
            3 => Some(Self::Space),
            4 => Some(Self::CSpace),
            5 => Some(Self::Thread),
            6 => Some(Self::Budget),
            7 => Some(Self::Port),
            8 => Some(Self::Signal),
            9 => Some(Self::Device),
            _ => None,
        }
    }
}

/// Slot counts for the CSpace form of `obj_create`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CSpaceSize {
    pub initial: u32,
    pub maximum: u32,
}

impl CSpaceSize {
    pub const fn from_raw(raw: u64) -> Self {
        Self {
            initial: raw as u32,
            maximum: (raw >> 32) as u32,
        }
    }

    pub const fn raw(self) -> u64 {
        ((self.maximum as u64) << 32) | self.initial as u64
    }
}

/// A CSpace-local capability identity.
#[repr(transparent)]
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct Handle(u64);

impl Handle {
    pub const fn new(index: u32, generation: u32) -> Self {
        Self(((generation as u64) << 32) | index as u64)
    }

    pub const fn from_raw(raw: u64) -> Self {
        Self(raw)
    }

    pub const fn raw(self) -> u64 {
        self.0
    }

    pub const fn index(self) -> u32 {
        self.0 as u32
    }

    pub const fn generation(self) -> u32 {
        (self.0 >> 32) as u32
    }
}
