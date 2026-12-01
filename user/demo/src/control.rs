// SPDX-License-Identifier: Apache-2.0

use affine_abi::{object::Handle, status::StatusCode, syscall::TIME_NOW};
use affine_zx::syscall;

pub const NULL: Handle = Handle::from_raw(0);
pub const RESTART: u64 = 1;
#[cfg(feature = "recovery-test")]
pub const PROBE: u64 = 2;

pub const FIRST_START: u64 = 0;
pub const IDLE_RESTART: u64 = 1;
pub const FAILED_SERVICE: u64 = 2;

#[derive(Clone, Copy)]
pub struct RecoveryTiming {
    pub quarantine_ms: u32,
    pub fenced_ms: u32,
}

impl RecoveryTiming {
    #[cfg(feature = "recovery-test")]
    pub const fn encode(self) -> u64 {
        ((self.fenced_ms as u64) << 32) | self.quarantine_ms as u64
    }

    pub const fn decode(word: u64) -> Self {
        Self {
            quarantine_ms: word as u32,
            fenced_ms: (word >> 32) as u32,
        }
    }
}

pub fn now() -> Result<u64, StatusCode> {
    syscall::call(TIME_NOW, NULL, [0; 4]).map(|[now, ..]| now)
}
