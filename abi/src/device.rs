// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

/// Information captured by STORE SUBCHANNEL when an I/O Device was discovered.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CssDeviceInfo {
    pub set: u8,
    pub subchannel: u16,
    pub device_number: u16,
    pub installed_paths: u8,
    pub available_paths: u8,
    pub operational_paths: u8,
}

impl CssDeviceInfo {
    pub const fn words(self) -> [u64; 3] {
        [
            ((self.set as u64) << 16) | self.subchannel as u64,
            self.device_number as u64,
            ((self.installed_paths as u64) << 16)
                | ((self.available_paths as u64) << 8)
                | self.operational_paths as u64,
        ]
    }

    pub const fn from_words([id, device, paths]: [u64; 3]) -> Option<Self> {
        if id >> 18 != 0 || device >> 16 != 0 || paths >> 24 != 0 {
            return None;
        }
        Some(Self {
            set: (id >> 16) as u8,
            subchannel: id as u16,
            device_number: device as u16,
            installed_paths: (paths >> 16) as u8,
            available_paths: (paths >> 8) as u8,
            operational_paths: paths as u8,
        })
    }
}

/// Read the SENSE ID response from a CSS device.
pub const CSS_SENSE_ID: u64 = 1;
/// Write one EBCDIC record to an identified 1052 or 3215 console.
pub const CSS_CONSOLE_WRITE: u64 = 2;
pub const CONSOLE_WRITE_MAX: usize = 256;

/// A bound Port uses this bit to indicate that TRANSFER_QUERY can be read.
pub const DEVICE_COMPLETE: u64 = 1;
