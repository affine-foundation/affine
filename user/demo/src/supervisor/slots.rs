// SPDX-License-Identifier: Apache-2.0

use affine_abi::{bootstrap::Header, status::StatusCode};

pub struct Slots {
    first: u32,
    available: u64,
}

impl Slots {
    pub fn new(header: Header) -> Self {
        Self {
            first: header.first_vacant,
            available: u64::MAX
                .checked_shr(64 - header.vacant_count.min(64))
                .unwrap_or(0),
        }
    }

    pub fn take(&mut self) -> Result<u64, StatusCode> {
        if self.available == 0 {
            return Err(StatusCode::OUT_OF_POOL);
        }
        let offset = self.available.trailing_zeros();
        self.available &= !(1 << offset);
        Ok(u64::from(self.first + offset))
    }

    pub fn put(&mut self, slot: u32) -> Result<(), StatusCode> {
        let offset = slot
            .checked_sub(self.first)
            .filter(|offset| *offset < 64)
            .ok_or(StatusCode::INTERNAL_FAILURE)?;
        self.available |= 1 << offset;
        Ok(())
    }
}
