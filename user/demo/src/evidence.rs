// SPDX-License-Identifier: Apache-2.0

use crate::control::now;
use affine_uf::{object::Handle, status::StatusCode, syscall::PORT_CALL};
use affine_uf::syscall;

pub const STORAGE: u64 = 10;
pub const CAPABILITIES: u64 = 11;
pub const STORAGE_TIMING: u64 = 12;
pub const STORAGE_RECOVERY: u64 = 13;
pub const VOLUME: u64 = 14;
pub const READ: u64 = 15;
pub const BENCH: u64 = 16;
pub const FAILOVER: u64 = 17;
pub const ECHO: u64 = 18;
pub const CONSOLE: u64 = 19;
pub const ARM_FAULT: u64 = 20;
pub const FAULT_RESULT: u64 = 21;
pub const CHAIN_TIMING: u64 = 22;
pub const DENY: u64 = 23;
pub const DEVICES: u64 = 24;
pub const DEVICE: u64 = 25;
pub const CONSOLE_FAULT: u64 = 26;

pub const RANGE_LIMITED: u64 = 1 << 0;
pub const OUTSIDE_DENIED: u64 = 1 << 1;
pub const RESET_DENIED: u64 = 1 << 2;
pub const DMA_EXEC_DENIED: u64 = 1 << 3;
pub const GRANT_REVOKED: u64 = 1 << 4;
pub const DMA_RELEASED: u64 = 1 << 5;
pub const POOL_RECLAIMED: u64 = 1 << 6;
pub const DMA_RETAINED: u64 = 1 << 7;
pub const QUERY_DENIED: u64 = 1 << 8;

pub const LABEL_READ: affine_uf::dasd::Read = affine_uf::dasd::Read {
    cylinder: 0,
    head: 0,
    record: 3,
    count: 80,
};

pub const SAMPLE_COUNT: usize = 21;
pub const BLOCK_BYTES: u16 = 4096;
pub const ACTION_TIMEOUT_NS: u64 = 10_000_000_000;

pub fn request(port: Handle, operation: u64, value: u64) -> Result<[u64; 3], StatusCode> {
    syscall::call(
        PORT_CALL,
        port,
        [
            operation,
            value,
            0,
            now()?.saturating_add(ACTION_TIMEOUT_NS),
        ],
    )
}

pub fn action(port: Handle, operation: u64) -> Result<(), StatusCode> {
    let [status, ..] = request(port, operation, 0)?;
    let status =
        StatusCode::from_raw(u32::try_from(status).map_err(|_| StatusCode::INTERNAL_FAILURE)?);
    if status.is_success() {
        Ok(())
    } else {
        Err(status)
    }
}

#[derive(Clone, Copy, Default)]
pub struct Samples {
    pub median: u64,
    pub maximum: u64,
}

impl Samples {
    pub fn measure(
        mut operation: impl FnMut() -> Result<(), StatusCode>,
    ) -> Result<Self, StatusCode> {
        let mut samples = [0; SAMPLE_COUNT];
        operation()?;
        for sample in &mut samples {
            let start = now()?;
            operation()?;
            *sample = now()?.saturating_sub(start);
        }
        samples.sort_unstable();
        Ok(Self {
            median: samples[SAMPLE_COUNT / 2],
            maximum: samples[SAMPLE_COUNT - 1],
        })
    }
}
