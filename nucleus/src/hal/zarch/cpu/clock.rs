// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

//! Local z/Architecture timing instructions and the IPL clock epoch.

pub mod timer;
mod tod;

use super::facility::{Facility, FacilityList};
use affine_messages::{Diagnostic, Record, ids};
use core::arch::asm;
use core::marker::PhantomData;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};
#[cfg(feature = "ipl-tests")]
pub use tod::ipl_tests;
pub use tod::{ExtendedTod, TodTicks, UnixTime};
use tod::{UtcError, UtcParameters, extended_epoch_difference};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ClockSample<T> {
    pub value: T,
    pub is_set: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClockError {
    Damaged,
    StoppedOrUnavailable,
    PtffUnavailable,
    PhysicalClockUnavailable,
    PhysicalClockOutsideEpoch { base: u64, sample: u64 },
}

impl Diagnostic for ClockError {
    fn record(&self) -> Record {
        match *self {
            Self::Damaged => ids::AFNHLTM001C,
            Self::StoppedOrUnavailable => ids::AFNHLTM002W,
            Self::PtffUnavailable => ids::AFNHLTM003W,
            Self::PhysicalClockUnavailable => ids::AFNHLTM004W,
            Self::PhysicalClockOutsideEpoch { base, sample } => ids::AFNHLTM005E(base, sample),
        }
    }
}

fn sample<T>(value: T, condition: u32) -> Result<ClockSample<T>, ClockError> {
    match condition {
        0 | 1 => Ok(ClockSample {
            value,
            is_set: condition == 0,
        }),
        2 => Err(ClockError::Damaged),
        _ => Err(ClockError::StoppedOrUnavailable),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WallClockError {
    Clock(ClockError),
    TodNotSet,
    UtcInformationUnavailable,
    EpochDifferenceUnavailable,
    Utc(UtcError),
    SourceChanged,
}

impl Diagnostic for WallClockError {
    fn record(&self) -> Record {
        match *self {
            Self::Clock(error) => error.record(),
            Self::TodNotSet => ids::AFNHLTM006W,
            Self::UtcInformationUnavailable => ids::AFNHLTM007W,
            Self::EpochDifferenceUnavailable => ids::AFNHLTM008W,
            Self::Utc(error) => error.record(),
            Self::SourceChanged => ids::AFNHLTM013W,
        }
    }
}

impl Diagnostic for UtcError {
    fn record(&self) -> Record {
        match *self {
            Self::Unsynchronized => ids::AFNHLTM009W,
            Self::InvalidParameters => ids::AFNHLTM010W,
            Self::PrtCorrection => ids::AFNHLTM011W,
            Self::OutsideEpoch => ids::AFNHLTM012W,
        }
    }
}

/// A CPU-local snapshot of available timing instructions. Acquire it on the
/// executing CPU using that CPU's facility list.
pub struct TimingFacilities {
    fast: bool,
    multiple_epoch: bool,
    ptff: Option<Ptff>,
    _cpu_local: PhantomData<*mut ()>,
}

impl TimingFacilities {
    pub fn detect(facilities: &FacilityList) -> Self {
        Self {
            fast: facilities.has(Facility::StoreClockFast),
            multiple_epoch: facilities.has(Facility::MultipleEpoch),
            ptff: if facilities.has(Facility::TodClockSteering) {
                // Facility 28 makes PTFF Query Available Functions valid.
                unsafe { Ptff::detect() }
            } else {
                None
            },
            _cpu_local: PhantomData,
        }
    }

    /// Basic TOD for raw samples. STCKF does not order samples across CPUs.
    pub fn read_tod(&self) -> Result<ClockSample<TodTicks>, ClockError> {
        let mut ticks = 0u64;
        let condition: u32;
        // The output operand is an aligned writable doubleword.
        // Facility 25 gates STCKF. STCK is available on z/Architecture.
        unsafe {
            if self.fast {
                asm!(
                    "stckf 0({storage})", "ipm {condition}", "srl {condition}, 28",
                    storage = in(reg_addr) &mut ticks, condition = lateout(reg) condition,
                    options(nostack),
                );
            } else {
                asm!(
                    "stck 0({storage})", "ipm {condition}", "srl {condition}, 28",
                    storage = in(reg_addr) &mut ticks, condition = lateout(reg) condition,
                    options(nostack),
                );
            }
        }
        sample(TodTicks(ticks), condition)
    }

    pub fn read_extended_tod(&self) -> Result<ClockSample<ExtendedTod>, ClockError> {
        read_extended_tod(self.multiple_epoch)
    }

    fn read_physical(&self) -> Result<TodTicks, ClockError> {
        let ptff = self.ptff.as_ref().ok_or(ClockError::PtffUnavailable)?;
        let mut block = ParameterBlock([0; 8]);
        ptff.query(PtffQuery::PhysicalClock(&mut block))
            .then(|| TodTicks(u64::from_be_bytes(block.0)))
            .ok_or(ClockError::PhysicalClockUnavailable)
    }

    pub fn utc_now(&self) -> Result<UnixTime, WallClockError> {
        let ptff = self
            .ptff
            .as_ref()
            .ok_or(WallClockError::Clock(ClockError::PtffUnavailable))?;
        let read_parameters = || {
            let mut block = ParameterBlock([0; 256]);
            if !ptff.query(PtffQuery::UtcInformation(&mut block)) {
                return Err(WallClockError::UtcInformationUnavailable);
            }
            UtcParameters::decode(&block.0).map_err(WallClockError::Utc)
        };
        let read_offset = || {
            ptff.epoch_difference(self.multiple_epoch)
                .ok_or(WallClockError::EpochDifferenceUnavailable)
        };

        let parameters = read_parameters()?;
        let offset = read_offset()?;
        let tod = self.read_extended_tod().map_err(WallClockError::Clock)?;
        if !tod.is_set {
            return Err(WallClockError::TodNotSet);
        }
        if offset != read_offset()? || parameters != read_parameters()? {
            return Err(WallClockError::SourceChanged);
        }
        parameters
            .to_unix(tod.value, offset, self.multiple_epoch)
            .map_err(WallClockError::Utc)
    }
}

/// Read wall time from a host that supplies unshifted POSIX-based TOD.
pub(crate) fn host_utc_now(facilities: &FacilityList) -> Result<UnixTime, WallClockError> {
    let tod = read_extended_tod(facilities.has(Facility::MultipleEpoch))
        .map_err(WallClockError::Clock)?;
    if !tod.is_set {
        return Err(WallClockError::TodNotSet);
    }
    Ok(tod.value.host_unix())
}

fn read_extended_tod(multiple_epoch: bool) -> Result<ClockSample<ExtendedTod>, ClockError> {
    let mut storage = ParameterBlock::<16>([0; 16]);
    let condition: u32;
    // STCKE writes the 16-byte operand into its aligned buffer.
    unsafe {
        asm!(
            "stcke 0({storage})", "ipm {condition}", "srl {condition}, 28",
            storage = in(reg_addr) &mut storage, condition = lateout(reg) condition,
            options(nostack),
        );
    }
    sample(
        ExtendedTod::from_bytes(storage.0, multiple_epoch),
        condition,
    )
}

/// The physical-clock reading at the nucleus IPL epoch. QPT is independent
/// of guest TOD offset changes. Each reader supplies its local timing support.
pub struct MonotonicClock {
    base: AtomicU64,
    available: AtomicBool,
}

pub(crate) static MONOTONIC_CLOCK: MonotonicClock = MonotonicClock {
    base: AtomicU64::new(0),
    available: AtomicBool::new(false),
};

impl MonotonicClock {
    /// The BSP establishes the epoch once, before admitting secondary CPUs.
    pub(in crate::hal::zarch) fn initialize(
        &self,
        timing: &TimingFacilities,
    ) -> Result<(), ClockError> {
        let base = timing.read_physical()?;
        self.base.store(base.0, Ordering::Relaxed);
        self.available.store(true, Ordering::Release);
        Ok(())
    }

    pub fn elapsed_ns(&self, timing: &TimingFacilities) -> Result<u64, ClockError> {
        self.elapsed_ticks(timing).map(TodTicks::elapsed_ns)
    }

    pub fn elapsed_ticks(&self, timing: &TimingFacilities) -> Result<TodTicks, ClockError> {
        if !self.available.load(Ordering::Acquire) {
            return Err(ClockError::PhysicalClockUnavailable);
        }
        let base = TodTicks(self.base.load(Ordering::Relaxed));
        let sample = timing.read_physical()?;
        sample
            .since(base)
            .ok_or(ClockError::PhysicalClockOutsideEpoch {
                base: base.0,
                sample: sample.0,
            })
    }
}

struct Ptff([u8; 16]);

#[repr(C, align(16))]
struct ParameterBlock<const N: usize>([u8; N]);

// PoP Figure 10-61 binds each function code to a specific parameter block.
enum PtffQuery<'a> {
    AvailableFunctions(&'a mut ParameterBlock<16>),
    TodOffset(&'a mut ParameterBlock<32>),
    PhysicalClock(&'a mut ParameterBlock<8>),
    UtcInformation(&'a mut ParameterBlock<256>),
    TodOffsetUserExtended(&'a mut ParameterBlock<80>),
}

impl<'a> PtffQuery<'a> {
    fn operands(self) -> (u8, &'a mut [u8]) {
        match self {
            Self::AvailableFunctions(block) => (0x00, &mut block.0),
            Self::TodOffset(block) => (0x01, &mut block.0),
            Self::PhysicalClock(block) => (0x03, &mut block.0),
            Self::UtcInformation(block) => (0x04, &mut block.0),
            Self::TodOffsetUserExtended(block) => (0x0D, &mut block.0),
        }
    }
}

impl Ptff {
    unsafe fn detect() -> Option<Self> {
        let mut block = ParameterBlock([0; 16]);
        let (function, storage) = PtffQuery::AvailableFunctions(&mut block).operands();
        // The caller checked facility 28. QAF is its base query.
        unsafe { Self::execute(function, storage) }.then_some(Self(block.0))
    }

    fn query(&self, query: PtffQuery<'_>) -> bool {
        let (function, storage) = query.operands();
        if self.0[usize::from(function / 8)] & (0x80 >> (function % 8)) == 0 {
            return false;
        }
        // QAF advertised the function. The query binds it to its
        // writable, aligned parameter block.
        unsafe { Self::execute(function, storage) }
    }

    fn epoch_difference(&self, multiple_epoch: bool) -> Option<i128> {
        if multiple_epoch {
            // An unwritten QTOUE response must fail the sign-extension check.
            // Hercules advertises this function but leaves its block untouched.
            let mut block = ParameterBlock([0x80; 80]);
            if !self.query(PtffQuery::TodOffsetUserExtended(&mut block)) {
                return None;
            }
            extended_epoch_difference(&block.0)
        } else {
            let mut block = ParameterBlock([0; 32]);
            if !self.query(PtffQuery::TodOffset(&mut block)) {
                return None;
            }
            let difference = i64::from_be_bytes(core::array::from_fn(|index| block.0[24 + index]));
            Some(i128::from(difference))
        }
    }

    unsafe fn execute(function: u8, storage: &mut [u8]) -> bool {
        let condition: u32;
        // The caller checked facility and function availability and
        // passed operands from a typed query. AR1 has no effect
        // in the nucleus home-space addressing mode.
        unsafe {
            asm!(
                "ptff", "ipm {condition}", "srl {condition}, 28",
                in("r0") u64::from(function),
                in("r1") storage.as_mut_ptr(),
                condition = lateout(reg) condition,
                options(nostack),
            );
        }
        condition == 0
    }
}
