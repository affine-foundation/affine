// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

use affine_messages::{Diagnostic, Record, ids};

#[repr(transparent)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PhysAddr(u64);

impl PhysAddr {
    pub const fn new(value: u64) -> Self {
        Self(value)
    }

    pub const fn get(self) -> u64 {
        self.0
    }
}

#[repr(transparent)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct VirtAddr(u64);

impl VirtAddr {
    pub const fn new(value: u64) -> Self {
        Self(value)
    }

    pub const fn get(self) -> u64 {
        self.0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RangeError {
    Empty,
    Reversed,
    Overflow,
}

impl Diagnostic for RangeError {
    fn record(&self) -> Record {
        match *self {
            Self::Empty => ids::AFNMMHD005E,
            Self::Reversed => ids::AFNMMHD006E,
            Self::Overflow => ids::AFNMMHD007E,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PhysRange {
    start: PhysAddr,
    end: PhysAddr,
}

impl PhysRange {
    pub const fn new(start: PhysAddr, end: PhysAddr) -> Result<Self, RangeError> {
        if start.get() < end.get() {
            Ok(Self { start, end })
        } else if start.get() == end.get() {
            Err(RangeError::Empty)
        } else {
            Err(RangeError::Reversed)
        }
    }

    pub const fn from_start_len(start: PhysAddr, length: u64) -> Result<Self, RangeError> {
        if length == 0 {
            return Err(RangeError::Empty);
        }
        let Some(end) = start.get().checked_add(length) else {
            return Err(RangeError::Overflow);
        };
        Self::new(start, PhysAddr::new(end))
    }

    pub const fn start(self) -> PhysAddr {
        self.start
    }

    pub const fn end(self) -> PhysAddr {
        self.end
    }

    pub const fn byte_len(self) -> u64 {
        self.end.get() - self.start.get()
    }

    pub const fn contains(self, other: Self) -> bool {
        self.start.get() <= other.start.get() && other.end.get() <= self.end.get()
    }

    pub const fn overlaps(self, other: Self) -> bool {
        self.start.get() < other.end.get() && other.start.get() < self.end.get()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VirtRange {
    start: VirtAddr,
    end: VirtAddr,
}

impl VirtRange {
    pub const fn new(start: VirtAddr, end: VirtAddr) -> Result<Self, RangeError> {
        if start.get() < end.get() {
            Ok(Self { start, end })
        } else if start.get() == end.get() {
            Err(RangeError::Empty)
        } else {
            Err(RangeError::Reversed)
        }
    }

    pub const fn from_start_len(start: VirtAddr, length: u64) -> Result<Self, RangeError> {
        if length == 0 {
            return Err(RangeError::Empty);
        }
        let Some(end) = start.get().checked_add(length) else {
            return Err(RangeError::Overflow);
        };
        Self::new(start, VirtAddr::new(end))
    }

    pub const fn start(self) -> VirtAddr {
        self.start
    }

    pub const fn end(self) -> VirtAddr {
        self.end
    }

    pub const fn byte_len(self) -> u64 {
        self.end.get() - self.start.get()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HhdmError {
    InvalidCoverage,
    OutsideCoverage,
    OutsideWindow,
    AddressOverflow,
    InvalidRange(RangeError),
}

impl Diagnostic for HhdmError {
    fn record(&self) -> Record {
        match *self {
            Self::InvalidCoverage => ids::AFNMMHD001E,
            Self::OutsideCoverage => ids::AFNMMHD002E,
            Self::OutsideWindow => ids::AFNMMHD003E,
            Self::AddressOverflow => ids::AFNMMHD004E,
            Self::InvalidRange(error) => error.record(),
        }
    }
}

/// A linear physical-to-virtual mapping with a finite physical coverage.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Hhdm {
    offset: u64,
    physical_coverage_end: u64,
    virtual_coverage_end: u64,
}

impl Hhdm {
    pub const fn new(offset: u64, physical_coverage_end: u64) -> Result<Self, HhdmError> {
        if physical_coverage_end == 0 {
            return Err(HhdmError::InvalidCoverage);
        }
        let Some(virtual_coverage_end) = offset.checked_add(physical_coverage_end) else {
            return Err(HhdmError::AddressOverflow);
        };
        Ok(Self {
            offset,
            physical_coverage_end,
            virtual_coverage_end,
        })
    }

    pub const fn offset(self) -> u64 {
        self.offset
    }

    pub const fn physical_coverage_end(self) -> u64 {
        self.physical_coverage_end
    }

    pub const fn physical_to_virtual(self, range: PhysRange) -> Result<VirtRange, HhdmError> {
        if range.end().get() > self.physical_coverage_end {
            return Err(HhdmError::OutsideCoverage);
        }
        let Some(start) = self.offset.checked_add(range.start().get()) else {
            return Err(HhdmError::AddressOverflow);
        };
        let Some(end) = self.offset.checked_add(range.end().get()) else {
            return Err(HhdmError::AddressOverflow);
        };
        match VirtRange::new(VirtAddr::new(start), VirtAddr::new(end)) {
            Ok(virtual_range) => Ok(virtual_range),
            Err(error) => Err(HhdmError::InvalidRange(error)),
        }
    }

    pub const fn virtual_to_physical(self, range: VirtRange) -> Result<PhysRange, HhdmError> {
        if range.start().get() < self.offset || range.end().get() > self.virtual_coverage_end {
            return Err(HhdmError::OutsideWindow);
        }
        let start = range.start().get() - self.offset;
        let end = range.end().get() - self.offset;
        match PhysRange::new(PhysAddr::new(start), PhysAddr::new(end)) {
            Ok(physical_range) => Ok(physical_range),
            Err(error) => Err(HhdmError::InvalidRange(error)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Hhdm, HhdmError, PhysAddr, PhysRange, RangeError, VirtAddr, VirtRange};

    #[test]
    fn physical_ranges_reject_empty_reversed_and_overflowing_extents() {
        assert_eq!(
            PhysRange::new(PhysAddr::new(4), PhysAddr::new(4)),
            Err(RangeError::Empty)
        );
        assert_eq!(
            PhysRange::new(PhysAddr::new(5), PhysAddr::new(4)),
            Err(RangeError::Reversed)
        );
        assert_eq!(
            PhysRange::from_start_len(PhysAddr::new(u64::MAX - 3), 8),
            Err(RangeError::Overflow)
        );
    }

    #[test]
    fn ranges_use_half_open_containment_and_overlap() {
        let outer = PhysRange::from_start_len(PhysAddr::new(0x1000), 0x2000).unwrap();
        let inner = PhysRange::from_start_len(PhysAddr::new(0x2000), 0x1000).unwrap();
        let adjacent = PhysRange::from_start_len(PhysAddr::new(0x3000), 0x1000).unwrap();

        assert!(outer.contains(inner));
        assert!(outer.overlaps(inner));
        assert!(!outer.overlaps(adjacent));
    }

    #[test]
    fn hhdm_translates_only_ranges_inside_coverage() {
        let hhdm = Hhdm::new(0xFFFF_8000_0000_0000, 0x4000).unwrap();
        let physical = PhysRange::from_start_len(PhysAddr::new(0x1000), 0x100).unwrap();
        let virtual_range = hhdm.physical_to_virtual(physical).unwrap();

        assert_eq!(virtual_range.start(), VirtAddr::new(0xFFFF_8000_0000_1000));
        assert_eq!(hhdm.virtual_to_physical(virtual_range), Ok(physical));

        let outside = PhysRange::from_start_len(PhysAddr::new(0x3FFF), 2).unwrap();
        assert_eq!(
            hhdm.physical_to_virtual(outside),
            Err(HhdmError::OutsideCoverage)
        );
    }

    #[test]
    fn virtual_ranges_reject_wraparound() {
        assert_eq!(
            VirtRange::from_start_len(VirtAddr::new(u64::MAX - 1), 4),
            Err(RangeError::Overflow)
        );
    }
}
