// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

//! Physical storage ownership from the ZXFL v4 handoff through early IPL.

use affine_abi::{
    address::{Hhdm, HhdmError, PhysAddr, PhysRange, RangeError, VirtAddr, VirtRange},
    protocol::{
        EcagInfo, MemRegion, MemType, Protocol, ProtocolFlags, ProtocolValidationError, SclpInfo,
        ValidatedProtocol,
    },
};
use affine_messages::{Diagnostic, Record, ids};
use core::{mem::size_of, num::NonZeroUsize};

pub const PAGE_SIZE: u64 = 4096;
pub const ZXFL_LOW_STORAGE_END: u64 = 0x20_0000;
const PREFIX_SIZE: u64 = 8192;
const PREFIX_CEILING: u64 = 1 << 31;
pub(crate) const MAX_EXTENTS: usize = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BootMemoryError {
    Protocol(ProtocolValidationError),
    Address(HhdmError),
    Range(RangeError),
    KernelExtent,
    DatPool,
    LiveStorageUsable(PhysRange),
    NoFreePages,
    ExtentCapacity,
}

impl Diagnostic for BootMemoryError {
    fn record(&self) -> Record {
        match *self {
            Self::Protocol(error) => error.record(),
            Self::Address(error) => error.record(),
            Self::Range(error) => error.record(),
            Self::KernelExtent => ids::AFNMMBT001E,
            Self::DatPool => ids::AFNMMBT002E,
            Self::LiveStorageUsable(range) => {
                ids::AFNMMBT003E(range.start().get(), range.end().get())
            }
            Self::NoFreePages => ids::AFNMMBT004E,
            Self::ExtentCapacity => ids::AFNMMBT005E,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BootAllocError {
    Alignment,
    SizeOverflow,
    Exhausted,
    ExtentCapacity,
    Address(HhdmError),
}

impl Diagnostic for BootAllocError {
    fn record(&self) -> Record {
        match *self {
            Self::Alignment => ids::AFNMMBT006E,
            Self::SizeOverflow => ids::AFNMMBT007E,
            Self::Exhausted => ids::AFNMMBT008E,
            Self::ExtentCapacity => ids::AFNMMBT005E,
            Self::Address(error) => error.record(),
        }
    }
}

/// IPL owns this allocator exclusively. Each allocation moves a run from the
/// free list to the owned list. The entry frame keeps the ledger in place.
pub struct BootMemory<'a> {
    hhdm: Hhdm,
    layout: &'a mut BootMemoryLayout,
}

impl<'a> BootMemory<'a> {
    /// Populate the IPL ledger in place. On failure the ledger is empty.
    pub fn from_ipl(
        layout: &'a mut BootMemoryLayout,
        validated: ValidatedProtocol<'_>,
        map: &[MemRegion],
        handoff: VirtAddr,
        linked_image: VirtRange,
    ) -> Result<Self, BootMemoryError> {
        layout.clear();
        if let Err(error) = layout.populate(validated, map, handoff, linked_image) {
            layout.clear();
            return Err(error);
        }
        Ok(Self {
            hhdm: validated.hhdm(),
            layout,
        })
    }

    /// Allocate from the highest suitable address, preserving lower storage for
    /// callers such as SIGP Set Prefix. The run may end at the ceiling.
    pub fn allocate(
        &mut self,
        pages: NonZeroUsize,
        alignment_pages: NonZeroUsize,
        max_end_exclusive: PhysAddr,
    ) -> Result<BootAllocation, BootAllocError> {
        self.reserve(pages, alignment_pages, max_end_exclusive)
            .map(BootReservation::commit)
    }

    /// Prepare an allocation without editing the ledger. While the
    /// reservation holds the allocator exclusively, the caller may try to
    /// install it. Commit if hardware accepts and can retain the address.
    pub fn reserve(
        &mut self,
        pages: NonZeroUsize,
        alignment_pages: NonZeroUsize,
        max_end_exclusive: PhysAddr,
    ) -> Result<BootReservation<'_>, BootAllocError> {
        if !alignment_pages.get().is_power_of_two() {
            return Err(BootAllocError::Alignment);
        }
        let bytes = page_bytes(pages)?;
        let alignment = page_bytes(alignment_pages)?;
        let free = &self.layout.free;
        let owned = &self.layout.owned;
        let mut capacity_exhausted = false;

        for index in (0..free.len).rev() {
            let extent = free.entries[index];
            let limit = extent.end().min(max_end_exclusive).get();
            let Some(start) = limit.checked_sub(bytes) else {
                continue;
            };
            let start = start & !(alignment - 1);
            if start < extent.start().get() {
                continue;
            }

            // At capacity, an allocation touching the lower edge can still
            // fit without a split or can merge with the adjacent owned run.
            // A usable upper-edge placement is already the first candidate.
            let lower = extent.start().get();
            let lower_edge = (lower != start && lower.is_multiple_of(alignment)).then_some(lower);
            for candidate in [Some(start), lower_edge].into_iter().flatten() {
                let range = physical(candidate, candidate + bytes);
                let virtual_range = self
                    .hhdm
                    .physical_to_virtual(range)
                    .map_err(BootAllocError::Address)?;
                let splits_extent = range.start() != extent.start() && range.end() != extent.end();
                if splits_extent && free.len == MAX_EXTENTS {
                    capacity_exhausted = true;
                    continue;
                }
                let Ok(insertion) = owned.insertion(range) else {
                    capacity_exhausted = true;
                    continue;
                };
                return Ok(BootReservation {
                    layout: self.layout,
                    free_index: index,
                    insertion,
                    allocation: BootAllocation {
                        physical: range,
                        virtual_range,
                    },
                });
            }
        }

        if capacity_exhausted {
            Err(BootAllocError::ExtentCapacity)
        } else {
            Err(BootAllocError::Exhausted)
        }
    }

    pub fn layout(&self) -> &BootMemoryLayout {
        self.layout
    }

    pub(super) fn hhdm(&self) -> Hhdm {
        self.hhdm
    }

    pub fn finish(self) -> &'a BootMemoryLayout {
        self.layout
    }

    /// Reserve bitmap storage, then transfer the lowest complete pages into
    /// the runtime Pool. The pool contains z/Architecture control objects
    /// whose origins are restricted to the 31-bit real-address region. The
    /// rest of the free ledger belongs to root regions.
    pub(super) fn finish_with_pool(
        mut self,
        pages: NonZeroUsize,
        bitmap_pages: NonZeroUsize,
    ) -> Result<(&'a BootMemoryLayout, BootAllocation), BootAllocError> {
        let pool_bytes = page_bytes(pages)?;
        let needed = pool_bytes
            .checked_add(page_bytes(bitmap_pages)?)
            .ok_or(BootAllocError::SizeOverflow)?;
        if self.layout.free_bytes() < needed {
            return Err(BootAllocError::Exhausted);
        }
        let bitmap = self.allocate(
            bitmap_pages,
            NonZeroUsize::MIN,
            PhysAddr::new(self.hhdm.physical_coverage_end()),
        )?;
        self.layout.reserve_pool(pool_bytes);
        Ok((self.finish(), bitmap))
    }
}

#[must_use]
pub struct BootReservation<'a> {
    layout: &'a mut BootMemoryLayout,
    free_index: usize,
    insertion: ExtentInsertion,
    allocation: BootAllocation,
}

impl BootReservation<'_> {
    pub fn allocation(&self) -> &BootAllocation {
        &self.allocation
    }

    pub fn commit(self) -> BootAllocation {
        self.layout.owned.apply_insertion(self.insertion);
        self.layout
            .free
            .remove_run(self.free_index, self.allocation.physical);
        self.allocation
    }
}

#[must_use]
#[derive(Debug)]
pub struct BootAllocation {
    physical: PhysRange,
    virtual_range: VirtRange,
}

impl BootAllocation {
    pub const fn physical(&self) -> PhysRange {
        self.physical
    }

    pub const fn virtual_range(&self) -> VirtRange {
        self.virtual_range
    }
}

pub struct BootMemoryLayout {
    free: Extents,
    owned: Extents,
    pool: Extents,
}

impl BootMemoryLayout {
    pub const EMPTY: Self = Self {
        free: Extents::new(),
        owned: Extents::new(),
        pool: Extents::new(),
    };

    fn clear(&mut self) {
        self.free.len = 0;
        self.owned.len = 0;
        self.pool.len = 0;
    }

    fn populate(
        &mut self,
        validated: ValidatedProtocol<'_>,
        map: &[MemRegion],
        handoff: VirtAddr,
        linked_image: VirtRange,
    ) -> Result<(), BootMemoryError> {
        validated
            .validate_memory_map(map)
            .map_err(BootMemoryError::Protocol)?;
        let protocol = validated.protocol();
        let hhdm = validated.hhdm();
        let linked_image = hhdm
            .virtual_to_physical(linked_image)
            .map_err(BootMemoryError::Address)?;
        let kernel_image = validated.kernel_image();
        if !kernel_image.contains(linked_image) || kernel_image.start() != linked_image.start() {
            return Err(BootMemoryError::KernelExtent);
        }

        // ZXFL v4 places the BSP prefix first in its dynamic DAT pool.
        let lowcore = protocol.lowcore_phys;
        let pool_end = protocol.pgtbl_pool_end;
        if lowcore < kernel_image.end().get()
            || lowcore >= PREFIX_CEILING
            || !pool_end.is_multiple_of(PAGE_SIZE)
            || !pool_end
                .checked_sub(lowcore)
                .is_some_and(|len| len >= PREFIX_SIZE)
        {
            return Err(BootMemoryError::DatPool);
        }
        let dat_pool = physical(lowcore, pool_end);

        for region in map {
            let range = map_range(region);
            if region.kind == MemType::USABLE {
                self.free
                    .insert(range)
                    .map_err(|()| BootMemoryError::ExtentCapacity)?;
            } else {
                reserve_pages(&mut self.owned, range)?;
            }
        }

        self.reserve_live(physical(0, ZXFL_LOW_STORAGE_END))?;
        self.reserve_live(kernel_image)?;
        self.reserve_live(dat_pool)?;
        self.reserve_live(virtual_storage::<Protocol>(hhdm, handoff)?)?;
        self.reserve_live(validated.memory_map_storage())?;
        if let Some(command_line) = validated.command_line() {
            self.reserve_live(command_line)?;
        }
        if protocol.flags.contains(ProtocolFlags::SCLP) {
            self.reserve_live(virtual_storage::<SclpInfo>(
                hhdm,
                VirtAddr::new(protocol.sclp_info_addr),
            )?)?;
        }
        if protocol.flags.contains(ProtocolFlags::ECAG) {
            self.reserve_live(virtual_storage::<EcagInfo>(
                hhdm,
                VirtAddr::new(protocol.ecag_info_addr),
            )?)?;
        }
        for module in protocol.modules().map_err(BootMemoryError::Protocol)? {
            let range =
                PhysRange::from_start_len(PhysAddr::new(module.phys_start), module.size_bytes)
                    .map_err(BootMemoryError::Range)?;
            self.reserve_live(range)?;
        }

        check_loader_coverage(map, dat_pool)?;

        // Adjacent usable records are already coalesced. Round inwards so a
        // page with any reserved byte or hole can never enter the free list.
        self.free.retain_complete_pages();
        if self.free.as_slice().is_empty() {
            return Err(BootMemoryError::NoFreePages);
        }
        Ok(())
    }

    fn reserve_live(&mut self, range: PhysRange) -> Result<(), BootMemoryError> {
        if let Some(usable) = self
            .free
            .as_slice()
            .iter()
            .find(|usable| usable.overlaps(range))
        {
            return Err(BootMemoryError::LiveStorageUsable(physical(
                range.start().max(usable.start()).get(),
                range.end().min(usable.end()).get(),
            )));
        }
        reserve_pages(&mut self.owned, range)
    }

    pub fn free_ranges(&self) -> &[PhysRange] {
        self.free.as_slice()
    }

    pub(super) fn pool_ranges(&self) -> &[PhysRange] {
        self.pool.as_slice()
    }

    pub fn free_bytes(&self) -> u64 {
        self.free_ranges()
            .iter()
            .map(|range| range.byte_len())
            .sum()
    }

    // The caller checked the total before allocating the bitmap. Removing
    // from the lower edge can never increase the number of extents.
    fn reserve_pool(&mut self, mut bytes: u64) {
        while bytes != 0 {
            let index = 0;
            let extent = self.free.entries[index];
            let len = extent.byte_len().min(bytes);
            let range = physical(extent.start().get(), extent.start().get() + len);
            self.pool.entries[self.pool.len] = range;
            self.pool.len += 1;
            self.free.remove_run(index, range);
            bytes -= len;
        }
    }

    pub fn owned_ranges(&self) -> &[PhysRange] {
        self.owned.as_slice()
    }
}

/// Sorted disjoint ranges, with touching ranges coalesced.
struct Extents {
    entries: [PhysRange; MAX_EXTENTS],
    len: usize,
}

struct ExtentInsertion {
    first: usize,
    past: usize,
    merged: PhysRange,
}

impl Extents {
    const fn new() -> Self {
        Self {
            entries: [physical(0, 1); MAX_EXTENTS],
            len: 0,
        }
    }

    fn as_slice(&self) -> &[PhysRange] {
        &self.entries[..self.len]
    }

    /// Failure leaves the list unchanged.
    fn insert(&mut self, range: PhysRange) -> Result<(), ()> {
        let insertion = self.insertion(range)?;
        self.apply_insertion(insertion);
        Ok(())
    }

    fn insertion(&self, range: PhysRange) -> Result<ExtentInsertion, ()> {
        let first = self
            .as_slice()
            .partition_point(|entry| entry.end() < range.start());
        let count = self.as_slice()[first..].partition_point(|entry| entry.start() <= range.end());
        let past = first + count;
        let new_len = self.len + 1 - count;
        if new_len > MAX_EXTENTS {
            return Err(());
        }
        let merged = if count == 0 {
            range
        } else {
            physical(
                self.entries[first].start().min(range.start()).get(),
                self.entries[past - 1].end().max(range.end()).get(),
            )
        };
        Ok(ExtentInsertion {
            first,
            past,
            merged,
        })
    }

    fn apply_insertion(&mut self, insertion: ExtentInsertion) {
        let ExtentInsertion {
            first,
            past,
            merged,
        } = insertion;
        self.entries.copy_within(past..self.len, first + 1);
        self.entries[first] = merged;
        self.len = self.len + 1 - (past - first);
    }

    fn retain_complete_pages(&mut self) {
        let mut count = 0;
        for index in 0..self.len {
            let range = self.entries[index];
            let Some(start) = range.start().get().checked_next_multiple_of(PAGE_SIZE) else {
                continue;
            };
            let end = range.end().get() & !(PAGE_SIZE - 1);
            if start < end {
                self.entries[count] = physical(start, end);
                count += 1;
            }
        }
        self.len = count;
    }

    /// Caller has checked containment and available space for a split.
    fn remove_run(&mut self, index: usize, run: PhysRange) {
        let extent = self.entries[index];
        let left = PhysRange::new(extent.start(), run.start()).ok();
        let right = PhysRange::new(run.end(), extent.end()).ok();
        match (left, right) {
            (Some(left), Some(right)) => {
                self.entries.copy_within(index + 1..self.len, index + 2);
                self.entries[index] = left;
                self.entries[index + 1] = right;
                self.len += 1;
            }
            (Some(rest), None) | (None, Some(rest)) => self.entries[index] = rest,
            (None, None) => {
                self.entries.copy_within(index + 1..self.len, index);
                self.len -= 1;
            }
        }
    }
}

const fn physical(start: u64, end: u64) -> PhysRange {
    match PhysRange::new(PhysAddr::new(start), PhysAddr::new(end)) {
        Ok(range) => range,
        Err(_) => panic!("INVALID INTERNAL BOOT EXTENT"),
    }
}

fn check_loader_coverage(map: &[MemRegion], pool: PhysRange) -> Result<(), BootMemoryError> {
    let mut cursor = pool.start();
    while cursor < pool.end() {
        let Some(region) = map.iter().find(|region| {
            region.kind == MemType::LOADER
                && region.base <= cursor.get()
                && cursor.get() < region.base + region.length
        }) else {
            return Err(BootMemoryError::DatPool);
        };
        cursor = PhysAddr::new(region.base + region.length);
    }
    Ok(())
}

fn map_range(region: &MemRegion) -> PhysRange {
    // The IPL map validator checked that each entry is nonempty and fits.
    physical(region.base, region.base + region.length)
}

fn virtual_storage<T>(hhdm: Hhdm, address: VirtAddr) -> Result<PhysRange, BootMemoryError> {
    let range = VirtRange::from_start_len(address, size_of::<T>() as u64)
        .map_err(BootMemoryError::Range)?;
    hhdm.virtual_to_physical(range)
        .map_err(BootMemoryError::Address)
}

fn reserve_pages(owned: &mut Extents, range: PhysRange) -> Result<(), BootMemoryError> {
    let start = range.start().get() & !(PAGE_SIZE - 1);
    let end = range
        .end()
        .get()
        .checked_next_multiple_of(PAGE_SIZE)
        .ok_or(BootMemoryError::Range(RangeError::Overflow))?;
    owned
        .insert(physical(start, end))
        .map_err(|()| BootMemoryError::ExtentCapacity)
}

fn page_bytes(pages: NonZeroUsize) -> Result<u64, BootAllocError> {
    (pages.get() as u64)
        .checked_mul(PAGE_SIZE)
        .ok_or(BootAllocError::SizeOverflow)
}

#[cfg(feature = "ipl-tests")]
#[path = "../../tests/ipl/boot_memory.rs"]
pub mod ipl_tests;
