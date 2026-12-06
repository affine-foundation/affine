// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

use super::{
    boot::{BootAllocation, PAGE_SIZE},
    pool::{Pool, PoolError},
};
use crate::{hal::zarch::cpu::dat::Permissions, sync::QSpinLock, sys::futex::Futexes};
use crate::{libk::object_ref::ObjectRef, sync::KernelContext};
use affine_uf::{
    address::{PhysAddr, PhysRange},
    status::StatusCode,
};
use core::slice;

/// Sole ownership of the usable extents left after the IPL reservations.
pub struct RootRegions<'ipl> {
    extents: slice::Iter<'ipl, PhysRange>,
}

impl<'ipl> RootRegions<'ipl> {
    /// Each extent must contain complete pages under the caller's exclusive
    /// ownership, transferred permanently to this iterator.
    pub(super) unsafe fn new(extents: &'ipl [PhysRange]) -> Self {
        Self {
            extents: extents.iter(),
        }
    }

    pub fn ranges(&self) -> &[PhysRange] {
        self.extents.as_slice()
    }

    pub fn byte_len(&self) -> u64 {
        self.ranges().iter().map(|range| range.byte_len()).sum()
    }

    #[cfg(feature = "ipl-tests")]
    pub fn with_test_page<T>(
        &mut self,
        test: impl FnOnce(Region) -> (Region, T),
    ) -> T {
        self.with_test_pages(|[page]| {
            let (page, result) = test(page);
            ([page], result)
        })
    }

    #[cfg(feature = "ipl-tests")]
    pub fn with_test_pages<const N: usize, T>(
        &mut self,
        test: impl FnOnce([Region; N]) -> ([Region; N], T),
    ) -> T {
        let extent = self
            .ranges()
            .iter()
            .find(|range| range.byte_len() >= N as u64 * PAGE_SIZE)
            .expect("NO ROOT EXTENT FOR IPL TEST");
        let page = |index| {
            let start = PhysAddr::new(extent.start().get() + index as u64 * PAGE_SIZE);
            PhysRange::from_start_len(start, PAGE_SIZE).unwrap()
        };
        // The exclusive borrow prevents issuing these pages elsewhere.
        let (regions, result) = test(core::array::from_fn(|index| Region::new(page(index))));
        for (index, mut region) in regions.into_iter().enumerate() {
            assert_eq!(
                region.physical(),
                page(index),
                "SCRATCH REGION BACKING CHANGED"
            );
            assert!(region.is_unmapped(), "SCRATCH REGION STILL MAPPED");
        }
        result
    }

    /// The fixture must destroy all of its Region references and mappings
    /// before returning the exclusive range to the IPL owner.
    #[cfg(feature = "ipl-tests")]
    pub unsafe fn with_test_extent(&mut self, test: impl FnOnce(Region)) {
        let extent = self
            .ranges()
            .iter()
            .find(|range| range.byte_len() >= 3 * PAGE_SIZE)
            .expect("NO THREE-PAGE EXTENT FOR IPL TEST");
        let range = PhysRange::from_start_len(extent.start(), 3 * PAGE_SIZE).unwrap();
        test(Region::new(range));
    }
}

impl Iterator for RootRegions<'_> {
    type Item = Region;

    fn next(&mut self) -> Option<Self::Item> {
        self.extents.next().copied().map(Region::new)
    }
}

/// Exclusive physical ownership of one contiguous run of base pages.
#[must_use]
pub struct Region {
    backing: PhysRange,
    incarnation: u64,
    initialized: bool,
    pub(crate) futexes: Futexes,
    pub(super) mappings: QSpinLock<RegionMappings, 2>,
}

impl Region {
    /// Take ownership of a committed IPL allocation filled by the caller.
    /// The storage must be initialized and free of external users or mappings
    /// other than the nucleus's direct aliases.
    pub unsafe fn from_initialized_ipl(allocation: BootAllocation) -> Self {
        let mut region = Self::new(allocation.physical());
        region.mark_initialized();
        region
    }

    fn new(backing: PhysRange) -> Self {
        Self {
            backing,
            incarnation: 0,
            initialized: false,
            futexes: Futexes::new(),
            mappings: QSpinLock::new(RegionMappings::default()),
        }
    }

    pub fn physical(&self) -> PhysRange {
        self.backing
    }

    pub fn share<'a, 'ipl>(
        mut self,
        context: &mut KernelContext<'_>,
        pool: &Pool<'a, 'ipl>,
    ) -> Result<RegionRef<'a, 'ipl>, (PoolError, Self)> {
        self.incarnation = match pool.new_incarnation(context) {
            Ok(incarnation) => incarnation,
            Err(error) => return Err((error, self)),
        };
        ObjectRef::new(context, pool, self)
    }

    pub fn incarnation(&self) -> u64 {
        self.incarnation
    }

    /// Keep the original Region's identity for the lower range. Requires
    /// exclusive ownership, including the absence of hardware mappings.
    pub fn split_at(&mut self, offset: u64, incarnation: u64) -> Option<Self> {
        if !self.is_unmapped()
            || offset == 0
            || offset >= self.backing.byte_len()
            || !offset.is_multiple_of(PAGE_SIZE)
        {
            return None;
        }
        let boundary = PhysAddr::new(self.backing.start().get() + offset);
        let lower = PhysRange::new(self.backing.start(), boundary).ok()?;
        let upper = PhysRange::new(boundary, self.backing.end()).ok()?;
        let mut tail = Self::new(upper);
        tail.incarnation = incarnation;
        tail.initialized = self.initialized;
        self.backing = lower;
        Some(tail)
    }

    /// Consume the upper Region's storage ownership and extend the lower
    /// Region. A rejected merge returns the original reference.
    pub fn merge_upper<'a, 'ipl>(
        &mut self,
        context: &mut KernelContext<'_>,
        mut upper: RegionRef<'a, 'ipl>,
    ) -> Result<(), (StatusCode, RegionRef<'a, 'ipl>)> {
        let Some(right) = upper.get_mut() else {
            return Err((StatusCode::BUSY, upper));
        };
        if !self.is_unmapped() || !right.is_unmapped() {
            return Err((StatusCode::BUSY, upper));
        }
        if self.backing.end() != right.backing.start() {
            return Err((StatusCode::INVALID_ARGUMENT, upper));
        }
        let Ok(joined) = PhysRange::new(self.backing.start(), right.backing.end()) else {
            return Err((StatusCode::INVALID_ARGUMENT, upper));
        };
        let right = upper
            .try_unwrap(context)
            .map_err(|upper| (StatusCode::BUSY, upper))?;
        self.backing = joined;
        self.initialized &= right.initialized;
        Ok(())
    }

    /// Return the original Region if the offset cannot split it.
    pub fn split(mut self, offset: u64) -> Result<(Self, Self), Self> {
        match self.split_at(offset, 0) {
            Some(tail) => Ok((self, tail)),
            None => Err(self),
        }
    }

    pub(super) fn is_unmapped(&mut self) -> bool {
        self.mappings.get_mut().is_empty()
    }

    pub(super) fn initialized(&self) -> bool {
        self.initialized
    }

    pub(super) fn mark_initialized(&mut self) {
        self.initialized = true;
    }
}

pub type RegionRef<'a, 'ipl> = ObjectRef<'a, 'ipl, Region>;

/// Holds initialized Region storage and excludes executable aliases for
/// the lifetime of a device-write binding.
#[must_use]
pub(crate) struct DmaWritePin<'a, 'ipl> {
    region: RegionRef<'a, 'ipl>,
    range: PhysRange,
}

impl<'a, 'ipl> DmaWritePin<'a, 'ipl> {
    pub(crate) fn acquire(
        context: &mut KernelContext<'_>,
        owner: &RegionRef<'a, 'ipl>,
        offset: u64,
        length: u64,
    ) -> Result<Self, StatusCode> {
        let region = owner.get();
        let extent = region.physical();
        let start = extent
            .start()
            .get()
            .checked_add(offset)
            .ok_or(StatusCode::INVALID_ADDRESS)?;
        let range = PhysRange::from_start_len(PhysAddr::new(start), length)
            .map_err(|_| StatusCode::INVALID_ARGUMENT)?;
        if !extent.contains(range) || !region.initialized() {
            return Err(StatusCode::INVALID_ADDRESS);
        }
        region.mappings.with(context, |aliases, _| {
            if aliases.dma_writer || aliases.executable() {
                return Err(StatusCode::BUSY);
            }
            let region = owner.try_clone()?;
            aliases.dma_writer = true;
            Ok(Self { region, range })
        })
    }

    pub(crate) const fn range(&self) -> PhysRange {
        self.range
    }

    /// The caller has excluded further hardware accesses covered by this pin.
    pub(crate) unsafe fn release(self, context: &mut KernelContext<'_>) {
        self.region
            .get()
            .mappings
            .with(context, |aliases, _| aliases.dma_writer = false);
        self.region.release(context, |_, _| {});
    }
}

impl core::fmt::Debug for Region {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        self.backing.fmt(formatter)
    }
}

#[derive(Clone, Copy, Default)]
pub(super) struct RegionMappings {
    readers: usize,
    writers: usize,
    executors: usize,
    dma_writer: bool,
}

impl RegionMappings {
    fn is_empty(self) -> bool {
        self.readers == 0 && self.writers == 0 && self.executors == 0 && !self.dma_writer
    }

    pub(super) fn executable(self) -> bool {
        self.executors != 0
    }

    pub(super) fn without(mut self, permissions: Permissions) -> Self {
        *self.count_mut(permissions) -= 1;
        self
    }

    pub(super) fn permits(self, permissions: Permissions) -> bool {
        match permissions {
            Permissions::ReadWrite => self.executors == 0,
            Permissions::ReadExecute => self.writers == 0 && !self.dma_writer,
            Permissions::ReadOnly => true,
        }
    }

    pub(super) fn with(mut self, permissions: Permissions) -> Option<Self> {
        let count = self.count_mut(permissions);
        *count = count.checked_add(1)?;
        Some(self)
    }

    fn count_mut(&mut self, permissions: Permissions) -> &mut usize {
        match permissions {
            Permissions::ReadOnly => &mut self.readers,
            Permissions::ReadWrite => &mut self.writers,
            Permissions::ReadExecute => &mut self.executors,
        }
    }
}
