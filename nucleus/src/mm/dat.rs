// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

use crate::{
    hal::zarch::{
        config::CONFIG_NR_CPUS,
        cpu::{
            ctlreg::{Asce, Cr0, Cr1, Cr13},
            dat::{self, Entry, InvalidationScope, Level, PAGE_BYTES},
            facility::Facility,
            inventory::{CPUS, LogicalCpuId},
            irq, serialize_execution,
            uaccess::{self, Direction},
        },
    },
    libk::object_ref::{ObjectRef, RetiredRef},
    sync::{KernelContext, QSpinLock},
    sys::panic::terminate,
};
use affine_uf::{
    address::{Hhdm, PhysAddr, PhysRange, VirtAddr, VirtRange},
    status::StatusCode,
};
use affine_messages::{Diagnostic, Record, ids};
use core::{
    num::{NonZeroU64, NonZeroUsize},
    ptr::{self, NonNull},
    sync::atomic::{AtomicBool, AtomicU16, AtomicU64, AtomicUsize, Ordering},
};
use intrusive_collections::LinkedListAtomicLink;

use super::{
    frames::{FrameAllocator, FrameRun},
    lineage::{AdmissionError, Lineage, MappingUse, PublishedUse},
    pool::{Pool, PoolError, PoolId},
    region::{Region, RegionMappings, RegionRef},
};

mod quiesce;
mod successor;
pub(crate) use quiesce::{LIVE_EDIT_PURGE_PASS_LIMIT, SpaceQuiesce};
pub(super) use quiesce::RetirementQueue;
use quiesce::{Attachment, EditState, TranslationPurge};
use successor::RootVersion;

#[cfg(feature = "ipl-tests")]
use crate::ipl_tests::budget_timing::{Phase, Probe};

pub use crate::hal::zarch::cpu::dat::{Granule, Permissions};
pub use crate::hal::zarch::cpu::uaccess::AccessFault;

pub const UNMAP_BATCH_STEPS: u64 = 16;

// Bound the number of mapping releases between timer checks.
const UNMAP_GROUP_PAGES: usize = 4;

const SPACE_EDIT_RANK: u8 = 1;
const REGION_MAPPING_RANK: u8 = 2;
const DIRECT_MAP_RANK: u8 = 3;
const PAGE_TABLE_BYTES: usize = Level::Page.entries() * size_of::<AtomicU64>();
const PRIVATE_PAGE_TABLE_BYTES: usize =
    PAGE_TABLE_BYTES + Level::Page.entries() * size_of::<Option<RegionMapping<'_, '_>>>();
const PRIVATE_PAGE_TABLE_PAGES: usize = PRIVATE_PAGE_TABLE_BYTES.div_ceil(PAGE_BYTES as usize);

#[derive(Clone, Copy)]
enum DirectMapAdmission {
    Wait,
    Try,
}

#[cfg(feature = "ipl-tests")]
pub const PRIVATE_PAGE_TABLE_CHARGE: u64 = PRIVATE_PAGE_TABLE_PAGES as u64 * PAGE_BYTES;

struct RegionMapping<'a, 'ipl> {
    owner: RegionRef<'a, 'ipl>,
    physical: PhysRange,
    authority: Option<NonNull<MappingUse>>,
}

/// An invalid leaf with any missing tables reserved. Publication consumes
/// the lease while its Space edit lock and Region alias lock are held.
pub(crate) struct LeafCommit<'scope, 'a, 'ipl> {
    space: &'scope AddressSpace<'a, 'ipl>,
    address: VirtAddr,
    entry: Entry,
    branch: &'scope [Table],
    region: &'scope mut Option<RegionMapping<'a, 'ipl>>,
}

pub(crate) struct PublishedLeaf(());

impl LeafCommit<'_, '_, '_> {
    fn publish(self) -> PublishedLeaf {
        let bottom = *self.branch.last().unwrap();
        let index = bottom.level.index(self.address);
        if self.region.is_some() {
            // The unpublished leaf's software slot takes its Region pin.
            unsafe { self.space.dat.region_slot(bottom, index).write(self.region.take()) };
        }
        // Publish the private branch bottom-up. If the tables already exist,
        // the aligned leaf store is the only publication (PoP 3-69 to 3-70).
        self.space.dat.store(bottom, index, self.entry);
        for pair in self.branch.windows(2).rev() {
            let parent = pair[0];
            let child = pair[1];
            self.space.dat.store(
                parent,
                parent.level.index(self.address),
                parent.level.table(child.origin),
            );
        }
        serialize_execution();
        PublishedLeaf(())
    }

    pub(crate) fn publish_if<E: From<DatError>, const HELD: u8>(
        self,
        context: &mut KernelContext<'_, HELD>,
        authorize: impl FnOnce() -> Result<(), E>,
    ) -> Result<PublishedLeaf, E> {
        self.space
            .frames
            .try_publication_barrier(context, || {
                authorize()?;
                Ok(self.publish())
            })
            .ok_or(DatError::EditContended)?
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Root {
    Segment,
    RegionThird,
    RegionSecond,
    RegionFirst,
}

impl Root {
    const fn level(self) -> Level {
        match self {
            Self::Segment => Level::Segment,
            Self::RegionThird => Level::RegionThird,
            Self::RegionSecond => Level::RegionSecond,
            Self::RegionFirst => Level::RegionFirst,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DatError {
    Address,
    Conflict,
    Unmapped,
    WrongAllocator,
    UnsupportedGranule,
    ExecuteProtectionUnavailable,
    InvalidationUnavailable,
    Allocation(PoolError),
    FrameOwnership(PhysAddr),
    DirectMapping(PhysAddr),
    TablePath(VirtAddr),
    MappingPermissions,
    MappingLimit,
    EditContended,
    RegionBusy,
    RegionUninitialized,
    BackingMismatch,
    BackingChanged,
    Revoked,
    InvalidHandle,
}

impl From<AdmissionError> for DatError {
    fn from(error: AdmissionError) -> Self {
        match error {
            AdmissionError::Pool(error) => Self::Allocation(error),
            AdmissionError::Revoked => Self::Revoked,
        }
    }
}

impl From<PoolError> for DatError {
    fn from(error: PoolError) -> Self {
        Self::Allocation(error)
    }
}

impl From<DatError> for StatusCode {
    fn from(error: DatError) -> Self {
        match error {
            DatError::BackingMismatch => Self::INVALID_ARGUMENT,
            DatError::BackingChanged => Self::VALUE_CHANGED,
            DatError::Revoked => Self::CAP_REVOKED,
            DatError::Address | DatError::Unmapped => Self::INVALID_ADDRESS,
            DatError::Conflict => Self::ADDRESS_CONFLICT,
            DatError::UnsupportedGranule
            | DatError::ExecuteProtectionUnavailable
            | DatError::InvalidationUnavailable => Self::UNSUPPORTED,
            DatError::Allocation(error) => error.into(),
            DatError::MappingPermissions | DatError::EditContended | DatError::RegionBusy => Self::BUSY,
            DatError::RegionUninitialized => Self::NOT_QUIESCENT,
            DatError::MappingLimit => Self::LIMIT_EXCEEDED,
            DatError::InvalidHandle => Self::INVALID_HANDLE,
            _ => Self::INTERNAL_FAILURE,
        }
    }
}

impl Diagnostic for DatError {
    fn record(&self) -> Record {
        match *self {
            Self::Address => ids::AFNMMDT001E,
            Self::Conflict => ids::AFNMMDT002E,
            Self::Unmapped => ids::AFNMMDT003E,
            Self::WrongAllocator => ids::AFNMMDT004E,
            Self::UnsupportedGranule => ids::AFNMMDT005E,
            Self::ExecuteProtectionUnavailable => ids::AFNMMDT006E,
            Self::InvalidationUnavailable => ids::AFNMMDT007E,
            Self::FrameOwnership(address) => ids::AFNMMDT008C(address.get()),
            Self::DirectMapping(address) => ids::AFNMMDT009C(address.get()),
            Self::TablePath(address) => ids::AFNMMDT010C(address.get()),
            Self::MappingPermissions => ids::AFNMMDT015E,
            Self::MappingLimit => ids::AFNMMDT016E,
            Self::EditContended | Self::RegionBusy => ids::AFNMMDT017E,
            Self::RegionUninitialized => ids::AFNMMDT018E,
            Self::BackingMismatch => ids::AFNMMDT019E,
            Self::BackingChanged => ids::AFNMMDT020E,
            Self::Revoked => ids::AFNMMDT021E,
            Self::InvalidHandle => ids::AFNMMDT017E,
            Self::Allocation(error) => error.record(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UserCopyError {
    Address,
    FacilityUnavailable,
    Activation(DatError),
    Fault {
        address: VirtAddr,
        copied: usize,
        cause: AccessFault,
    },
}

impl Diagnostic for UserCopyError {
    fn record(&self) -> Record {
        match *self {
            Self::Address => ids::AFNMMDT011E,
            Self::FacilityUnavailable => ids::AFNMMDT012E,
            Self::Activation(error) => error.record(),
            Self::Fault {
                address,
                copied,
                cause,
            } => match cause {
                AccessFault::Protection => ids::AFNMMDT013E(address.get(), copied as u64),
                AccessFault::Translation => ids::AFNMMDT014E(address.get(), copied as u64),
            },
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Mapping {
    pub base: VirtAddr,
    pub physical: PhysAddr,
    pub granule: Granule,
    pub writable: bool,
    pub executable: bool,
}

/// Mechanisms backed by the shared IPL home-space tables.
pub struct Dat {
    home: Asce,
    hhdm: Hhdm,
    iep: bool,
    edat: bool,
    direct_map: QSpinLock<(), DIRECT_MAP_RANK>,
}

impl Dat {
    pub unsafe fn from_ipl(hhdm: Hhdm) -> Self {
        let cr0 = unsafe { Cr0::read() };
        Self {
            home: unsafe { Cr13::read() }.0,
            hhdm,
            iep: cr0.inst_exec_prot_enablement_ctl(),
            edat: cr0.edat_enablement_control(),
            direct_map: QSpinLock::new(()),
        }
    }

    pub fn new_space<'a, 'ipl>(
        &'a self,
        pool: &Pool<'a, 'ipl>,
        context: &mut KernelContext<'_>,
        root: Root,
    ) -> Result<AddressSpace<'a, 'ipl>, DatError> {
        if !context.cpu().facilities.has(Facility::DatEnhancement) {
            return Err(DatError::InvalidationUnavailable);
        }
        let frames = pool.allocator();
        let incarnation = NonZeroU64::new(pool.new_incarnation(context)?)
            .ok_or(PoolError::IncarnationLimit)?;
        // The borrowed Pool pins its descriptor until this root charge is installed.
        let root = unsafe { self.allocate_table(frames, pool.id(), context, root.level(), true) }?;
        Ok(AddressSpace {
            dat: self,
            frames,
            pool: pool.id(),
            incarnation,
            root_level: root.level,
            roots: [RootVersion::new(root.origin), RootVersion::new(PhysAddr::new(0))],
            current_root: AtomicBool::new(false),
            linkage_roots: AtomicUsize::new(0),
            quiescing: AtomicBool::new(false),
            edit: QSpinLock::new(EditState::new()),
            retirement_link: LinkedListAtomicLink::new(),
            published: AtomicBool::new(false),
            segment_leaves: 0,
            region_leaves: 0,
        })
    }

    pub fn new_space_ref<'a, 'ipl>(
        &'a self,
        pool: &Pool<'a, 'ipl>,
        context: &mut KernelContext<'_>,
        root: Root,
    ) -> Result<SpaceRef<'a, 'ipl>, DatError> {
        ObjectRef::try_new_with(context, pool, |context| self.new_space(pool, context, root))
            .map(SpaceRef)
    }

    pub fn new_space_owner<'a, 'ipl>(
        &'a self,
        pool: &Pool<'a, 'ipl>,
        context: &mut KernelContext<'_>,
        root: Root,
    ) -> Result<SpaceOwner<'a, 'ipl>, DatError> {
        self.new_space_ref(pool, context, root).map(SpaceOwner)
    }

    pub fn allocate<'a, 'ipl>(
        &self,
        frames: &'a FrameAllocator<'ipl>,
        context: &mut KernelContext<'_>,
        granule: Granule,
    ) -> Result<Backing<'a, 'ipl>, DatError> {
        let pages = match granule {
            Granule::Page => NonZeroUsize::MIN,
            Granule::Segment => const { NonZeroUsize::new(1 << 8).unwrap() },
            Granule::Region => const { NonZeroUsize::new(1 << 19).unwrap() },
        };
        let run = frames.allocate(
            context,
            pages,
            pages,
            PhysAddr::new(self.hhdm.physical_coverage_end()),
        )?;
        // This run is exclusively owned and maps ordinary direct-mapped RAM.
        unsafe {
            ptr::write_bytes(
                run.virtual_range().start().get() as *mut u8,
                0,
                granule.bytes() as usize,
            )
        };
        Ok(Backing { run, granule })
    }

    pub fn boot_mapping(
        &self,
        context: &mut KernelContext<'_>,
        address: VirtAddr,
    ) -> Option<Mapping> {
        self.direct_map.with(context, |_, _| {
            self.lookup(self.home_table(), address)
                .map(|slot| slot.mapping(address, !self.iep || slot.entry.executable()))
        })
    }

    pub(crate) fn futex_word(&self, region: &Region, offset: u64) -> Result<VirtAddr, StatusCode> {
        const BYTES: u64 = size_of::<u64>() as u64;
        if !region.initialized() {
            return Err(StatusCode::NOT_QUIESCENT);
        }
        let span = region.physical();
        if !offset.is_multiple_of(BYTES)
            || offset
                .checked_add(BYTES)
                .is_none_or(|end| end > span.byte_len())
        {
            return Err(StatusCode::INVALID_ADDRESS);
        }
        let start = PhysAddr::new(span.start().get() + offset);
        let word =
            PhysRange::from_start_len(start, BYTES).map_err(|_| StatusCode::INVALID_ADDRESS)?;
        self.hhdm
            .physical_to_virtual(word)
            .map(|range| range.start())
            .map_err(|_| StatusCode::INVALID_ADDRESS)
    }

    /// Populate an unmapped Region page and zero the rest before publication.
    pub fn initialize_region_page(
        &self,
        region: &mut Region,
        contents: &[u8],
    ) -> Result<(), DatError> {
        let physical = region.physical();
        if physical.byte_len() != PAGE_BYTES || contents.len() > PAGE_BYTES as usize {
            return Err(DatError::Address);
        }
        if !region.is_unmapped() {
            return Err(DatError::RegionBusy);
        }
        let range = self
            .hhdm
            .physical_to_virtual(physical)
            .map_err(|_| DatError::Address)?;
        let destination = range.start().get() as *mut u8;
        // The sole Region owner provides writable, direct-mapped storage.
        unsafe {
            ptr::copy_nonoverlapping(contents.as_ptr(), destination, contents.len());
            destination
                .add(contents.len())
                .write_bytes(0, PAGE_BYTES as usize - contents.len());
        }
        region.mark_initialized();
        Ok(())
    }

    pub fn has_execute_protection(&self) -> bool {
        self.iep
    }

    fn home_table(&self) -> Table {
        Table {
            origin: PhysAddr::new(self.home.origin() * PAGE_BYTES),
            level: Level::RegionFirst,
        }
    }

    /// The Pool must stay pinned until a frame charge has been installed.
    unsafe fn allocate_table<const HELD: u8>(
        &self,
        frames: &FrameAllocator<'_>,
        pool: PoolId,
        context: &mut KernelContext<'_, HELD>,
        level: Level,
        private: bool,
    ) -> Result<Table, DatError> {
        let pages = table_pages(level, private);
        let alignment = if level == Level::Page {
            NonZeroUsize::MIN
        } else {
            pages
        };
        let run = unsafe {
            frames.allocate_in(
                context,
                pool,
                pages,
                alignment,
                PhysAddr::new(self.hhdm.physical_coverage_end()),
            )
        }?;
        let table = Table {
            origin: run.physical().start(),
            level,
        };
        for index in 0..level.entries() {
            self.store(table, index, level.invalid());
        }
        if private && level == Level::Page {
            for index in 0..level.entries() {
                // The hardware page table occupies the first 2 KiB.
                unsafe { self.region_slot(table, index).write(None) };
            }
        }
        // An allocated table stays reserved while an address space or
        // parent entry owns it. Reclamation reconstructs its unique lease.
        Ok(table)
    }

    fn entries(&self, table: Table) -> &[AtomicU64] {
        let start = self.hhdm.offset() + table.origin.get();
        // Tables are either owned frame runs, or immutable-location loader
        // tables. Their backing stays live for this walk.
        unsafe { core::slice::from_raw_parts(start as *const AtomicU64, table.level.entries()) }
    }

    fn load(&self, table: Table, index: usize) -> Entry {
        Entry(self.entries(table)[index].load(Ordering::Acquire))
    }

    fn store(&self, table: Table, index: usize, entry: Entry) {
        self.entries(table)[index].store(entry.0, Ordering::Release);
    }

    fn replace_attached(
        &self,
        table: Table,
        index: usize,
        expected: Entry,
        replacement: Entry,
        address: VirtAddr,
    ) {
        if expected == replacement {
            return;
        }
        let word = &self.entries(table)[index];
        // All callers serialize software writers and check DAT enhancement
        // when creating a Space or before sealing a direct alias.
        if !unsafe { dat::replace_and_purge(word, expected, replacement) } {
            terminate(Some(DatError::TablePath(address).record()));
        }
    }

    fn region_slot<'a, 'ipl>(
        &self,
        table: Table,
        index: usize,
    ) -> *mut Option<RegionMapping<'a, 'ipl>> {
        debug_assert_eq!(table.level, Level::Page);
        let start = self.hhdm.offset() + table.origin.get();
        (start as *mut u8)
            .wrapping_add(PAGE_TABLE_BYTES)
            .cast::<Option<RegionMapping<'a, 'ipl>>>()
            .wrapping_add(index)
    }

    fn lookup(&self, table: Table, address: VirtAddr) -> Option<Slot> {
        if !table.level.root_supports(address) {
            return None;
        }
        self.walk(table, address).ok()
    }

    fn walk(&self, mut table: Table, address: VirtAddr) -> Result<Slot, Table> {
        loop {
            let index = table.level.index(address);
            let entry = self.load(table, index);
            if table.level.is_invalid(entry) {
                return Err(table);
            }
            if let Some(granule) = table.level.leaf_granule(entry) {
                return Ok(Slot {
                    table,
                    index,
                    entry,
                    granule,
                });
            }
            table = table.child(entry, table.level.child().ok_or(table)?);
        }
    }

    fn direct_slot(&self, address: PhysAddr) -> Slot {
        let high = VirtAddr::new(self.hhdm.offset() + address.get());
        self.lookup(self.home_table(), high)
            .filter(|slot| {
                slot.entry.physical(slot.granule).get()
                    == address.get() & !(slot.granule.bytes() - 1)
            })
            .unwrap_or_else(|| terminate(Some(DatError::DirectMapping(address).record())))
    }

    fn seal_direct<const HELD: u8>(
        &self,
        frames: &FrameAllocator<'_>,
        context: &mut KernelContext<'_, HELD>,
        range: PhysRange,
        admission: DirectMapAdmission,
    ) -> Result<(), DatError> {
        if !context.cpu().facilities.has(Facility::DatEnhancement) {
            return Err(DatError::InvalidationUnavailable);
        }
        let mut split = None;
        let result = loop {
            let mut seal = || {
                if split.is_none()
                    && range.byte_len() == PAGE_BYTES
                    && self.direct_slot(range.start()).granule == Granule::Segment
                {
                    return false;
                }
                self.set_direct_permissions(range, Permissions::ReadOnly, &mut split);
                true
            };
            let sealed = match admission {
                DirectMapAdmission::Wait => Some(self.direct_map.with(context, |_, _| seal())),
                DirectMapAdmission::Try => self.direct_map.try_with(context, |_, _| seal()),
            };
            match sealed {
                Some(true) => break Ok(()),
                None => break Err(DatError::EditContended),
                Some(false) => {}
            }
            // Another CPU can split or restore the segment while the lock
            // is dropped. Recheck the leaf with the candidate in hand.
            split = Some(unsafe {
                self.allocate_table(frames, PoolId::Root, context, Level::Page, false)
            }?);
        };
        if let Some(unused) = split {
            self.release_table(frames, PoolId::Root, context, unused, false);
        }
        result
    }

    /// Called with the direct map lock held. Only a base-page edit can
    /// require splitting a loader segment. Its candidate is reserved up front.
    fn set_direct_permissions(
        &self,
        range: PhysRange,
        rights: Permissions,
        split: &mut Option<Table>,
    ) {
        let mut next = range.start().get();
        while next < range.end().get() {
            let physical = PhysAddr::new(next);
            let slot = self.direct_slot(physical);
            let leaf_size = slot.granule.bytes();
            let leaf_base = slot.entry.physical(slot.granule);
            if leaf_base == physical && range.end().get() - next >= leaf_size {
                self.replace_attached(
                    slot.table,
                    slot.index,
                    slot.entry,
                    slot.table.level.leaf(physical, rights, self.iep),
                    VirtAddr::new(self.hhdm.offset() + next),
                );
                next += leaf_size;
                continue;
            }
            let Some(pages) = split.take() else {
                terminate(Some(DatError::DirectMapping(physical).record()));
            };
            for index in 0..Level::Page.entries() {
                let page = PhysAddr::new(leaf_base.get() + index as u64 * PAGE_BYTES);
                let page_rights = if page == physical {
                    rights
                } else {
                    Permissions::ReadWrite
                };
                self.store(pages, index, Level::Page.leaf(page, page_rights, self.iep));
            }
            // Both aliases use this segment entry. Neighboring pages stay mapped.
            self.replace_attached(
                slot.table,
                slot.index,
                slot.entry,
                Level::Segment.table(pages.origin),
                VirtAddr::new(self.hhdm.offset() + next),
            );
            next += PAGE_BYTES;
        }
    }

    fn open_direct<const HELD: u8>(
        &self,
        frames: &FrameAllocator<'_>,
        context: &mut KernelContext<'_, HELD>,
        range: PhysRange,
    ) {
        let detached = self.direct_map.with(context, |_, _| {
            self.set_direct_permissions(range, Permissions::ReadWrite, &mut None);
            if range.byte_len() == PAGE_BYTES {
                self.restore_direct_segment(frames, range.start())
            } else {
                None
            }
        });
        if let Some(table) = detached {
            self.release_table(frames, PoolId::Root, context, table, false);
        }
    }

    /// Called after reopening a base page, with the direct map lock held.
    fn restore_direct_segment(
        &self,
        frames: &FrameAllocator<'_>,
        physical: PhysAddr,
    ) -> Option<Table> {
        let virtual_address = VirtAddr::new(self.hhdm.offset() + physical.get());
        let mut segment = self.home_table();
        while segment.level != Level::Segment {
            let entry = self.load(segment, segment.level.index(virtual_address));
            segment = segment.child(entry, segment.level.child()?);
        }
        let index = Level::Segment.index(virtual_address);
        let entry = self.load(segment, index);
        if Level::Segment.leaf_granule(entry).is_some() {
            return None;
        }
        let pages = segment.child(entry, Level::Page);
        // IPL reserved loader tables outside the runtime frame allocator.
        // A home-space table inside that reserve can only be a runtime split.
        if !frames.contains_page(pages.origin) {
            return None;
        }
        let base = physical.get() & !(Granule::Segment.bytes() - 1);
        for index in 0..Level::Page.entries() {
            let page = PhysAddr::new(base + index as u64 * PAGE_BYTES);
            if self.load(pages, index) != Level::Page.leaf(page, Permissions::ReadWrite, self.iep) {
                return None;
            }
        }
        self.replace_attached(
            segment,
            index,
            entry,
            Level::Segment.leaf(PhysAddr::new(base), Permissions::ReadWrite, self.iep),
            virtual_address,
        );
        Some(pages)
    }

    fn release_table<const HELD: u8>(
        &self,
        frames: &FrameAllocator<'_>,
        pool: PoolId,
        context: &mut KernelContext<'_, HELD>,
        table: Table,
        private: bool,
    ) {
        let bytes = table_pages(table.level, private).get() as u64 * PAGE_BYTES;
        // The caller detached and invalidated this table, or kept it private.
        unsafe { reclaim_run(frames, table.origin, bytes, pool).release(context) };
    }
}

const fn table_pages(level: Level, private: bool) -> NonZeroUsize {
    match (level, private) {
        (Level::Page, true) => const { NonZeroUsize::new(PRIVATE_PAGE_TABLE_PAGES).unwrap() },
        (Level::Page, false) => NonZeroUsize::MIN,
        _ => const { NonZeroUsize::new(4).unwrap() },
    }
}

fn physical_range(base: PhysAddr, bytes: u64) -> Result<PhysRange, DatError> {
    PhysRange::from_start_len(base, bytes).map_err(|_| DatError::FrameOwnership(base))
}

/// The run must have exclusive DAT ownership and no live hardware references.
unsafe fn reclaim_run<'a, 'ipl>(
    frames: &'a FrameAllocator<'ipl>,
    base: PhysAddr,
    bytes: u64,
    pool: PoolId,
) -> FrameRun<'a, 'ipl> {
    let run = physical_range(base, bytes)
        .ok()
        .and_then(|range| unsafe { frames.recover_run(range, pool) });
    run.unwrap_or_else(|| terminate(Some(DatError::FrameOwnership(base).record())))
}

#[derive(Clone, Copy, Debug)]
struct Table {
    origin: PhysAddr,
    level: Level,
}

impl Table {
    fn child(self, entry: Entry, level: Level) -> Self {
        Self {
            origin: self.level.table_origin(entry),
            level,
        }
    }
}

#[derive(Clone, Copy)]
struct Slot {
    table: Table,
    index: usize,
    entry: Entry,
    granule: Granule,
}

impl Slot {
    fn invalidate(self, address: VirtAddr, scope: InvalidationScope) {
        // IPTE uses the old frame address to select cached translations.
        // Leave the entry intact until the instruction reads it.
        unsafe {
            match self.granule {
                Granule::Page => dat::invalidate_page(self.table.origin, address, scope),
                Granule::Segment | Granule::Region => {
                    dat::invalidate_table_entry(self.table.level, self.table.origin, address, scope)
                }
            }
        }
    }

    fn mapping(self, address: VirtAddr, executable: bool) -> Mapping {
        Mapping {
            base: VirtAddr::new(address.get() & !(self.granule.bytes() - 1)),
            physical: self.entry.physical(self.granule),
            granule: self.granule,
            writable: self.entry.writable(),
            executable,
        }
    }
}

#[must_use]
pub struct Backing<'a, 'ipl> {
    run: FrameRun<'a, 'ipl>,
    granule: Granule,
}

impl Backing<'_, '_> {
    pub fn write(&mut self, offset: usize, bytes: &[u8]) -> Result<(), DatError> {
        let end = offset.checked_add(bytes.len()).ok_or(DatError::Address)?;
        if end as u64 > self.granule.bytes() {
            return Err(DatError::Address);
        }
        if !bytes.is_empty() {
            // This lease is exclusive and cannot be used here while mapped.
            unsafe {
                ptr::copy_nonoverlapping(
                    bytes.as_ptr(),
                    (self.run.virtual_range().start().get() as *mut u8).add(offset),
                    bytes.len(),
                );
            }
        }
        Ok(())
    }

    pub fn physical(&self) -> PhysRange {
        self.run.physical()
    }

    pub fn release(self, context: &mut KernelContext<'_>) {
        // Unmapped backing has no outstanding software or hardware user.
        unsafe { self.run.release(context) };
    }
}

const CPU_WORDS: usize = CONFIG_NR_CPUS.div_ceil(u64::BITS as usize);

struct CpuHistory {
    words: [AtomicU64; CPU_WORDS],
    cache_cpu: AtomicU16,
}

impl CpuHistory {
    const NO_CACHE_CPU: u16 = u16::MAX;

    const fn new() -> Self {
        Self {
            words: [const { AtomicU64::new(0) }; CPU_WORDS],
            cache_cpu: AtomicU16::new(Self::NO_CACHE_CPU),
        }
    }

    fn keep_after_dispatch(&self, cpu: LogicalCpuId) -> bool {
        let owner = self.cache_cpu.load(Ordering::Relaxed);
        if owner != Self::NO_CACHE_CPU {
            return owner == cpu.get();
        }
        // Retain the usual warm TLB on the first dispatch CPU. Other
        // CPUs can run the Space and drain their translations on return.
        match self.cache_cpu.compare_exchange(
            Self::NO_CACHE_CPU,
            cpu.get(),
            Ordering::Relaxed,
            Ordering::Relaxed,
        ) {
            Ok(_) => true,
            Err(owner) => owner == cpu.get(),
        }
    }

    fn record(&self, cpu: LogicalCpuId) {
        let id = usize::from(cpu.get());
        let word = &self.words[id / u64::BITS as usize];
        let mask = 1 << (id % u64::BITS as usize);
        word.fetch_or(mask, Ordering::Relaxed);
    }

    fn forget(&self, cpu: LogicalCpuId) {
        let id = usize::from(cpu.get());
        let word = &self.words[id / u64::BITS as usize];
        let mask = 1 << (id % u64::BITS as usize);
        word.fetch_and(!mask, Ordering::Release);
    }

    fn clear(&self) {
        for word in &self.words {
            word.store(0, Ordering::Relaxed);
        }
        self.cache_cpu.store(Self::NO_CACHE_CPU, Ordering::Relaxed);
    }

    fn contains(&self, cpu: LogicalCpuId) -> bool {
        let id = usize::from(cpu.get());
        self.words[id / u64::BITS as usize].load(Ordering::Relaxed)
            & (1 << (id % u64::BITS as usize)) != 0
    }

    fn set_active(&self, cpu: LogicalCpuId, active: bool) {
        let id = usize::from(cpu.get());
        let word = &self.words[id / u64::BITS as usize];
        let mask = 1 << (id % u64::BITS as usize);
        if active {
            word.fetch_or(mask, Ordering::SeqCst);
        } else {
            word.fetch_and(!mask, Ordering::SeqCst);
        }
    }

    fn is_active(&self, cpu: LogicalCpuId) -> bool {
        let id = usize::from(cpu.get());
        self.words[id / u64::BITS as usize].load(Ordering::SeqCst)
            & (1 << (id % u64::BITS as usize)) != 0
    }

    fn local(&self, cpu: LogicalCpuId) -> bool {
        let id = usize::from(cpu.get());
        let (local_word, local_bit) = (id / u64::BITS as usize, id % u64::BITS as usize);
        self.words.iter().enumerate().all(|(index, word)| {
            let allowed = if index == local_word {
                1 << local_bit
            } else {
                0
            };
            word.load(Ordering::Acquire) & !allowed == 0
        })
    }

    fn next_cpu(&self, from: u16) -> Option<u16> {
        let first = usize::from(from) / u64::BITS as usize;
        let offset = u32::from(from) % u64::BITS;
        for (index, word) in self.words.iter().enumerate().skip(first) {
            let mask = if index == first { u64::MAX << offset } else { u64::MAX };
            let recorded = word.load(Ordering::Acquire) & mask;
            if recorded != 0 {
                return Some(index as u16 * u64::BITS as u16 + recorded.trailing_zeros() as u16);
            }
        }
        None
    }
}

pub struct SpaceRef<'a, 'ipl>(ObjectRef<'a, 'ipl, AddressSpace<'a, 'ipl>>);

impl<'a, 'ipl> SpaceRef<'a, 'ipl> {
    pub fn get(&self) -> &AddressSpace<'a, 'ipl> {
        self.0.get()
    }

    pub(crate) fn dat(&self) -> &'a Dat {
        self.get().dat
    }

    pub fn get_mut(&mut self) -> Option<&mut AddressSpace<'a, 'ipl>> {
        if self.get().published.load(Ordering::Acquire) {
            return None;
        }
        self.0.get_mut()
    }

    pub fn try_clone(&self) -> Result<Self, PoolError> {
        self.0.try_clone().map(Self)
    }

    pub(crate) fn pin_linkage(
        &self,
        context: &mut KernelContext<'_>,
    ) -> Result<LinkageRoot<'a, 'ipl>, PoolError> {
        let owner = self.try_clone()?;
        self.get().edit.with(context, |_, _| {
            // Each pin owns a distinct SpaceRef, whose count limits this count.
            self.get().linkage_roots.fetch_add(1, Ordering::Relaxed);
        });
        Ok(LinkageRoot(owner))
    }

    pub fn close<const RANK: u8>(self, context: &mut KernelContext<'_, RANK>) {
        if let Some(mut space) = self.0.retire() {
            space.get_mut().destroy_tables(context);
            space.finish(context);
        }
    }

    pub(crate) fn retire(self) -> Option<SpaceRetirement<'a, 'ipl>> {
        self.0.retire().map(|mut space| {
            // A completed or paused live edit can leave an earlier purge
            // cursor here. Retirement must start from current history.
            let edit = space.get_mut().edit.get_mut();
            edit.purge = TranslationPurge::new();
            SpaceRetirement { space }
        })
    }

    pub(super) fn retire_after_revocation(self, context: &mut KernelContext<'_>) {
        if let Some(retirement) = self.retire() {
            RetirementQueue::push(context, retirement);
        }
    }

    #[cfg(feature = "ipl-tests")]
    pub(crate) fn hold_test_edit(
        &self,
        context: &mut KernelContext<'_>,
        acquired: impl FnOnce(),
        finished: impl Fn() -> bool,
    ) {
        let lock = &self.get().edit;
        lock.with(context, |_, held| {
            acquired();
            while !finished() {
                crate::hal::zarch::cpu::spin::yield_slice(held.cpu());
            }
        });
    }

    pub(super) fn revoke_mapping(
        &self,
        context: &mut KernelContext<'_>,
        address: VirtAddr,
        descendant: NonZeroU64,
    ) -> bool {
        let space = self.get();
        space
            .edit
            .try_with(context, |state, held| {
                let key = (address, descendant);
                if let Some(retired) = &mut state.retired_root {
                    if retired.key != key || !retired.poll(space, held) {
                        return false;
                    }
                    state.retired_root.take().unwrap().release(space, held);
                    return true;
                }
                let owns_gate = state.revoked_mapping == Some(key);
                let slot = space.mapping_slot(address).ok().filter(|&slot| {
                    space
                        .region_mapping(slot)
                        .and_then(|mapping| mapping.authority)
                        .is_some_and(|entry| unsafe { entry.as_ref() }.identity == descendant)
                });
                let Some(slot) = slot else {
                    if owns_gate {
                        state.revoked_mapping = None;
                        space.quiescing.store(false, Ordering::SeqCst);
                    }
                    return false;
                };
                if !owns_gate {
                    if space.quiescing.load(Ordering::SeqCst) {
                        return false;
                    }
                    if let Some(retired) = space.publish_revocation(held, address, slot, key) {
                        state.retired_root = Some(retired);
                        return false;
                    }
                    // The lineage barrier is already committed. Keep the
                    // cursor here so any worker of that epoch can finish it.
                    state.purge = TranslationPurge::new();
                    state.revoked_mapping = Some(key);
                    space.quiescing.store(true, Ordering::SeqCst);
                }
                let root = space.current_version();
                if !state.purge.poll(held, &root.history, &root.active) {
                    return false;
                }
                space.remove_quiesced_leaf(held, address, slot);
                state.revoked_mapping = None;
                space.quiescing.store(false, Ordering::SeqCst);
                true
            })
            .unwrap_or(false)
    }
}

/// The PC tables and suspended linkage stack retain literal caller and
/// callee ASCEs. Hold the designation stable through linkage teardown.
#[must_use]
pub(crate) struct LinkageRoot<'a, 'ipl>(SpaceRef<'a, 'ipl>);

impl<'a, 'ipl> LinkageRoot<'a, 'ipl> {
    pub(crate) fn get(&self) -> &AddressSpace<'a, 'ipl> {
        self.0.get()
    }

    pub(crate) fn release<const RANK: u8>(self, context: &mut KernelContext<'_, RANK>) {
        self.get().linkage_roots.fetch_sub(1, Ordering::Release);
        self.0.close(context);
    }
}

#[derive(Clone, Copy)]
pub(crate) struct PublishedSpace(NonNull<()>);

impl PublishedSpace {
    pub(super) unsafe fn retain<'a, 'ipl>(self) -> Option<SpaceRef<'a, 'ipl>> {
        unsafe { ObjectRef::retain_published(self.0) }.map(SpaceRef)
    }
}

/// Progress through a page-aligned half-open range of virtual addresses.
pub struct UnmapCursor {
    next: u64,
    end: u64,
    removed: u64,
    // The Space keeps the table attached and charged until this check runs.
    // Only retain an address, since another edit can replace the table.
    prune_at: Option<VirtAddr>,
}

impl UnmapCursor {
    fn skip(&mut self, bytes: u64) {
        // The cursor can start inside an absent subtree or a large leaf.
        self.next = (self.next | (bytes - 1)).saturating_add(1).min(self.end);
    }

    fn result(&self) -> Option<u64> {
        (self.next == self.end && self.prune_at.is_none()).then_some(self.removed)
    }
}

/// Unique mapping authority for a capability-managed Space. Execution
/// retains ordinary references, which can read tables and install CR1.
pub struct SpaceOwner<'a, 'ipl>(SpaceRef<'a, 'ipl>);

impl<'a, 'ipl> SpaceOwner<'a, 'ipl> {
    pub fn reference(&self) -> &SpaceRef<'a, 'ipl> {
        &self.0
    }

    pub(crate) fn retire(self) -> Option<SpaceRetirement<'a, 'ipl>> {
        self.0.retire()
    }

    pub(crate) fn incarnation(&self) -> NonZeroU64 {
        self.0.get().incarnation()
    }

    pub(crate) fn asce_bits(&self) -> u64 {
        self.0.get().asce().into_bits()
    }

    pub(crate) fn map_physical_region(
        &mut self,
        context: &mut KernelContext<'_>,
        address: VirtAddr,
        owner: &RegionRef<'a, 'ipl>,
        physical: PhysRange,
        lineage: &Lineage<'a, 'ipl>,
        rights: Permissions,
    ) -> Result<(), DatError> {
        let space = self.0.get();
        space.edit.try_with(context, |state, held| {
            state.check_root_edit()?;
            let authority = self.mapping_authority(lineage, address);
            space.insert_region(held, address, owner, physical, authority, rights)
        }).unwrap_or(Err(DatError::EditContended))
    }

    pub(crate) fn map_fault_page<E: From<DatError>>(
        &mut self,
        context: &mut KernelContext<'_>,
        address: VirtAddr,
        owner: &RegionRef<'a, 'ipl>,
        physical: PhysRange,
        lineage: &Lineage<'a, 'ipl>,
        rights: Permissions,
        commit: impl FnOnce(
            &mut KernelContext<'_, REGION_MAPPING_RANK>,
            LeafCommit<'_, 'a, 'ipl>,
        ) -> Result<PublishedLeaf, E>,
    ) -> Result<(), E> {
        let space = self.0.get();
        space.edit.try_with(context, |state, held| {
            state.check_root_edit()?;
            let authority = self.mapping_authority(lineage, address);
            space.add_region_mapping(
                held, owner, physical, authority, rights,
                |held, retained, seal| {
                    space.insert_with(
                        held, address, physical, Granule::Page, rights, retained, seal, commit,
                    )
                },
            )
        }).ok_or(DatError::EditContended)?
    }


    pub fn exclusive(&mut self) -> Option<&mut AddressSpace<'a, 'ipl>> {
        self.0.get_mut()
    }

    pub fn translate(&self, context: &mut KernelContext<'_>, address: VirtAddr) -> Option<Mapping> {
        self.0.get().mapping(context, address)
    }

    pub(crate) fn query(&self, context: &mut KernelContext<'_>, address: VirtAddr) -> Result<Mapping, DatError> {
        let space = self.0.get();
        space.edit.try_with(context, |_, _| {
            space.lookup_mapping(address).ok_or(DatError::Unmapped)
        }).unwrap_or(Err(DatError::EditContended))
    }

    #[cfg(feature = "ipl-tests")]
    pub fn map_region(
        &mut self,
        context: &mut KernelContext<'_>,
        address: VirtAddr,
        owner: &RegionRef<'a, 'ipl>,
        rights: Permissions,
    ) -> Result<(), DatError> {
        self.map_authorized_region(context, address, owner, &Lineage::new(), rights)
    }

    pub fn map_authorized_region(
        &mut self,
        context: &mut KernelContext<'_>,
        address: VirtAddr,
        owner: &RegionRef<'a, 'ipl>,
        lineage: &Lineage<'a, 'ipl>,
        rights: Permissions,
    ) -> Result<(), DatError> {
        let space = self.0.get();
        space.edit.with(context, |state, held| {
            state.check_root_edit()?;
            let authority = self.mapping_authority(lineage, address);
            space.insert_region(
                held,
                address,
                owner,
                owner.get().physical(),
                authority,
                rights,
            )
        })
    }

    fn mapping_authority<'source>(
        &self,
        lineage: &'source Lineage<'a, 'ipl>,
        address: VirtAddr,
    ) -> Option<(&'source Lineage<'a, 'ipl>, PublishedUse)> {
        lineage.descendant_identity()?;
        // Once a weak reference can be indexed, all writers use the edit lock.
        self.0.get().published.store(true, Ordering::Release);
        Some((
            lineage,
            PublishedUse::Mapping(PublishedSpace(self.0.0.published_address()), address),
        ))
    }

    pub fn protect_region(
        &mut self,
        context: &mut KernelContext<'_>,
        address: VirtAddr,
        owner: &RegionRef<'a, 'ipl>,
        lineage: &Lineage<'a, 'ipl>,
        permissions: Permissions,
    ) -> Result<(), DatError> {
        let space = self.0.get();
        space.edit.try_with(context, |state, held| {
            if state.revoked_mapping.is_some() || state.retired_root.is_some() {
                return Err(DatError::EditContended);
            }
            let slot = space.mapping_slot(address)?;
            let mapped = space
                .region_mapping(slot)
                .ok_or(DatError::BackingMismatch)?;
            if !mapped.owner.ptr_eq(owner) {
                return Err(DatError::BackingMismatch);
            }
            self.protect_authorized_region(
                held,
                address,
                slot,
                mapped,
                lineage,
                permissions,
                Some(space.invalidation_scope(held)),
            )
        }).unwrap_or(Err(DatError::EditContended))
    }

    pub fn replace_region(
        &mut self,
        context: &mut KernelContext<'_>,
        address: VirtAddr,
        owner: &RegionRef<'a, 'ipl>,
        lineage: &Lineage<'a, 'ipl>,
        expected: u64,
        permissions: Permissions,
    ) -> Result<(), DatError> {
        let space = self.0.get();
        space.edit.try_with(context, |state, held| {
            if state.revoked_mapping.is_some() || state.retired_root.is_some() {
                return Err(DatError::EditContended);
            }
            self.replace_authorized_region(
                held,
                address,
                owner,
                lineage,
                expected,
                permissions,
                Some(space.invalidation_scope(held)),
            )
        }).unwrap_or(Err(DatError::EditContended))
    }

    pub(crate) fn finish_protect_quiesced(
        &mut self,
        context: &mut KernelContext<'_>,
        address: VirtAddr,
        owner: &RegionRef<'a, 'ipl>,
        lineage: &Lineage<'a, 'ipl>,
        permissions: Permissions,
        pending: &mut SpaceQuiesce<'a, 'ipl>,
    ) -> Result<Option<()>, DatError> {
        self.with_quiesced_dat(context, pending, |space, held| {
            let slot = space.mapping_slot(address)?;
            let mapped = space
                .region_mapping(slot)
                .ok_or(DatError::BackingMismatch)?;
            if !mapped.owner.ptr_eq(owner) {
                return Err(DatError::BackingMismatch);
            }
            self.protect_authorized_region(
                held,
                address,
                slot,
                mapped,
                lineage,
                permissions,
                None,
            )
        })
    }

    pub(crate) fn finish_replace_quiesced(
        &mut self,
        context: &mut KernelContext<'_>,
        address: VirtAddr,
        owner: &RegionRef<'a, 'ipl>,
        lineage: &Lineage<'a, 'ipl>,
        expected: u64,
        permissions: Permissions,
        pending: &mut SpaceQuiesce<'a, 'ipl>,
    ) -> Result<Option<()>, DatError> {
        self.with_quiesced_dat(context, pending, |_, held| {
            self.replace_authorized_region(
                held,
                address,
                owner,
                lineage,
                expected,
                permissions,
                None,
            )
        })
    }

    fn replace_authorized_region(
        &self,
        context: &mut KernelContext<'_, SPACE_EDIT_RANK>,
        address: VirtAddr,
        owner: &RegionRef<'a, 'ipl>,
        lineage: &Lineage<'a, 'ipl>,
        expected: u64,
        permissions: Permissions,
        scope: Option<InvalidationScope>,
    ) -> Result<(), DatError> {
        let space = self.0.get();
        let slot = space.mapping_slot(address)?;
        let mapped = space
            .region_mapping(slot)
            .ok_or(DatError::BackingMismatch)?;
        if mapped.owner.get().incarnation() != expected {
            return Err(DatError::BackingChanged);
        }
        if mapped.owner.ptr_eq(owner) {
            return self.protect_authorized_region(
                context,
                address,
                slot,
                mapped,
                lineage,
                permissions,
                scope,
            );
        }

        let old = space.add_region_mapping(
            context,
            owner,
            owner.get().physical(),
            self.mapping_authority(lineage, address),
            permissions,
            |held, retained, seal| {
                space.check_leaf(held, address, Granule::Page)?;
                let physical = owner.get().physical();
                if seal {
                    space.dat.seal_direct(
                        space.frames,
                        held,
                        physical,
                        DirectMapAdmission::Try,
                    )?;
                }
                let replacement =
                    Level::Page.space_leaf(physical.start(), permissions, space.dat.iep);
                space.replace_user_leaf(slot, address, replacement, scope);
                // Keep the previous Region pinned through translation drain.
                let old = unsafe {
                    space
                        .dat
                        .region_slot(slot.table, slot.index)
                        .replace(retained.take())
                };
                Ok::<_, DatError>(old.unwrap_or_else(|| {
                    terminate(Some(
                        DatError::FrameOwnership(slot.entry.physical(slot.granule)).record(),
                    ))
                }))
            },
        )?;
        space.release_mapping(context, old, space.permissions(slot));
        Ok(())
    }

    fn protect_authorized_region(
        &self,
        context: &mut KernelContext<'_, SPACE_EDIT_RANK>,
        address: VirtAddr,
        slot: Slot,
        mapping: &RegionMapping<'a, 'ipl>,
        lineage: &Lineage<'a, 'ipl>,
        permissions: Permissions,
        scope: Option<InvalidationScope>,
    ) -> Result<(), DatError> {
        let space = self.0.get();
        if !lineage.belongs_to(space.frames) {
            return Err(DatError::WrongAllocator);
        }
        let old = mapping.authority.map(|entry| unsafe { entry.as_ref() }.identity);
        let new = self.mapping_authority(lineage, address);
        let replace_authority = old != lineage.descendant_identity();
        if !replace_authority && permissions == space.permissions(slot) {
            return lineage.check_live().map_err(|_| DatError::Revoked);
        }
        let mut replacement = None;
        let result = mapping
            .owner
            .get()
            .mappings
            .try_with(context, |aliases, held| {
                if replace_authority {
                    replacement = space.reserve_mapping_use(held, new)?;
                } else {
                    lineage.check_live().map_err(|_| DatError::Revoked)?;
                }
                space.protect_mapped_region(
                    held, address, slot, mapping.physical, aliases, permissions,
                    DirectMapAdmission::Try, scope,
                )
            })
            .unwrap_or(Err(DatError::EditContended));
        if result.is_ok() && replace_authority {
            let metadata = unsafe { &mut *space.dat.region_slot(slot.table, slot.index) };
            core::mem::swap(&mut metadata.as_mut().unwrap().authority, &mut replacement);
        }
        if let Some(entry) = replacement {
            unsafe { space.frames.release_mapping_use(context, entry) };
        }
        result
    }

    pub fn unmap(
        &mut self,
        context: &mut KernelContext<'_>,
        address: VirtAddr,
    ) -> Result<(), DatError> {
        let space = self.0.get();
        space.edit.with(context, |state, held| {
            if state.revoked_mapping.is_some() || state.retired_root.is_some() {
                return Err(DatError::EditContended);
            }
            let scope = space.invalidation_scope(held);
            let slot = space.region_leaf(address)?;
            space.detach_region(held, address, slot, scope);
            Ok(())
        })
    }

    /// Freeze admission before draining a shared Space. A mapping remains
    /// visible until all of its prior hardware users have acknowledged.
    pub(crate) fn begin_unmap_quiesce(
        &mut self,
        context: &mut KernelContext<'_>,
        address: Option<VirtAddr>,
    ) -> Option<Result<SpaceQuiesce<'a, 'ipl>, DatError>> {
        let space = self.0.get();
        space.edit.try_with(context, |state, _| {
            if state.retired_root.is_some() || space.quiescing.load(Ordering::SeqCst) {
                return Ok(None);
            }
            if let Some(address) = address {
                space.region_leaf(address)?;
            }
            Ok(Some(SpaceQuiesce::begin(self.0.try_clone()?, &mut state.purge)))
        })?.transpose()
    }

    pub(crate) fn begin_edit_quiesce(
        &mut self,
        context: &mut KernelContext<'_>,
        address: VirtAddr,
    ) -> Option<Result<SpaceQuiesce<'a, 'ipl>, DatError>> {
        let space = self.0.get();
        space.edit.try_with(context, |state, _| {
            if state.retired_root.is_some() || space.quiescing.load(Ordering::SeqCst) {
                return Ok(None);
            }
            space.mapping_slot(address)?;
            Ok(Some(SpaceQuiesce::begin(self.0.try_clone()?, &mut state.purge)))
        })?.transpose()
    }

    pub(crate) fn finish_leaf_unmap(
        &mut self,
        context: &mut KernelContext<'_>,
        address: VirtAddr,
        pending: &mut SpaceQuiesce<'a, 'ipl>,
    ) -> Result<bool, StatusCode> {
        self.with_quiesced(context, pending, |space, held| {
            let slot = space.region_leaf(address)?;
            space.remove_quiesced_leaf(held, address, slot);
            Ok(())
        }).map(|result| result.is_some())
    }

    pub(crate) fn finish_range_unmap(
        &mut self,
        context: &mut KernelContext<'_>,
        cursor: &mut UnmapCursor,
        pending: &mut SpaceQuiesce<'a, 'ipl>,
        slice_expired: impl FnMut() -> bool,
    ) -> Result<Option<Option<u64>>, StatusCode> {
        let result = self.with_quiesced(context, pending, |space, held| {
            space.unmap_range_step(held, cursor, None, slice_expired)
        });
        if matches!(result, Ok(Some(_))) {
            // A long range lets this Space run between committed batches.
            pending.pause();
        }
        result
    }

    fn with_quiesced<R>(
        &self,
        context: &mut KernelContext<'_>,
        pending: &mut SpaceQuiesce<'a, 'ipl>,
        edit: impl FnOnce(&AddressSpace<'a, 'ipl>, &mut KernelContext<'_, SPACE_EDIT_RANK>) -> Result<R, DatError>,
    ) -> Result<Option<R>, StatusCode> {
        self.with_quiesced_dat(context, pending, edit)
            .map_err(StatusCode::from)
    }

    fn with_quiesced_dat<R>(
        &self,
        context: &mut KernelContext<'_>,
        pending: &mut SpaceQuiesce<'a, 'ipl>,
        edit: impl FnOnce(
            &AddressSpace<'a, 'ipl>,
            &mut KernelContext<'_, SPACE_EDIT_RANK>,
        ) -> Result<R, DatError>,
    ) -> Result<Option<R>, DatError> {
        let space = self.0.get();
        if !ptr::eq(space, pending.space()) {
            return Err(DatError::InvalidHandle);
        }
        space.edit.try_with(context, |state, held| {
            if state.retired_root.is_some() || !pending.poll(&mut state.purge, held)? {
                return Ok(None);
            }
            edit(space, held).map(Some)
        }).unwrap_or(Ok(None))
    }

    pub fn begin_unmap(&self, range: VirtRange) -> Result<UnmapCursor, DatError> {
        let next = range.start().get();
        let end = range.end().get();
        let level = self.0.get().root_level;
        if !next.is_multiple_of(PAGE_BYTES)
            || !end.is_multiple_of(PAGE_BYTES)
            || !level.root_supports(VirtAddr::new(end - 1))
        {
            return Err(DatError::Address);
        }
        Ok(UnmapCursor {
            next,
            end,
            removed: 0,
            prune_at: None,
        })
    }

    #[cfg(feature = "ipl-tests")]
    pub fn unmap_batch(
        &mut self,
        context: &mut KernelContext<'_>,
        cursor: &mut UnmapCursor,
        slice_expired: impl FnMut() -> bool,
    ) -> Option<Result<Option<u64>, DatError>> {
        let space = self.0.get();
        space.edit.try_with(context, |state, held| {
            if state.revoked_mapping.is_some() || state.retired_root.is_some() {
                return Err(DatError::EditContended);
            }
            let scope = space.invalidation_scope(held);
            space.unmap_range_step(held, cursor, Some(scope), slice_expired)
        })
    }

    pub fn close<const RANK: u8>(self, context: &mut KernelContext<'_, RANK>) {
        self.0.close(context);
    }
}

impl AddressSpace<'_, '_> {
    fn unmap_range_step(
        &self,
        held: &mut KernelContext<'_, SPACE_EDIT_RANK>,
        cursor: &mut UnmapCursor,
        scope: Option<InvalidationScope>,
        mut slice_expired: impl FnMut() -> bool,
    ) -> Result<Option<u64>, DatError> {
            let space = self;
            if !space.root_level.root_supports(VirtAddr::new(cursor.end - 1)) {
                return Err(DatError::Address);
            }
            if let Some(address) = cursor.prune_at.take() {
                space.reclaim_page_table(held, address, scope);
                // Charge branch reclamation on its own dispatch.
                return Ok(cursor.result());
            }
            let mut steps = UNMAP_BATCH_STEPS;
            let group = scope.is_none() || (scope == Some(InvalidationScope::Local)
                && held.cpu().facilities.has(Facility::IpteRange));
            while steps > 0 && cursor.next < cursor.end {
                let address = VirtAddr::new(cursor.next);
                match space.dat.walk(space.root(), address) {
                    Ok(slot) if space.mapped_region(slot).is_some() => {
                        let mut pages = [slot; UNMAP_GROUP_PAGES];
                        let limit = if group && !slice_expired() {
                            steps
                                .min((cursor.end - cursor.next) / PAGE_BYTES)
                                .min((Level::Page.entries() - slot.index) as u64)
                                .min(UNMAP_GROUP_PAGES as u64) as usize
                        } else {
                            1
                        };
                        let mut count = 1;
                        for (offset, page) in pages.iter_mut().enumerate().take(limit).skip(1) {
                            let index = slot.index + offset;
                            let entry = space.dat.load(slot.table, index);
                            let next = Slot { index, entry, ..slot };
                            if Level::Page.is_invalid(entry) || space.mapped_region(next).is_none() {
                                break;
                            }
                            *page = next;
                            count += 1;
                        }
                        space.remove_regions(held, address, &pages[..count], scope);
                        let last = VirtAddr::new(address.get() + (count - 1) as u64 * PAGE_BYTES);
                        if space.table_empty(held, last, slot.table) {
                            cursor.prune_at = Some(last);
                        }
                        let count = count as u64;
                        cursor.next += count * PAGE_BYTES;
                        cursor.removed += count;
                        steps -= count;
                    }
                    Ok(slot) => {
                        cursor.skip(slot.granule.bytes());
                        steps -= 1;
                    }
                    Err(table) => {
                        if table.level == Level::Page && space.table_empty(held, address, table) {
                            // A prior unmap may have been interrupted before
                            // it reclaimed this empty table.
                            cursor.prune_at = Some(address);
                            cursor.skip(Granule::Segment.bytes());
                        } else {
                            cursor.skip(1u64 << table.level.shift());
                        }
                        steps -= 1;
                    }
                }
                if cursor.prune_at.is_some() || cursor.next == cursor.end || slice_expired() {
                    break;
                }
            }
            Ok(cursor.result())
    }
}

#[must_use]
pub struct AddressSpace<'a, 'ipl> {
    dat: &'a Dat,
    frames: &'a FrameAllocator<'ipl>,
    pool: PoolId,
    incarnation: NonZeroU64,
    root_level: Level,
    roots: [RootVersion; 2],
    current_root: AtomicBool,
    linkage_roots: AtomicUsize,
    quiescing: AtomicBool,
    edit: QSpinLock<EditState, SPACE_EDIT_RANK>,
    retirement_link: LinkedListAtomicLink,
    published: AtomicBool,
    segment_leaves: usize,
    region_leaves: usize,
}

struct TableDrain {
    // Each index points just past the last inspected entry. The parent
    // entries of a live path stay intact until the child has drained.
    path: heapless::Vec<u16, 5>,
}

impl TableDrain {
    fn new() -> Self {
        Self { path: heapless::Vec::from_slice(&[0]).unwrap() }
    }
}

pub(crate) struct SpaceRetirement<'a, 'ipl> {
    space: RetiredRef<'a, 'ipl, AddressSpace<'a, 'ipl>>,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum SpaceRetirementStep {
    Waiting,
    Invalidated,
    Draining,
    Complete,
}

impl SpaceRetirement<'_, '_> {
    pub(crate) fn step(
        &mut self,
        context: &mut KernelContext<'_>,
        synchronous: bool,
    ) -> SpaceRetirementStep {
        let space = self.space.get_mut();
        if let Some(mut retired) = space.edit.get_mut().retired_root.take() {
            if synchronous {
                retired.invalidate(space, context);
                retired.release(space, context);
            } else {
                if !retired.poll(space, context) {
                    space.edit.get_mut().retired_root = Some(retired);
                    return SpaceRetirementStep::Waiting;
                }
                retired.release(space, context);
            }
            return SpaceRetirementStep::Draining;
        }
        if let Some(mut cursor) = space.edit.get_mut().retirement.take() {
            let complete = space.drain_step(context, &mut cursor);
            space.edit.get_mut().retirement = Some(cursor);
            return if complete {
                SpaceRetirementStep::Complete
            } else {
                SpaceRetirementStep::Draining
            };
        }
        let cursor = if synchronous {
            space.begin_destroy(context)
        } else {
            // The final reference is gone. CPUs can have cached entries,
            // but no new attachment can refill their TLBs for this ASCE.
            let root = &space.roots[usize::from(*space.current_root.get_mut())];
            if !space.edit.get_mut().purge.poll(context, &root.history, &root.active) {
                return SpaceRetirementStep::Waiting;
            }
            TableDrain::new()
        };
        space.edit.get_mut().retirement = Some(cursor);
        SpaceRetirementStep::Invalidated
    }

    pub(crate) fn finish(mut self, context: &mut KernelContext<'_>) {
        assert!(self.space.get_mut().edit.get_mut().retirement
            .take().is_some_and(|cursor| cursor.path.is_empty()));
        self.space.finish(context);
    }
}

impl<'a, 'ipl> AddressSpace<'a, 'ipl> {
    pub(crate) fn incarnation(&self) -> NonZeroU64 {
        self.incarnation
    }

    pub(crate) fn asce(&self) -> Asce {
        self.current_version().asce(self.root_level)
    }

    pub(crate) fn mapping(
        &self,
        context: &mut KernelContext<'_>,
        address: VirtAddr,
    ) -> Option<Mapping> {
        self.edit.with(context, |_, _| self.lookup_mapping(address))
    }

    /// Copy from this space into a kernel buffer. On a fault, `copied`
    /// counts bytes in completed chunks and `address` names the failed chunk.
    pub fn copy_from_user(
        &self,
        context: &mut KernelContext<'_>,
        destination: &mut [u8],
        source: VirtAddr,
    ) -> Result<(), UserCopyError> {
        // The slice supplies writable home-space storage for the entire copy.
        unsafe {
            self.copy_user(
                context,
                destination.as_mut_ptr().addr() as u64,
                source,
                destination.len(),
                Direction::FromUser,
            )
        }
    }

    /// Copy from a kernel buffer into this space. The exclusive borrow
    /// serializes kernel writes to the space.
    pub fn copy_to_user(
        &self,
        context: &mut KernelContext<'_>,
        destination: VirtAddr,
        source: &[u8],
    ) -> Result<(), UserCopyError> {
        // The slice supplies readable home-space storage for the entire copy.
        unsafe {
            self.copy_user(
                context,
                source.as_ptr().addr() as u64,
                destination,
                source.len(),
                Direction::ToUser,
            )
        }
    }

    /// The home address must cover the requested length and permit access in
    /// the chosen direction. Owned backing keeps the primary operand disjoint.
    unsafe fn copy_user(
        &self,
        context: &mut KernelContext<'_>,
        home: u64,
        user: VirtAddr,
        length: usize,
        direction: Direction,
    ) -> Result<(), UserCopyError> {
        if length == 0 {
            return Ok(());
        }
        let last = user
            .get()
            .checked_add((length - 1) as u64)
            .ok_or(UserCopyError::Address)?;
        if !self.root_level.root_supports(VirtAddr::new(last)) {
            return Err(UserCopyError::Address);
        }
        if !context.cpu().facilities.has(Facility::Mvcos) {
            return Err(UserCopyError::FacilityUnavailable);
        }

        self.check_primary(context).map_err(UserCopyError::Activation)?;
        let cpu = context.cpu().logical_id;
        let mut attachment = Attachment::nested(self, cpu)
            .or_else(|| self.edit.with(context, |_, _| Attachment::enter(self, cpu)));
        if !context.cpu().facilities.has(Facility::LocalTlbClearing)
            && let Some(attachment) = &mut attachment
        {
            attachment.retain();
        }
        let mut copied = 0;
        while copied < length {
            let primary = user.get() + copied as u64;
            let kernel = home + copied as u64;
            let chunk = (length - copied)
                .min((PAGE_BYTES - primary % PAGE_BYTES) as usize)
                .min((PAGE_BYTES - kernel % PAGE_BYTES) as usize);
            // Restore CR1 and interrupt delivery between chunks. One MVCOS
            // instruction covers at most 4 KiB in the masked scope.
            let copy = |asce| {
                with_recorded_primary(asce, || unsafe {
                    uaccess::copy(direction, kernel, primary, chunk)
                })
            };
            if let Some(attachment) = &attachment {
                copy(attachment.asce)
            } else {
                // A copy can still use the old tables while attachment
                // admission is closed. Serialize this chunk with the edit
                // and purge locally before releasing the gate.
                self.edit.with(context, |_, _| {
                    let result = copy(self.asce());
                    dat::purge_local_tlb();
                    result
                })
            }
            .map_err(|cause| UserCopyError::Fault {
                address: VirtAddr::new(primary),
                copied,
                cause,
            })?;
            copied += chunk;
        }
        Ok(())
    }

    /// Install this root in CR1 while executing a supervisor-only scope
    /// in home space. The scope cannot outlive the borrow of its tables.
    #[cfg(feature = "ipl-tests")]
    pub fn with_primary<R>(
        &self,
        context: &mut KernelContext<'_>,
        operation: impl FnOnce() -> R,
    ) -> Result<R, DatError> {
        let mut attachment = self.try_attach(context)?.ok_or(DatError::EditContended)?;
        attachment.retain();
        Ok(with_recorded_primary(attachment.asce, operation))
    }

    pub(crate) fn with_dispatch_primary<R>(
        &self,
        context: &mut KernelContext<'_>,
        alternate: Option<&Self>,
        operation: impl FnOnce(Asce, Option<Asce>) -> R,
    ) -> Result<Option<R>, DatError> {
        let Some(mut primary) = self.try_attach(context)? else {
            return Ok(None);
        };
        let mut alternate = match alternate {
            Some(space) => match space.try_attach(context)? {
                Some(attachment) => Some(attachment),
                None => return Ok(None),
            },
            None => None,
        };
        // Commit any persistent attachment only once both Spaces are ready.
        let local_clearing = context.cpu().facilities.has(Facility::LocalTlbClearing);
        primary.retain_for_dispatch(local_clearing);
        if let Some(alternate) = &mut alternate {
            alternate.retain_for_dispatch(local_clearing);
        }
        let alternate_asce = alternate.as_ref().map(|attachment| attachment.asce);
        Ok(Some(with_recorded_primary(primary.asce, || {
            operation(primary.asce, alternate_asce)
        })))
    }

    fn try_attach(
        &self,
        context: &mut KernelContext<'_>,
    ) -> Result<Option<Attachment<'_>>, DatError> {
        self.check_primary(context)?;
        let cpu = context.cpu().logical_id;
        if let Some(attachment) = Attachment::nested(self, cpu) {
            return Ok(Some(attachment));
        }
        Ok(self.edit.try_with(context, |_, _| Attachment::enter(self, cpu)).flatten())
    }

    #[cfg(feature = "ipl-tests")]
    pub(crate) fn record_execution(&self, context: &mut KernelContext<'_>) -> Result<(), DatError> {
        self.try_attach(context)?.ok_or(DatError::EditContended)?.retain();
        Ok(())
    }

    fn check_primary(&self, context: &KernelContext<'_>) -> Result<(), DatError> {
        if (self.segment_leaves != 0 && !context.cpu().facilities.has(Facility::Edat1))
            || (self.region_leaves != 0 && !context.cpu().facilities.has(Facility::Edat2))
        {
            return Err(DatError::UnsupportedGranule);
        }
        if self.dat.iep
            && !context
                .cpu()
                .facilities
                .has(Facility::InstructionExecProtection)
        {
            return Err(DatError::ExecuteProtectionUnavailable);
        }
        Ok(())
    }

    fn check_leaf<const HELD: u8>(
        &self,
        context: &KernelContext<'_, HELD>,
        address: VirtAddr,
        granule: Granule,
    ) -> Result<(), DatError> {
        self.check_address(address, granule)?;
        let facilities = &context.cpu().facilities;
        if match granule {
            Granule::Page => false,
            Granule::Segment => !self.dat.edat || !facilities.has(Facility::Edat1),
            Granule::Region => !self.dat.edat || !facilities.has(Facility::Edat2),
        } {
            return Err(DatError::UnsupportedGranule);
        }
        Ok(())
    }

    fn check_address(&self, address: VirtAddr, granule: Granule) -> Result<(), DatError> {
        if !address.get().is_multiple_of(granule.bytes()) || !self.root_level.root_supports(address)
        {
            return Err(DatError::Address);
        }
        Ok(())
    }

    #[cfg(feature = "ipl-tests")]
    pub fn translate(&mut self, address: VirtAddr) -> Option<Mapping> {
        self.lookup_mapping(address)
    }

    #[cfg(feature = "ipl-tests")]
    pub(crate) fn has_cpu_history(&self, cpu: LogicalCpuId) -> bool {
        self.current_version().history.contains(cpu)
    }

    fn lookup_mapping(&self, address: VirtAddr) -> Option<Mapping> {
        self.dat
            .lookup(self.root(), address)
            .map(|slot| slot.mapping(address, self.is_executable(slot)))
    }

    pub fn map(
        &mut self,
        context: &mut KernelContext<'_>,
        address: VirtAddr,
        backing: Backing<'a, 'ipl>,
        permissions: Permissions,
    ) -> Result<(), (DatError, Backing<'a, 'ipl>)> {
        if !backing.run.belongs_to(self.frames) {
            return Err((DatError::WrongAllocator, backing));
        }
        match self.insert(
            context,
            address,
            backing.physical(),
            backing.granule,
            permissions,
            &mut None,
            permissions == Permissions::ReadExecute,
        ) {
            Ok(()) => {
                match backing.granule {
                    Granule::Segment => self.segment_leaves += 1,
                    Granule::Region => self.region_leaves += 1,
                    Granule::Page => {}
                }
                Ok(())
            }
            Err(error) => Err((error, backing)),
        }
    }

    /// Map a base-page Region. The leaf owns a reference until its
    /// translations have been drained.
    pub fn map_region(
        &mut self,
        context: &mut KernelContext<'_>,
        address: VirtAddr,
        owner: &RegionRef<'a, 'ipl>,
        rights: Permissions,
    ) -> Result<(), DatError> {
        self.insert_region(
            context,
            address,
            owner,
            owner.get().physical(),
            None,
            rights,
        )
    }

    fn insert_region<const HELD: u8>(
        &self,
        context: &mut KernelContext<'_, HELD>,
        address: VirtAddr,
        owner: &RegionRef<'a, 'ipl>,
        physical: PhysRange,
        authority: Option<(&Lineage<'a, 'ipl>, PublishedUse)>,
        rights: Permissions,
    ) -> Result<(), DatError> {
        self.add_region_mapping(
            context,
            owner,
            physical,
            authority,
            rights,
            |held, retained, seal| {
                self.insert(
                    held,
                    address,
                    physical,
                    Granule::Page,
                    rights,
                    retained,
                    seal,
                )
            },
        )
    }

    fn add_region_mapping<T, E: From<DatError>, const HELD: u8>(
        &self,
        context: &mut KernelContext<'_, HELD>,
        owner: &RegionRef<'a, 'ipl>,
        physical: PhysRange,
        authority: Option<(&Lineage<'a, 'ipl>, PublishedUse)>,
        rights: Permissions,
        commit: impl FnOnce(
            &mut KernelContext<'_, REGION_MAPPING_RANK>,
            &mut Option<RegionMapping<'a, 'ipl>>,
            bool,
        ) -> Result<T, E>,
    ) -> Result<T, E> {
        let region = owner.get();
        let region_physical = region.physical();
        if physical.byte_len() != PAGE_BYTES
            || physical.start() < region_physical.start()
            || physical.end() > region_physical.end()
        {
            return Err(DatError::UnsupportedGranule.into());
        }
        if !region.initialized() {
            return Err(DatError::RegionUninitialized.into());
        }
        let mut retained = None;
        let result = region
            .mappings
            .try_with(context, |aliases, held| {
                let owner = owner.try_clone().map_err(DatError::from)?;
                let authority = match self.reserve_mapping_use(held, authority) {
                    Ok(authority) => authority,
                    Err(error) => {
                        owner.release(held, |_, _| {});
                        return Err(error.into());
                    }
                };
                retained = Some(RegionMapping {
                    owner,
                    physical,
                    authority,
                });
                if !aliases.permits(rights) {
                    return Err(DatError::MappingPermissions.into());
                }
                let next = aliases.with(rights).ok_or(DatError::MappingLimit)?;
                let value = commit(
                    held,
                    &mut retained,
                    next.executable() && !aliases.executable(),
                )?;
                *aliases = next;
                Ok(value)
            })
            .ok_or(DatError::EditContended)?;
        if let Some(retained) = retained {
            retained.owner.release(context, |_, _| {});
            if let Some(entry) = retained.authority {
                unsafe { self.frames.release_mapping_use(context, entry) };
            }
        }
        result
    }

    fn reserve_mapping_use<const HELD: u8>(
        &self,
        context: &mut KernelContext<'_, HELD>,
        authority: Option<(&Lineage<'a, 'ipl>, PublishedUse)>,
    ) -> Result<Option<NonNull<MappingUse>>, DatError> {
        match authority {
            Some((lineage, target)) => self
                .frames
                .reserve_mapping_use(context, self.pool, lineage, target),
            None => Ok(None),
        }
    }

    fn insert<const HELD: u8>(
        &self,
        context: &mut KernelContext<'_, HELD>,
        address: VirtAddr,
        physical: PhysRange,
        granule: Granule,
        rights: Permissions,
        region: &mut Option<RegionMapping<'a, 'ipl>>,
        seal_direct: bool,
    ) -> Result<(), DatError> {
        self.insert_with(
            context, address, physical, granule, rights, region, seal_direct,
            |_, leaf| Ok(leaf.publish()),
        )
    }

    fn insert_with<E: From<DatError>, const HELD: u8>(
        &self,
        context: &mut KernelContext<'_, HELD>,
        address: VirtAddr,
        physical: PhysRange,
        granule: Granule,
        rights: Permissions,
        region: &mut Option<RegionMapping<'a, 'ipl>>,
        seal_direct: bool,
        commit: impl FnOnce(
            &mut KernelContext<'_, HELD>,
            LeafCommit<'_, 'a, 'ipl>,
        ) -> Result<PublishedLeaf, E>,
    ) -> Result<(), E> {
        self.check_leaf(context, address, granule)?;
        let target = granule.level();
        let mut parent = self.root();
        loop {
            let entry = self.dat.load(parent, parent.level.index(address));
            if parent.level.is_invalid(entry) {
                break;
            }
            if parent.level == target || parent.level.leaf_granule(entry).is_some() {
                return Err(DatError::Conflict.into());
            }
            let level = parent.level.child().ok_or(DatError::TablePath(address))?;
            parent = parent.child(entry, level);
        }

        if parent.level.shift() < target.shift() {
            return Err(DatError::Conflict.into());
        }
        let mut branch = [parent; 5];
        let mut count = 0;
        let mut bottom = parent;
        let prepare = (|| -> Result<(), DatError> {
            while bottom.level != target {
                let child = bottom.level.child().ok_or(DatError::TablePath(address))?;
                // The root table charge pins this Space's Pool.
                let child = unsafe {
                    self.dat
                        .allocate_table(self.frames, self.pool, context, child, true)
                }?;
                count += 1;
                branch[count] = child;
                bottom = child;
            }
            if seal_direct {
                // A capability-backed insertion can resume through its caller.
                // Exclusive mappings complete synchronously for kernel callers.
                let admission = if region.is_some() {
                    DirectMapAdmission::Try
                } else {
                    DirectMapAdmission::Wait
                };
                self.dat.seal_direct(self.frames, context, physical, admission)?;
            }
            Ok(())
        })();
        let result = match prepare {
            Ok(()) => {
                let leaf = LeafCommit {
                    space: self,
                    address,
                    entry: target.space_leaf(physical.start(), rights, self.dat.iep),
                    branch: &branch[..=count],
                    region,
                };
                let result = commit(context, leaf);
                if result.is_err() && seal_direct {
                    self.dat.open_direct(self.frames, context, physical);
                }
                result.map(|_| ())
            }
            Err(error) => Err(error.into()),
        };
        if result.is_err() {
            for &table in &branch[1..=count] {
                self.dat.release_table(self.frames, self.pool, context, table, true);
            }
        }
        result
    }

    fn mapped_region(&self, slot: Slot) -> Option<&RegionRef<'a, 'ipl>> {
        self.region_mapping(slot).map(|mapping| &mapping.owner)
    }

    fn region_mapping(&self, slot: Slot) -> Option<&RegionMapping<'a, 'ipl>> {
        if slot.granule != Granule::Page {
            return None;
        }
        // The unique mapping owner or an exclusive borrow serializes
        // software access to the ownership slot.
        unsafe { (&*self.dat.region_slot(slot.table, slot.index)).as_ref() }
    }

    pub fn protect(
        &mut self,
        context: &mut KernelContext<'_>,
        address: VirtAddr,
        permissions: Permissions,
    ) -> Result<(), DatError> {
        let slot = self.mapping_slot(address)?;
        if let Some(mapping) = self.region_mapping(slot) {
            let scope = Some(self.invalidation_scope(context));
            return mapping.owner.get().mappings.with(context, |aliases, held| {
                self.protect_mapped_region(
                    held, address, slot, mapping.physical, aliases, permissions,
                    DirectMapAdmission::Wait, scope,
                )
            });
        }
        let scope = self.invalidation_scope(context);
        let base = slot.entry.physical(slot.granule);
        let replacement = slot.table.level.space_leaf(base, permissions, self.dat.iep);
        self.check_leaf(context, address, slot.granule)?;
        if replacement == slot.entry {
            return Ok(());
        }
        let backing = physical_range(base, slot.granule.bytes())?;
        let was_executable = self.is_executable(slot);
        if permissions == Permissions::ReadExecute && !was_executable {
            self.dat.seal_direct(self.frames, context, backing, DirectMapAdmission::Wait)?;
        }
        slot.invalidate(address, scope);
        if was_executable && permissions != Permissions::ReadExecute {
            self.dat.open_direct(self.frames, context, backing);
        }
        self.dat.store(slot.table, slot.index, replacement);
        serialize_execution();
        Ok(())
    }

    fn protect_mapped_region(
        &self,
        context: &mut KernelContext<'_, REGION_MAPPING_RANK>,
        address: VirtAddr,
        mut slot: Slot,
        physical: PhysRange,
        aliases: &mut RegionMappings,
        permissions: Permissions,
        admission: DirectMapAdmission,
        scope: Option<InvalidationScope>,
    ) -> Result<(), DatError> {
        let previous = self.permissions(slot);
        if permissions == previous {
            return Ok(());
        }
        let others = aliases.without(previous);
        if !others.permits(permissions) {
            return Err(DatError::MappingPermissions);
        }
        self.check_leaf(context, address, slot.granule)?;
        let next = others.with(permissions).ok_or(DatError::MappingLimit)?;
        if next.executable() && !aliases.executable() {
            self.dat.seal_direct(self.frames, context, physical, admission)?;
        }
        let leaf = |rights| slot.table.level.space_leaf(physical.start(), rights, self.dat.iep);
        if scope == Some(InvalidationScope::Configuration)
            && matches!(
                (previous, permissions),
                (Permissions::ReadWrite, Permissions::ReadExecute)
                    | (Permissions::ReadExecute, Permissions::ReadWrite)
            )
        {
            // A remote CPU can use its old translation during the purge.
            // Drain it through an intermediate read-only, NX entry before
            // granting the opposite permission.
            let neutral = leaf(Permissions::ReadOnly);
            self.replace_user_leaf(slot, address, neutral, scope);
            slot.entry = neutral;
        }
        self.replace_user_leaf(slot, address, leaf(permissions), scope);
        if aliases.executable() && !next.executable() {
            self.dat.open_direct(self.frames, context, physical);
        }
        *aliases = next;
        Ok(())
    }

    fn replace_user_leaf(
        &self,
        slot: Slot,
        address: VirtAddr,
        replacement: Entry,
        scope: Option<InvalidationScope>,
    ) {
        if slot.entry == replacement {
            return;
        }
        match scope {
            Some(InvalidationScope::Local) => {
                // The Space has no peer translations and the edit lock excludes
                // first attachment while the entry is invalid.
                slot.invalidate(address, InvalidationScope::Local);
                self.dat.store(slot.table, slot.index, replacement);
                serialize_execution();
            }
            Some(InvalidationScope::Configuration) => self.dat.replace_attached(
                slot.table,
                slot.index,
                slot.entry,
                replacement,
                address,
            ),
            None => {
                // Quiescence closed attachment admission and every prior
                // translation user acknowledged a local purge.
                self.dat.store(slot.table, slot.index, replacement);
                serialize_execution();
            }
        }
    }

    fn mapping_slot(&self, address: VirtAddr) -> Result<Slot, DatError> {
        let slot = self
            .dat
            .lookup(self.root(), address)
            .ok_or(DatError::Unmapped)?;
        self.check_address(address, slot.granule)?;
        Ok(slot)
    }

    fn region_leaf(&self, address: VirtAddr) -> Result<Slot, DatError> {
        let slot = self.mapping_slot(address)?;
        self.mapped_region(slot).ok_or(DatError::BackingMismatch)?;
        Ok(slot)
    }

    /// Detach a mapping. Only an exclusive mapping returns a backing lease.
    pub fn unmap(
        &mut self,
        context: &mut KernelContext<'_>,
        address: VirtAddr,
    ) -> Result<Option<Backing<'a, 'ipl>>, DatError> {
        let slot = self.mapping_slot(address)?;
        let scope = self.invalidation_scope(context);
        if self.mapped_region(slot).is_some() {
            self.detach_region(context, address, slot, scope);
            return Ok(None);
        }
        let base = slot.entry.physical(slot.granule);
        let physical = physical_range(base, slot.granule.bytes())?;
        slot.invalidate(address, scope);
        if self.is_executable(slot) {
            self.dat.open_direct(self.frames, context, physical);
        }
        match slot.granule {
            Granule::Segment => self.segment_leaves -= 1,
            Granule::Region => self.region_leaves -= 1,
            Granule::Page => {}
        }
        self.prune_empty(context, address, slot.table, Some(scope));
        // Invalidation completed before the exclusive lease is returned.
        let run = unsafe { self.frames.recover_run(physical, PoolId::Root) }
            .unwrap_or_else(|| terminate(Some(DatError::FrameOwnership(base).record())));
        Ok(Some(Backing {
            run,
            granule: slot.granule,
        }))
    }

    fn remove_quiesced_leaf(
        &self,
        context: &mut KernelContext<'_, SPACE_EDIT_RANK>,
        address: VirtAddr,
        slot: Slot,
    ) {
        self.remove_regions(context, address, core::slice::from_ref(&slot), None);
        self.prune_empty(context, address, slot.table, None);
    }

    fn detach_region<const HELD: u8>(
        &self,
        context: &mut KernelContext<'_, HELD>,
        address: VirtAddr,
        slot: Slot,
        scope: InvalidationScope,
    ) {
        if scope == InvalidationScope::Configuration
            && !self.is_executable(slot)
            && slot.table.level != self.root_level
        {
            if self.table_empty_except(slot.table, slot.index) {
                self.remove_page_table(context, address, slot.table, core::slice::from_ref(&slot));
                return;
            }
        }
        self.remove_regions(context, address, core::slice::from_ref(&slot), Some(scope));
        self.prune_empty(context, address, slot.table, Some(scope));
    }

    fn remove_regions<const HELD: u8>(
        &self,
        context: &mut KernelContext<'_, HELD>,
        address: VirtAddr,
        slots: &[Slot],
        scope: Option<InvalidationScope>,
    ) {
        let first = slots[0];
        #[cfg(feature = "ipl-tests")]
        let invalidate = Probe::start(context.cpu().logical_id, Phase::LeafInvalidation);
        match scope {
            Some(scope) if slots.len() == 1 => first.invalidate(address, scope),
            Some(scope) => {
                // All entries still contain their old frame addresses.
                unsafe {
                    dat::invalidate_pages(first.table.origin, address, (slots.len() - 1) as u8, scope)
                };
            }
            None => {
                for slot in slots {
                    self.dat.store(slot.table, slot.index, Level::Page.invalid());
                }
                serialize_execution();
            }
        }
        #[cfg(feature = "ipl-tests")]
        drop(invalidate);
        #[cfg(feature = "ipl-tests")]
        crate::ipl_tests::budget_timing::record_leaf_invalidation(
            context.cpu().logical_id,
            slots.len(),
        );
        #[cfg(feature = "ipl-tests")]
        let release = Probe::start(context.cpu().logical_id, Phase::MappingRelease);
        for &slot in slots {
            self.release_region(context, slot);
        }
        #[cfg(feature = "ipl-tests")]
        drop(release);
    }

    fn remove_page_table<const HELD: u8>(
        &self,
        context: &mut KernelContext<'_, HELD>,
        address: VirtAddr,
        table: Table,
        mappings: &[Slot],
    ) {
        let branch = self.detach_table(context, address, table, Some(InvalidationScope::Configuration));
        #[cfg(feature = "ipl-tests")]
        let _release = Probe::start(context.cpu().logical_id, Phase::MappingRelease);
        for &slot in mappings {
            self.release_region(context, slot);
        }
        #[cfg(feature = "ipl-tests")]
        drop(_release);
        self.release_detached_tables(context, branch);
    }

    fn release_region<const HELD: u8>(&self, context: &mut KernelContext<'_, HELD>, slot: Slot) {
        // The leaf has been invalidated or the entire Space retired.
        let owner = unsafe { self.dat.region_slot(slot.table, slot.index).replace(None) };
        let Some(owner) = owner else {
            terminate(Some(
                DatError::FrameOwnership(slot.entry.physical(slot.granule)).record(),
            ));
        };
        self.release_mapping(context, owner, self.permissions(slot));
    }

    fn release_mapping<const HELD: u8>(
        &self,
        context: &mut KernelContext<'_, HELD>,
        mapping: RegionMapping<'a, 'ipl>,
        permissions: Permissions,
    ) {
        let region = mapping.owner.get();
        region.mappings.with(context, |aliases, held| {
            let next = aliases.without(permissions);
            if aliases.executable() && !next.executable() {
                self.dat.open_direct(self.frames, held, mapping.physical);
            }
            *aliases = next;
        });
        mapping.owner.release(context, |_, _| {});
        if let Some(entry) = mapping.authority {
            unsafe { self.frames.release_mapping_use(context, entry) };
        }
    }

    fn invalidation_scope<const HELD: u8>(
        &self,
        context: &KernelContext<'_, HELD>,
    ) -> InvalidationScope {
        self.invalidation_scope_for(context, &self.current_version().history)
    }

    fn invalidation_scope_for<const HELD: u8>(
        &self,
        context: &KernelContext<'_, HELD>,
        history: &CpuHistory,
    ) -> InvalidationScope {
        let cpu = context.cpu();
        // Live edits hold the Space edit lock, which also orders the first
        // attachment on each CPU. Exclusive/retired Spaces cannot acquire
        // another execution reference while this decision is in use.
        if cpu.facilities.has(Facility::LocalTlbClearing) && history.local(cpu.logical_id) {
            InvalidationScope::Local
        } else {
            InvalidationScope::Configuration
        }
    }

    fn is_executable(&self, slot: Slot) -> bool {
        slot.table.level.space_executable(slot.entry, self.dat.iep)
    }

    fn permissions(&self, slot: Slot) -> Permissions {
        if self.is_executable(slot) {
            Permissions::ReadExecute
        } else if slot.entry.writable() {
            Permissions::ReadWrite
        } else {
            Permissions::ReadOnly
        }
    }

    fn prune_empty<const HELD: u8>(
        &self,
        context: &mut KernelContext<'_, HELD>,
        address: VirtAddr,
        leaf: Table,
        scope: Option<InvalidationScope>,
    ) {
        if leaf.level == self.root_level {
            return;
        }
        if self.table_empty(context, address, leaf) {
            let branch = self.detach_table(context, address, leaf, scope);
            self.release_detached_tables(context, branch);
        }
    }

    fn reclaim_page_table<const HELD: u8>(
        &self,
        context: &mut KernelContext<'_, HELD>,
        address: VirtAddr,
        scope: Option<InvalidationScope>,
    ) {
        if let Err(table) = self.dat.walk(self.root(), address)
            && table.level == Level::Page
        {
            self.prune_empty(context, address, table, scope);
        }
    }

    fn table_empty<const HELD: u8>(
        &self,
        _context: &KernelContext<'_, HELD>,
        address: VirtAddr,
        table: Table,
    ) -> bool {
        #[cfg(feature = "ipl-tests")]
        let _scan = Probe::start(_context.cpu().logical_id, Phase::TableScan);
        // Range unmap advances in address order. Check later entries first.
        let (prefix, suffix) = self.dat.entries(table).split_at(table.level.index(address));
        suffix
            .iter()
            .chain(prefix)
            .all(|word| table.level.is_invalid(Entry(word.load(Ordering::Relaxed))))
    }

    // The leaf and all branches selected above it have no mappings that
    // should survive. Invalidate the highest such entry and its descendants.
    fn detach_table<const HELD: u8>(
        &self,
        _context: &mut KernelContext<'_, HELD>,
        address: VirtAddr,
        leaf: Table,
        scope: Option<InvalidationScope>,
    ) -> heapless::Vec<Table, 4> {
        #[cfg(feature = "ipl-tests")]
        let _reclaim = Probe::start(_context.cpu().logical_id, Phase::TableReclaim);
        let mut path: heapless::Vec<Table, 4> = heapless::Vec::new();
        let mut parent = self.root();
        while parent.level != leaf.level {
            let entry = self.dat.load(parent, parent.level.index(address));
            let Some(child) = parent.level.child().filter(|_| {
                !parent.level.is_invalid(entry) && parent.level.leaf_granule(entry).is_none()
            }) else {
                terminate(Some(DatError::TablePath(address).record()));
            };
            assert!(path.push(parent).is_ok());
            parent = parent.child(entry, child);
        }
        if parent.origin != leaf.origin {
            terminate(Some(DatError::TablePath(address).record()));
        }

        let mut detached = heapless::Vec::new();
        assert!(detached.push(leaf).is_ok());
        let mut parent = path.pop().unwrap();
        while !path.is_empty() {
            let index = parent.level.index(address);
            if !self.table_empty_except(parent, index) {
                break;
            }
            assert!(detached.push(parent).is_ok());
            parent = path.pop().unwrap();
        }

        #[cfg(feature = "ipl-tests")]
        let _invalidation = Probe::start(_context.cpu().logical_id, Phase::SubtreeInvalidation);
        if scope.is_none() {
            // Every hardware attachment returned and purged its TLB.
            self.dat.store(parent, parent.level.index(address), parent.level.invalid());
            serialize_execution();
        } else if parent.level == Level::RegionFirst {
            // Hyperion 4.9 decodes the wrong index bits for region-first
            // IDTE. CSPG addresses the exact entry and covers the subtree.
            let index = parent.level.index(address);
            let entry = self.dat.load(parent, index);
            self.dat.replace_attached(parent, index, entry, parent.level.invalid(), address);
        } else {
            // Facilities 4 and 5 affect selectivity. Facility 3, checked when
            // constructing this Space, supplies IDTE even when they are absent.
            unsafe { dat::invalidate_table_entry(parent.level, parent.origin, address, scope.unwrap()) };
        }
        detached
    }

    fn table_empty_except(&self, table: Table, index: usize) -> bool {
        let (prefix, suffix) = self.dat.entries(table).split_at(index);
        suffix[1..]
            .iter()
            .chain(prefix)
            .all(|word| table.level.is_invalid(Entry(word.load(Ordering::Relaxed))))
    }

    fn release_detached_tables<const HELD: u8>(
        &self,
        context: &mut KernelContext<'_, HELD>,
        tables: heapless::Vec<Table, 4>,
    ) {
        #[cfg(feature = "ipl-tests")]
        let _reclaim = Probe::start(context.cpu().logical_id, Phase::TableReclaim);
        for table in tables {
            self.dat.release_table(self.frames, self.pool, context, table, true);
        }
    }

    pub fn destroy(mut self, context: &mut KernelContext<'_>) {
        self.destroy_tables(context);
    }

    fn destroy_tables<const RANK: u8>(&mut self, context: &mut KernelContext<'_, RANK>) {
        if let Some(retired) = self.edit.get_mut().retired_root.take() {
            retired.invalidate(self, context);
            retired.release(self, context);
        }
        let mut cursor = self.begin_destroy(context);
        while !self.drain_step(context, &mut cursor) {}
    }

    fn begin_destroy<const RANK: u8>(&self, context: &KernelContext<'_, RANK>) -> TableDrain {
        // Clear any cached root designation before returning even an empty root.
        let scope = self.invalidation_scope(context);
        unsafe { dat::clear_asce(self.asce(), scope) };
        TableDrain::new()
    }

    fn drain_step<const RANK: u8>(
        &self,
        context: &mut KernelContext<'_, RANK>,
        cursor: &mut TableDrain,
    ) -> bool {
        let (next, parents) = cursor.path.split_last_mut().unwrap();
        let mut table = self.root();
        for &parent in parents.iter() {
            let entry = self.dat.load(table, usize::from(parent) - 1);
            table = table.child(entry, table.level.child().unwrap());
        }
        let first = usize::from(*next);
        if first == table.level.entries() {
            cursor.path.pop();
            self.dat.release_table(self.frames, self.pool, context, table, true);
            return cursor.path.is_empty();
        }
        // Bound the scan even when most of the remaining table is empty.
        let stop = (first + 32).min(table.level.entries());
        for index in first..stop {
            *next += 1;
            let entry = self.dat.load(table, index);
            if table.level.is_invalid(entry) {
                continue;
            }
            if let Some(granule) = table.level.leaf_granule(entry) {
                let slot = Slot {
                    table,
                    index,
                    entry,
                    granule,
                };
                if self.mapped_region(slot).is_some() {
                    self.release_region(context, slot);
                    return false;
                }
                // The root-wide invalidation drained all hardware users.
                let run = unsafe {
                    reclaim_run(
                        self.frames,
                        entry.physical(granule),
                        granule.bytes(),
                        PoolId::Root,
                    )
                };
                if self.is_executable(slot) {
                    self.dat.open_direct(self.frames, context, run.physical());
                }
                unsafe { run.release(context) };
            } else if table.level.child().is_some() {
                assert!(cursor.path.push(0).is_ok());
            }
            break;
        }
        false
    }
}

// The caller holds the attachment or the edit lock through restoration of CR1.
fn with_recorded_primary<R>(asce: Asce, operation: impl FnOnce() -> R) -> R {
    irq::with_disabled(|| {
        let restore = RestorePrimary(unsafe { Cr1::read() });
        unsafe { Cr1::from(asce).write() };
        let value = operation();
        drop(restore);
        value
    })
}

struct RestorePrimary(Cr1);

impl Drop for RestorePrimary {
    fn drop(&mut self) {
        unsafe { self.0.write() };
    }
}
