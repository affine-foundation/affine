// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

//! TOD representation and conversions (PoP pp. 4-48–54, 4-59–61, 7-446–47).

pub const TICKS_PER_SECOND: u64 = 4_096_000_000;
const NANOS_PER_SECOND: i64 = 1_000_000_000;
const UNIX_EPOCH: i128 = 0x7D91_048B_CA00_0000;
const FRACTION_BITS: u32 = 40;
const EXTENDED_MASK: u128 = (1 << 112) - 1;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TodTicks(pub u64);

impl TodTicks {
    pub const fn elapsed_ns(self) -> u64 {
        ((self.0 as u128 * 125) >> 9) as u64
    }

    pub const fn from_ns_ceil(ns: u64) -> Option<Self> {
        let ticks = (ns as u128 * 512).div_ceil(125);
        if ticks <= u64::MAX as u128 {
            Some(Self(ticks as u64))
        } else {
            None
        }
    }

    /// The signed half-range rejects backwards samples and bounds a QPT epoch
    /// to a little over 71 years. It permits one wrap of the basic clock.
    pub const fn since(self, base: Self) -> Option<Self> {
        let delta = self.0.wrapping_sub(base.0);
        if delta <= i64::MAX as u64 {
            Some(Self(delta))
        } else {
            None
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ExtendedTod(u128);

impl ExtendedTod {
    pub const fn from_bytes(mut bytes: [u8; 16], multiple_epoch: bool) -> Self {
        if !multiple_epoch {
            bytes[0] = 0;
        }
        Self(u128::from_be_bytes(bytes))
    }

    pub const fn basic(self) -> TodTicks {
        TodTicks((self.0 >> 56) as u64)
    }

    pub const fn epoch(self) -> u8 {
        (self.0 >> 120) as u8
    }

    fn fixed_ticks(self) -> i128 {
        ((self.0 >> 16) & EXTENDED_MASK) as i128
    }

    /// Convert TOD supplied under the host POSIX clock convention.
    pub(super) fn host_unix(self) -> UnixTime {
        unix_from_ticks(self.fixed_ticks(), UNIX_EPOCH, None)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UnixTime {
    pub seconds: i64,
    pub nanoseconds: u32,
    pub dispersion_ns: Option<u64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UtcError {
    Unsynchronized,
    InvalidParameters,
    PrtCorrection,
    OutsideEpoch,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct UtcParameters {
    event: u64,
    old_leaps: i16,
    new_leaps: i16,
    prt_update: u64,
    dispersion: u64,
    prt_offset: i64,
}

pub(super) fn extended_epoch_difference(block: &[u8; 80]) -> Option<i128> {
    let bytes = core::array::from_fn(|index| block[48 + index]);
    let ticks = i128::from_be_bytes(bytes);
    // QTOUE returns the signed 72-bit epoch difference sign-extended to 128 bits.
    (-(1i128 << 71)..(1i128 << 71))
        .contains(&ticks)
        .then_some(ticks)
}

impl UtcParameters {
    pub fn decode(bytes: &[u8; 256]) -> Result<Self, UtcError> {
        if bytes[0] != 0x21 || read_u64::<24>(bytes) == 0 {
            return Err(UtcError::Unsynchronized);
        }
        // The supplied PRT offset applies at the update. An episode with
        // scheduled correction needs a time-dependent PRT estimate.
        if read_u64::<48>(bytes) != 0 {
            return Err(UtcError::PrtCorrection);
        }
        let event = read_u64::<8>(bytes);
        let old_leaps = i16::from_be_bytes([bytes[16], bytes[17]]);
        let new_leaps = i16::from_be_bytes([bytes[18], bytes[19]]);
        if event == 0 && old_leaps != new_leaps {
            return Err(UtcError::InvalidParameters);
        }
        Ok(Self {
            event,
            old_leaps,
            new_leaps,
            prt_update: read_u64::<24>(bytes),
            dispersion: read_u64::<32>(bytes),
            prt_offset: read_u64::<40>(bytes) as i64,
        })
    }

    pub fn to_unix(
        self,
        tod: ExtendedTod,
        epoch_difference: i128,
        multiple_epoch: bool,
    ) -> Result<UnixTime, UtcError> {
        let system = tod.fixed_ticks() - (epoch_difference << FRACTION_BITS);
        let prt = system + (i128::from(self.prt_offset) << FRACTION_BITS);
        let upper_bound = if multiple_epoch {
            1i128 << 112
        } else {
            1i128 << 104
        };
        if !(0..upper_bound).contains(&system) || !(0..upper_bound).contains(&prt) {
            return Err(UtcError::OutsideEpoch);
        }

        let prt_basic = (prt >> FRACTION_BITS) as u64;
        // The UIB uses basic TOD for its event even on a multiple-epoch
        // machine. Compare within the signed half-range across a wrap.
        let leaps = if self.event != 0 && (prt_basic.wrapping_sub(self.event) as i64) < 0 {
            self.old_leaps
        } else {
            self.new_leaps
        };
        let unix_epoch = UNIX_EPOCH + i128::from(leaps) * i128::from(TICKS_PER_SECOND);
        let dispersion = (u128::from(self.dispersion) * 125).div_ceil(512) as u64;
        Ok(unix_from_ticks(prt, unix_epoch, Some(dispersion)))
    }
}

fn unix_from_ticks(ticks: i128, epoch: i128, dispersion_ns: Option<u64>) -> UnixTime {
    let unix_ticks = ticks - (epoch << FRACTION_BITS);
    let nanos = (unix_ticks * 125) >> (9 + FRACTION_BITS);
    UnixTime {
        seconds: nanos.div_euclid(i128::from(NANOS_PER_SECOND)) as i64,
        nanoseconds: nanos.rem_euclid(i128::from(NANOS_PER_SECOND)) as u32,
        dispersion_ns,
    }
}

fn read_u64<const OFFSET: usize>(bytes: &[u8; 256]) -> u64 {
    u64::from_be_bytes(core::array::from_fn(|index| bytes[OFFSET + index]))
}

#[cfg(feature = "ipl-tests")]
#[path = "../../../../../tests/ipl/tod.rs"]
pub mod ipl_tests;
