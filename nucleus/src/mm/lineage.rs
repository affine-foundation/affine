// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

use super::dat::PublishedSpace;
use super::{
    boot::PAGE_SIZE,
    frames::{FrameAllocator, FrameRun},
    pool::{PoolError, PoolId},
};
use crate::sync::KernelContext;
use crate::sys::{objects::PublishedThread, signal::PublishedSignal};
use crate::sys::{objects::ThreadRef, signal::SignalRef};
use affine_uf::{address::VirtAddr, object::Handle, status::StatusCode};
use core::{
    cell::{Cell, UnsafeCell},
    mem::MaybeUninit,
    num::NonZeroU64,
    ptr::{self, NonNull},
    sync::atomic::{AtomicU64, AtomicUsize, Ordering},
};
use intrusive_collections::{
    KeyAdapter, LinkedList, LinkedListAtomicLink, RBTree, RBTreeAtomicLink, UnsafeRef,
    intrusive_adapter,
};

pub const RECORDS_PER_PAGE: usize = 22;
const SLOTS: usize = RECORDS_PER_PAGE;
const VACANT: u64 = u64::MAX >> (64 - SLOTS);
pub const RELEASE_BATCH: usize = 16;
pub const REVOCATION_BATCH: u64 = 16;

pub(super) struct Record {
    retired: LinkedListAtomicLink,
    orphan: Cell<Option<u64>>,
    indexed: RBTreeAtomicLink,
    children: Cell<usize>,
    slot: Cell<Option<CapabilitySlot>>,
    page: NonNull<Page>,
    references: AtomicUsize,
    parent: Option<NonNull<Record>>,
    parent_epoch: u64,
    epoch: AtomicU64,
    root: NonZeroU64,
    identity: NonZeroU64,
    sweep: Cell<Sweep>,
}

#[derive(Clone, Copy, Default)]
struct Sweep {
    after: u64,
    limit: u64,
    probe: Option<Probe>,
}

#[derive(Clone, Copy)]
struct Probe {
    identity: NonZeroU64,
    ancestor: Option<NonZeroU64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SweepStep {
    Continue,
    Installed(CapabilitySlot),
    Retained,
    End,
}

/// Identify a slot without granting access to its owner or storage.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CapabilitySlot {
    pub cspace: NonZeroU64,
    pub(crate) descriptor: Option<NonNull<()>>,
    pub handle: Handle,
}

#[derive(Clone, Copy)]
pub(crate) enum SignalUseKind {
    PortBinding,
    PoolThreshold,
    Timer,
}

#[derive(Clone, Copy)]
pub(crate) enum PublishedUse {
    Signal(PublishedSignal, SignalUseKind),
    FaultPort(PublishedThread),
    DeviceTransfer(NonNull<()>),
    DeviceDma(NonNull<()>),
    Mapping(PublishedSpace, VirtAddr),
    Reply(
        NonNull<()>,
        NonNull<crate::sys::port::Wait<'static, 'static>>,
    ),
    PortWait(
        NonNull<()>,
        NonNull<crate::sys::port::Wait<'static, 'static>>,
    ),
    SignalWait(
        PublishedSignal,
        NonNull<crate::sys::port::Wait<'static, 'static>>,
    ),
    FutexWait(NonNull<()>, NonNull<crate::sys::futex::Wait>),
    Window(PublishedThread),
}

pub(super) enum UseOwner<'a, 'ipl> {
    Signal(SignalRef<'a, 'ipl>, SignalUseKind),
    FaultPort(ThreadRef<'a, 'ipl>),
    DeviceTransfer(crate::sys::device::DeviceRef<'a, 'ipl>),
    DeviceDma(crate::sys::device::DeviceRef<'a, 'ipl>),
    Mapping(super::dat::SpaceRef<'a, 'ipl>, VirtAddr),
    Reply(crate::sys::port::PortRef<'a, 'ipl>, usize),
    PortWait(crate::sys::port::PortRef<'a, 'ipl>, usize),
    SignalWait(SignalRef<'a, 'ipl>, usize),
    FutexWait(super::region::RegionRef<'a, 'ipl>, usize),
    Window(ThreadRef<'a, 'ipl>),
}

/// One embedded registration per derived capability authorizing a live use.
/// The use index lock protects the link and registration as a unit.
pub(crate) struct LiveUse {
    link: RBTreeAtomicLink,
    binding: Cell<Option<UseLocation>>,
}

#[derive(Clone, Copy)]
struct UseLocation {
    lineage: NonZeroU64,
    target: PublishedUse,
}

impl LiveUse {
    pub const fn new() -> Self {
        Self {
            link: RBTreeAtomicLink::new(),
            binding: Cell::new(None),
        }
    }

    pub(super) fn is_registered(&self) -> bool {
        self.binding.get().is_some()
    }

    pub(super) fn target(&self, lineage: NonZeroU64) -> Option<PublishedUse> {
        let location = self.binding.get()?;
        (location.lineage == lineage).then_some(location.target)
    }

    pub(super) fn matches(&self, lineage: NonZeroU64) -> bool {
        self.binding
            .get()
            .is_some_and(|location| location.lineage == lineage)
    }

    /// The owner pins both the authorizing lineage and the embedded entry
    /// until it removes the publication under this same index lock.
    pub(super) unsafe fn register(
        &self,
        index: &mut Uses,
        lineage: NonZeroU64,
        target: PublishedUse,
    ) {
        debug_assert!(!self.is_registered());
        self.binding.set(Some(UseLocation { lineage, target }));
        index.insert(unsafe { UnsafeRef::from_raw(self) });
    }

    pub(super) unsafe fn unregister(&self, index: &mut Uses) {
        if self.is_registered() {
            unsafe { index.cursor_mut_from_ptr(self) }.remove();
            self.binding.set(None);
        }
    }
}

unsafe impl Send for LiveUse {}
unsafe impl Sync for LiveUse {}

intrusive_adapter!(pub(super) IndexedUse = UnsafeRef<LiveUse>: LiveUse { link => RBTreeAtomicLink });
pub(super) type Uses = RBTree<IndexedUse>;

impl KeyAdapter<'_> for IndexedUse {
    type Key = (NonZeroU64, usize);

    fn get_key(&self, entry: &LiveUse) -> Self::Key {
        (
            entry.binding.get().unwrap().lineage,
            ptr::from_ref(entry).addr(),
        )
    }
}

/// An installed DAT leaf owns one slot until hardware invalidation finishes.
/// Root-authorized leaves do not reserve a slot.
pub(super) struct MappingUse {
    pub entry: LiveUse,
    pub lineage: RetainedLineage,
    pub identity: NonZeroU64,
    pub page: NonNull<MappingUsePage>,
}

const MAPPING_SLOTS: usize = 50;
const MAPPING_VACANT: u64 = u64::MAX >> (64 - MAPPING_SLOTS);

pub(super) struct MappingUsePage {
    link: LinkedListAtomicLink,
    pub pool: PoolId,
    pub first: usize,
    vacant: Cell<u64>,
    slots: UnsafeCell<[MaybeUninit<MappingUse>; MAPPING_SLOTS]>,
}

const _: () = assert!(size_of::<MappingUsePage>() <= PAGE_SIZE as usize);

// The allocator lock serializes slab allocation, retirement and linkage.
unsafe impl Send for MappingUsePage {}
unsafe impl Sync for MappingUsePage {}

intrusive_adapter!(pub(super) AvailableMappingPage = UnsafeRef<MappingUsePage>: MappingUsePage { link => LinkedListAtomicLink });
pub(super) type AvailableMappingPages = LinkedList<AvailableMappingPage>;

impl MappingUsePage {
    pub fn new(pool: PoolId, first: usize) -> Self {
        Self {
            link: LinkedListAtomicLink::new(),
            pool,
            first,
            vacant: Cell::new(MAPPING_VACANT),
            slots: UnsafeCell::new([const { MaybeUninit::uninit() }; MAPPING_SLOTS]),
        }
    }

    /// The allocator lock reserves a vacant slot on this page.
    pub unsafe fn allocate(
        &self,
        identity: NonZeroU64,
        lineage: RetainedLineage,
    ) -> (NonNull<MappingUse>, bool) {
        let index = self.vacant.get().trailing_zeros();
        let remaining = self.vacant.get() & !(1 << index);
        self.vacant.set(remaining);
        let entry = unsafe { self.slots.get().cast::<MappingUse>().add(index as usize) };
        unsafe {
            entry.write(MappingUse {
                entry: LiveUse::new(),
                identity,
                lineage,
                page: NonNull::from(self),
            });
            (NonNull::new_unchecked(entry), remaining == 0)
        }
    }

    /// The edit owner detached the mapping and removed its index entry.
    pub unsafe fn free(&self, entry: NonNull<MappingUse>) -> (RetainedLineage, bool, bool) {
        let index = unsafe {
            entry
                .as_ptr()
                .offset_from(self.slots.get().cast::<MappingUse>())
        };
        let vacant = self.vacant.get();
        let updated = vacant | (1 << index);
        self.vacant.set(updated);
        let lineage = unsafe { entry.as_ptr().read() }.lineage;
        (lineage, vacant == 0, updated == MAPPING_VACANT)
    }
}

impl Record {
    /// The allocator lock covers both reads and updates of the location.
    pub(super) unsafe fn set_slot(&self, slot: Option<CapabilitySlot>) {
        self.slot.set(slot);
    }

    #[cfg(feature = "ipl-tests")]
    pub(super) unsafe fn slot(&self) -> Option<CapabilitySlot> {
        self.slot.get()
    }

    /// The frame allocator lock serializes reverse lineage membership.
    pub(super) unsafe fn register_child(&self) {
        self.children.set(self.children.get() + 1);
    }

    /// The parent reference remains live until after this unlink.
    /// The caller holds the frame allocator lock.
    pub(super) unsafe fn unlink(&self) {
        debug_assert_eq!(self.children.get(), 0);
        if let Some(parent) = self.parent {
            let parent = unsafe { parent.as_ref() };
            parent.children.set(parent.children.get() - 1);
        }
    }

    pub(super) fn admits_use(&self) -> bool {
        let mut current = self;
        while let Some(parent) = current.parent {
            // The current record owns a reference to its parent.
            let parent = unsafe { parent.as_ref() };
            if parent.epoch.load(Ordering::Acquire) != current.parent_epoch {
                return false;
            }
            current = parent;
        }
        true
    }

    pub(super) fn derivation_epoch(&self) -> Result<u64, StatusCode> {
        if !self.admits_use() {
            return Err(StatusCode::CAP_REVOKED);
        }
        let epoch = self.epoch.load(Ordering::Acquire);
        if epoch & 1 != 0 {
            return Err(StatusCode::BUSY);
        }
        Ok(epoch)
    }

    pub(super) unsafe fn begin_revocation(&self, limit: u64) -> Result<u64, StatusCode> {
        if !self.admits_use() {
            return Err(StatusCode::CAP_REVOKED);
        }
        let epoch = self.epoch.load(Ordering::Relaxed);
        if epoch & 1 != 0 {
            return Ok(epoch);
        }
        if epoch >= u64::MAX - 1 {
            return Err(StatusCode::LIMIT_EXCEEDED);
        }
        self.sweep.set(Sweep {
            after: self.identity.get(),
            limit,
            probe: None,
        });
        self.epoch.store(epoch + 1, Ordering::Release);
        Ok(epoch + 1)
    }

    pub(super) unsafe fn complete_revocation(&self, started: u64) -> Result<(), StatusCode> {
        if started & 1 == 0 || started == u64::MAX {
            return Err(StatusCode::INVALID_ARGUMENT);
        }
        // Only the allocator lock can change reverse lineage membership.
        if self.children.get() != 0 {
            return Err(StatusCode::BUSY);
        }
        self.epoch
            .compare_exchange(started, started + 1, Ordering::Release, Ordering::Relaxed)
            .map(|_| ())
            .map_err(|_| StatusCode::VALUE_CHANGED)
    }

    pub(super) unsafe fn sweep(
        &self,
        index: &LineageIndex,
        epoch: u64,
    ) -> Result<SweepStep, StatusCode> {
        use intrusive_collections::Bound;
        if epoch & 1 == 0 || self.epoch.load(Ordering::Relaxed) != epoch {
            return Err(StatusCode::VALUE_CHANGED);
        }
        let mut cursor = self.sweep.get();
        let mut probe = match cursor.probe {
            Some(probe) => probe,
            None => {
                let key = (self.root.get(), cursor.after);
                let next = index.lower_bound(Bound::Excluded(&key));
                let Some(next) = next.get() else {
                    return Ok(SweepStep::End);
                };
                if next.root != self.root || next.identity.get() > cursor.limit {
                    return Ok(SweepStep::End);
                }
                Probe {
                    identity: next.identity,
                    ancestor: Some(next.identity),
                }
            }
        };
        let candidate = index.find(&(self.root.get(), probe.identity.get()));
        if let Some(candidate) = candidate.get() {
            let mut belongs = true;
            if let Some(ancestor) = probe.ancestor {
                let position = index.find(&(self.root.get(), ancestor.get()));
                // A live candidate pins every ancestor under the index lock.
                let mut current = position.get().unwrap();
                for _ in 0..RELEASE_BATCH {
                    let Some(parent) = current.parent else {
                        belongs = false;
                        break;
                    };
                    let parent = unsafe { parent.as_ref() };
                    if parent.identity == self.identity {
                        belongs = current.parent_epoch != epoch;
                        probe.ancestor = None;
                        break;
                    }
                    current = parent;
                    probe.ancestor = Some(current.identity);
                }
            }
            if belongs {
                let step = if probe.ancestor.is_some() {
                    Some(SweepStep::Continue)
                } else if let Some(slot) = candidate.slot.get() {
                    Some(SweepStep::Installed(slot))
                } else if candidate.references.load(Ordering::Acquire) > candidate.children.get() {
                    // A retained use or an install in flight still owns the
                    // record. Keep the target until its owner removes it.
                    Some(SweepStep::Retained)
                } else {
                    None
                };
                if let Some(step) = step {
                    cursor.probe = Some(probe);
                    self.sweep.set(cursor);
                    return Ok(step);
                }
            }
        }
        cursor.after = probe.identity.get();
        cursor.probe = None;
        self.sweep.set(cursor);
        Ok(SweepStep::Continue)
    }

    pub(super) fn swept_descendant(&self, epoch: u64) -> Option<NonZeroU64> {
        if epoch & 1 == 0 || self.epoch.load(Ordering::Relaxed) != epoch {
            return None;
        }
        let probe = self.sweep.get().probe?;
        probe.ancestor.is_none().then_some(probe.identity)
    }

    pub(super) fn descendant_slot<'index>(
        &self,
        index: &'index LineageIndex,
        epoch: u64,
    ) -> Option<(CapabilitySlot, NonNull<Record>)> {
        let identity = self.swept_descendant(epoch)?;
        let cursor = index.find(&(self.root.get(), identity.get()));
        let descendant = cursor.get()?;
        Some((descendant.slot.get()?, NonNull::from(descendant)))
    }

    pub(super) fn key(&self) -> LineageKey {
        (self.root.get(), self.identity.get())
    }

    pub(super) fn identity(&self) -> NonZeroU64 {
        self.identity
    }

    pub(super) fn queue_revocation(&self, epoch: u64) -> bool {
        if self.epoch.load(Ordering::Relaxed) != epoch {
            return false;
        }
        // The allocator lock protects both this marker and the queue link.
        // Another caller can finish the queued epoch before the worker sees
        // it. Update that entry in place and keep its existing reference.
        self.orphan.replace(Some(epoch)).is_none()
    }

    pub(super) fn dequeue_revocation(&self) -> u64 {
        self.orphan.take().unwrap()
    }

    #[cfg(feature = "ipl-tests")]
    fn revoked_by(&self, branch: NonNull<Self>) -> bool {
        let mut current = self;
        while let Some(parent) = current.parent {
            // This record's parent reference owns the next record.
            let parent_record = unsafe { parent.as_ref() };
            if parent == branch {
                return parent_record.epoch.load(Ordering::Acquire) != current.parent_epoch;
            }
            current = parent_record;
        }
        false
    }
}

// Only the allocator lock accesses retirement linkage. Other CPUs can
// retain the live record and read its immutable fields.
unsafe impl Send for Record {}
unsafe impl Sync for Record {}

intrusive_adapter!(pub(super) RetiredRecord = UnsafeRef<Record>: Record { retired => LinkedListAtomicLink });
pub(super) type RetiredRecords = LinkedList<RetiredRecord>;
intrusive_adapter!(pub(super) LineageRecords = UnsafeRef<Record>: Record { indexed => RBTreeAtomicLink });
pub(super) type LineageIndex = RBTree<LineageRecords>;
pub(super) type LineageKey = (u64, u64);

impl KeyAdapter<'_> for LineageRecords {
    type Key = LineageKey;

    fn get_key(&self, record: &Record) -> Self::Key {
        record.key()
    }
}

pub(super) type FirstDerivation = (NonNull<Record>, NonNull<Record>);

pub(super) struct Page {
    link: LinkedListAtomicLink,
    pub pool: PoolId,
    pub first: usize,
    vacant: Cell<u64>,
    slots: UnsafeCell<[MaybeUninit<Record>; SLOTS]>,
}

const _: () = assert!(size_of::<Page>() <= PAGE_SIZE as usize);

// The allocator lock owns the link, vacancy bits and initialization.
// Published records keep the page live and only share immutable ancestry
// and atomic references across CPUs.
unsafe impl Send for Page {}
unsafe impl Sync for Page {}

intrusive_adapter!(pub(super) AvailablePage = UnsafeRef<Page>: Page { link => LinkedListAtomicLink });
pub(super) type AvailablePages = LinkedList<AvailablePage>;

impl Page {
    pub fn new(pool: PoolId, first: usize) -> Self {
        Self {
            link: LinkedListAtomicLink::new(),
            pool,
            first,
            vacant: Cell::new(VACANT),
            slots: UnsafeCell::new([const { MaybeUninit::uninit() }; SLOTS]),
        }
    }

    pub unsafe fn allocate(
        &self,
        root: NonZeroU64,
        identity: NonZeroU64,
        parent: Option<NonNull<Record>>,
        parent_epoch: u64,
        references: usize,
    ) -> (NonNull<Record>, bool) {
        let vacant = self.vacant.get();
        let bit = vacant.trailing_zeros() as usize;
        let vacant = vacant & !(1 << bit);
        self.vacant.set(vacant);
        // The allocator lock reserves this exact slot before publication.
        let slot = unsafe { self.slots.get().cast::<Record>().add(bit) };
        unsafe {
            slot.write(Record {
                retired: LinkedListAtomicLink::new(),
                orphan: Cell::new(None),
                indexed: RBTreeAtomicLink::new(),
                children: Cell::new(0),
                slot: Cell::new(None),
                page: NonNull::from(self),
                references: AtomicUsize::new(references),
                parent,
                parent_epoch,
                epoch: AtomicU64::new(0),
                root,
                identity,
                sweep: Cell::new(Sweep::default()),
            })
        };
        (unsafe { NonNull::new_unchecked(slot) }, vacant == 0)
    }

    pub(super) fn page(&self) -> NonNull<Page> {
        NonNull::from(self)
    }

    pub unsafe fn free(&self, slot: NonNull<Record>) -> (bool, bool) {
        // The final reference retired this slot and the allocator
        // lock excludes a concurrent allocation of it.
        let base = self.slots.get().cast::<Record>();
        let index = unsafe { slot.as_ptr().offset_from(base) } as usize;
        let vacant = self.vacant.get();
        let updated = vacant | (1 << index);
        unsafe { slot.as_ptr().drop_in_place() };
        self.vacant.set(updated);
        (vacant == 0, updated == VACANT)
    }
}

/// A sole root materializes its record on the first derivation. Each
/// descendant pins its immediate parent, including a materialized root.
#[must_use]
#[derive(Default)]
pub struct Lineage<'a, 'ipl>(Option<Derivation<'a, 'ipl>>);

/// Scheduler continuations identify an epoch without extending a
/// descendant's lifetime across dispatches.
pub struct Revocation<'a, 'ipl> {
    allocator: &'a FrameAllocator<'ipl>,
    branch: LineageKey,
    epoch: u64,
}

pub enum RevocationStep {
    Progress,
    Pending,
    Complete,
}

impl<'a, 'ipl> Revocation<'a, 'ipl> {
    pub fn begin(
        context: &mut KernelContext<'_>,
        lineage: &Lineage<'a, 'ipl>,
    ) -> Result<Option<Self>, StatusCode> {
        let Some(node) = &lineage.0 else {
            return Ok(None);
        };
        let epoch = lineage.begin_revocation(context)?;
        Ok(Some(Self::from_record(
            node.allocator,
            unsafe { node.record.as_ref() },
            epoch,
        )))
    }

    pub fn step(&self, context: &mut KernelContext<'_>) -> RevocationStep {
        let lineage = match self.allocator.try_pin_revocation(context, self.branch) {
            Some(Ok(Some(lineage))) => lineage,
            // A retired branch has no live descendants. Its incarnation is never reused.
            Some(Ok(None)) => return RevocationStep::Complete,
            Some(Err(_)) | None => return RevocationStep::Pending,
        };
        let step = self.step_pinned(context, &lineage);
        lineage.release(context);
        step
    }

    pub(super) fn step_pinned(
        &self,
        context: &mut KernelContext<'_>,
        lineage: &Lineage<'a, 'ipl>,
    ) -> RevocationStep {
        let progressed = match lineage.sweep(context, self.epoch) {
            Ok(SweepStep::Continue) => true,
            Ok(SweepStep::Installed(_)) => {
                lineage.detach_use(context, self.epoch) || lineage.retire_slot(context, self.epoch)
            }
            Ok(SweepStep::Retained) => lineage.detach_use(context, self.epoch),
            Ok(SweepStep::End) => {
                return if lineage.complete_revocation(context, self.epoch) == Err(StatusCode::BUSY)
                {
                    RevocationStep::Pending
                } else {
                    RevocationStep::Complete
                };
            }
            Err(StatusCode::BUSY) => return RevocationStep::Pending,
            // A concurrent continuation already closed this epoch.
            Err(_) => return RevocationStep::Complete,
        };
        if progressed {
            RevocationStep::Progress
        } else {
            RevocationStep::Pending
        }
    }

    pub fn orphan(&self, context: &mut KernelContext<'_>) {
        if let Ok(Some(lineage)) = self.allocator.pin_revocation(context, self.branch) {
            self.queue_pinned(context, lineage);
        }
    }

    pub(super) fn queue_pinned(&self, context: &mut KernelContext<'_>, lineage: Lineage<'a, 'ipl>) {
        let node = lineage.0.unwrap();
        if !node
            .allocator
            .queue_revocation(context, node.record, self.epoch)
        {
            node.release(context);
        }
    }

    pub(super) fn from_record(
        allocator: &'a FrameAllocator<'ipl>,
        record: &Record,
        epoch: u64,
    ) -> Self {
        Self {
            allocator,
            branch: record.key(),
            epoch,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AdmissionError {
    Pool(PoolError),
    Revoked,
}

impl From<AdmissionError> for StatusCode {
    fn from(error: AdmissionError) -> Self {
        match error {
            AdmissionError::Pool(error) => error.into(),
            AdmissionError::Revoked => Self::CAP_REVOKED,
        }
    }
}

/// A reference held by intrusive work owned by one frame allocator.
#[must_use]
pub struct RetainedLineage(Option<NonNull<Record>>);

// The record owns immutable ancestry and an atomic reference count.
unsafe impl Send for RetainedLineage {}

impl RetainedLineage {
    pub const fn empty() -> Self {
        Self(None)
    }

    pub(crate) fn descendant_identity(&self) -> Option<NonZeroU64> {
        let record = unsafe { self.0?.as_ref() };
        record.parent.map(|_| record.identity)
    }

    pub(crate) fn check_live(&self) -> Result<(), StatusCode> {
        if self
            .0
            .is_some_and(|record| !unsafe { record.as_ref() }.admits_use())
        {
            return Err(StatusCode::CAP_REVOKED);
        }
        Ok(())
    }

    pub(super) fn retire(self) -> Option<NonNull<Record>> {
        self.0.filter(|record| {
            // The source owns this reference until the decrement.
            unsafe { record.as_ref() }
                .references
                .fetch_sub(1, Ordering::AcqRel)
                == 1
        })
    }
}

#[must_use]
struct Derivation<'a, 'ipl> {
    allocator: &'a FrameAllocator<'ipl>,
    record: NonNull<Record>,
}

// Ownership of a derivation reference is independent of CPU ownership of
// its current CSpace. The record's reference count serializes final release.
unsafe impl Send for Derivation<'_, '_> {}
unsafe impl Sync for Derivation<'_, '_> {}

impl<'a, 'ipl> Lineage<'a, 'ipl> {
    pub const fn new() -> Self {
        Self(None)
    }

    pub fn derive(
        &mut self,
        context: &mut KernelContext<'_>,
        storage: &FrameRun<'a, 'ipl>,
        location: Option<CapabilitySlot>,
    ) -> Result<Self, StatusCode> {
        let allocator = storage.allocator();
        if let Some(parent) = &self.0 {
            return parent
                .child(context, storage, location)
                .map(|child| Self(Some(child)));
        }
        let (root, child) = storage.allocate_lineage(context, location)?;
        self.0 = Some(Derivation {
            allocator,
            record: root,
        });
        Ok(Self(Some(Derivation {
            allocator,
            record: child,
        })))
    }

    pub fn release<const HELD: u8>(self, context: &mut KernelContext<'_, HELD>) {
        if let Some(node) = self.0 {
            node.release(context);
        }
    }

    pub fn set_slot(&self, context: &mut KernelContext<'_>, slot: Option<CapabilitySlot>) {
        if let Some(node) = &self.0 {
            // Root capabilities cannot be selected by an ancestor.
            if unsafe { node.record.as_ref() }.parent.is_some() {
                node.allocator.set_lineage_slot(context, node.record, slot);
            }
        }
    }

    #[cfg(feature = "ipl-tests")]
    pub fn slot(&self, context: &mut KernelContext<'_>) -> Option<CapabilitySlot> {
        let node = self.0.as_ref()?;
        node.allocator.lineage_slot(context, node.record)
    }

    pub fn check_live(&self) -> Result<(), StatusCode> {
        let Some(node) = &self.0 else {
            return Ok(());
        };
        // The capability owns this record throughout the lookup.
        if node.allocator.revocation_started() && !unsafe { node.record.as_ref() }.admits_use() {
            return Err(StatusCode::CAP_REVOKED);
        }
        Ok(())
    }

    /// The caller owns this entry at a pinned address and keeps its target
    /// queue and authority alive through unregister.
    pub(crate) unsafe fn register_use<const HELD: u8>(
        &self,
        context: &mut KernelContext<'_, HELD>,
        entry: &LiveUse,
        target: PublishedUse,
    ) -> Result<(), StatusCode> {
        let Some(node) = &self.0 else {
            return Ok(());
        };
        let Some(identity) = self.descendant_identity() else {
            return Ok(());
        };
        unsafe {
            node.allocator
                .register_use(context, entry, self, identity, target)
        }
    }

    /// The owner has detached the use or rolled back admission.
    pub(crate) unsafe fn unregister_use<const HELD: u8>(
        &self,
        context: &mut KernelContext<'_, HELD>,
        entry: &LiveUse,
    ) {
        if let Some(node) = &self.0
            && self.descendant_identity().is_some()
        {
            unsafe {
                node.allocator
                    .unregister_live_uses(context, core::slice::from_ref(entry))
            };
        }
    }

    pub(crate) fn descendant_identity(&self) -> Option<NonZeroU64> {
        let node = self.0.as_ref()?;
        let record = unsafe { node.record.as_ref() };
        record.parent.map(|_| record.identity)
    }

    #[cfg(feature = "ipl-tests")]
    pub fn revoked_by(&self, branch: &Self) -> bool {
        let (Some(node), Some(branch)) = (&self.0, &branch.0) else {
            return false;
        };
        // The two Lineage references keep both records live.
        unsafe { node.record.as_ref() }.revoked_by(branch.record)
    }

    pub fn begin_revocation(&self, context: &mut KernelContext<'_>) -> Result<u64, StatusCode> {
        let Some(node) = &self.0 else {
            return Ok(0);
        };
        node.allocator.begin_revocation(context, node.record)
    }

    pub fn complete_revocation(
        &self,
        context: &mut KernelContext<'_>,
        epoch: u64,
    ) -> Result<(), StatusCode> {
        if let Some(node) = &self.0 {
            return node
                .allocator
                .complete_revocation(context, node.record, epoch);
        }
        Ok(())
    }

    pub fn sweep(
        &self,
        context: &mut KernelContext<'_>,
        epoch: u64,
    ) -> Result<SweepStep, StatusCode> {
        let Some(node) = &self.0 else {
            return Ok(SweepStep::End);
        };
        node.allocator.sweep_lineage(context, node.record, epoch)
    }

    pub fn retire_slot(&self, context: &mut KernelContext<'_>, epoch: u64) -> bool {
        let Some(node) = &self.0 else {
            return false;
        };
        let Some(capability) = node
            .allocator
            .take_revoked_slot(context, node.record, epoch)
        else {
            return false;
        };
        crate::sys::objects::retire_capability(context, capability);
        true
    }

    pub fn active_revocation(&self) -> Option<u64> {
        let node = self.0.as_ref()?;
        let epoch = unsafe { node.record.as_ref() }
            .epoch
            .load(Ordering::Acquire);
        (epoch & 1 != 0).then_some(epoch)
    }

    /// The lineage index lock pins the record and excludes reuse during the
    /// conditional increment. A record with zero references is already retired.
    pub(super) unsafe fn pin_indexed(
        allocator: &'a FrameAllocator<'ipl>,
        record: NonNull<Record>,
    ) -> Result<Option<Self>, PoolError> {
        let count = &unsafe { record.as_ref() }.references;
        match count.try_update(Ordering::Acquire, Ordering::Relaxed, |count| {
            if count == 0 {
                None
            } else {
                count.checked_add(1)
            }
        }) {
            Ok(_) => Ok(Some(Self(Some(Derivation { allocator, record })))),
            Err(0) => Ok(None),
            Err(_) => Err(PoolError::ReferenceLimit),
        }
    }

    /// The worker queue transfers its owning reference to the branch.
    pub(super) unsafe fn from_queued(
        allocator: &'a FrameAllocator<'ipl>,
        record: NonNull<Record>,
    ) -> Self {
        Self(Some(Derivation { allocator, record }))
    }

    pub fn resume_revocation(&self) -> Option<Revocation<'a, 'ipl>> {
        let node = self.0.as_ref()?;
        let epoch = self.active_revocation()?;
        Some(Revocation::from_record(
            node.allocator,
            unsafe { node.record.as_ref() },
            epoch,
        ))
    }

    pub fn detach_use(&self, context: &mut KernelContext<'_>, epoch: u64) -> bool {
        let Some(node) = &self.0 else {
            return false;
        };
        let Some((owner, descendant)) = node.allocator.find_use(context, node.record, epoch) else {
            return false;
        };
        match owner {
            UseOwner::Signal(signal, kind) => {
                let detached = signal.revoke_use(context, kind, descendant);
                signal.close(context);
                detached
            }
            UseOwner::FaultPort(thread) => {
                let detached = thread.get().revoke_fault_port(context, descendant);
                crate::sys::objects::close_thread(context, thread);
                detached
            }
            UseOwner::DeviceDma(device) => {
                let detached = crate::sys::device::revoke_dma(&device, context, descendant);
                crate::sys::device::release(device, context);
                detached
            }
            UseOwner::DeviceTransfer(device) => {
                crate::sys::device::revoke_transfer(&device, context, descendant);
                crate::sys::device::release(device, context);
                false
            }
            UseOwner::Mapping(space, address) => {
                let detached = space.revoke_mapping(context, address, descendant);
                space.retire_after_revocation(context);
                detached
            }
            UseOwner::Reply(port, entry) => {
                let revoked = unsafe {
                    port.get()
                        .revoke_reply(context, node.allocator, descendant, entry)
                };
                port.release(context, |_, _| {});
                revoked
            }
            UseOwner::PortWait(port, entry) => {
                let revoked = unsafe {
                    port.get()
                        .revoke_wait(context, node.allocator, descendant, entry)
                };
                port.release(context, |_, _| {});
                revoked
            }
            UseOwner::SignalWait(signal, entry) => {
                let revoked = unsafe {
                    signal
                        .wait_port()
                        .revoke_wait(context, node.allocator, descendant, entry)
                };
                signal.close(context);
                revoked
            }
            UseOwner::FutexWait(region, entry) => {
                let revoked = unsafe {
                    region
                        .get()
                        .futexes
                        .revoke_wait(context, node.allocator, descendant, entry)
                };
                region.release(context, |_, _| {});
                revoked
            }
            UseOwner::Window(thread) => {
                thread.get().request_window_revocation(context, &thread);
                crate::sys::objects::close_thread(context, thread);
                false
            }
        }
    }

    pub fn admit(&self) -> Result<Self, AdmissionError> {
        let Some(node) = &self.0 else {
            return Ok(Self::new());
        };
        node.retain().map_err(AdmissionError::Pool)?;
        // Publish the pin before checking the barrier. If this check
        // succeeds, the retained node remains in the lineage index
        // even when the originating CSpace slot is removed.
        if self.check_live().is_err() {
            // The source still owns its reference, so rollback cannot reap.
            unsafe { node.record.as_ref() }
                .references
                .fetch_sub(1, Ordering::Relaxed);
            return Err(AdmissionError::Revoked);
        }
        Ok(Self(Some(Derivation {
            allocator: node.allocator,
            record: node.record,
        })))
    }

    pub fn retain_with<T, const HELD: u8>(
        &self,
        context: &mut KernelContext<'_, HELD>,
        retain: impl FnOnce() -> Result<T, PoolError>,
    ) -> Result<(T, Self), AdmissionError> {
        let lineage = self.admit()?;
        match retain() {
            Ok(value) => Ok((value, lineage)),
            Err(error) => {
                lineage.release(context);
                Err(AdmissionError::Pool(error))
            }
        }
    }

    pub fn belongs_to(&self, allocator: &FrameAllocator<'ipl>) -> bool {
        self.0
            .as_ref()
            .is_none_or(|node| ptr::eq(node.allocator, allocator))
    }

    pub fn into_retained(self) -> RetainedLineage {
        RetainedLineage(self.0.map(|node| node.record))
    }

    #[cfg(feature = "ipl-tests")]
    pub fn ancestry(&self) -> (Option<NonZeroU64>, usize) {
        let Some(node) = &self.0 else {
            return (None, 0);
        };
        let mut record = node.record;
        let mut depth = 0;
        loop {
            let entry = unsafe { record.as_ref() };
            let Some(parent) = entry.parent else {
                return (Some(entry.root), depth);
            };
            record = parent;
            depth += 1;
        }
    }
}

impl<'a, 'ipl> Derivation<'a, 'ipl> {
    fn retain(&self) -> Result<(), PoolError> {
        // The source reference pins this record throughout the increment.
        unsafe { self.record.as_ref() }
            .references
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |count| {
                count.checked_add(1)
            })
            .map_err(|_| PoolError::ReferenceLimit)?;
        Ok(())
    }

    fn child(
        &self,
        context: &mut KernelContext<'_>,
        storage: &FrameRun<'a, 'ipl>,
        location: Option<CapabilitySlot>,
    ) -> Result<Self, StatusCode> {
        let allocator = self.allocator;
        if !ptr::eq(allocator, storage.allocator()) {
            return Err(PoolError::InvalidParent.into());
        }
        // The source capability pins this record through the transaction.
        let record = unsafe { self.record.as_ref() };
        self.retain()?;
        match storage.allocate_derivation(context, record.root, self.record, location) {
            Ok(record) => Ok(Self { allocator, record }),
            Err(error) => {
                record.references.fetch_sub(1, Ordering::Relaxed);
                Err(error)
            }
        }
    }

    fn release<const HELD: u8>(self, context: &mut KernelContext<'_, HELD>) {
        // This owning reference pins the record until the decrement.
        if unsafe { self.record.as_ref() }
            .references
            .fetch_sub(1, Ordering::AcqRel)
            == 1
        {
            unsafe { reclaim(self.allocator, context, self.record) };
        }
    }
}

/// The caller exclusively owns the zero-reference record, and it is unlinked.
pub(super) unsafe fn reclaim<const HELD: u8>(
    allocator: &FrameAllocator<'_>,
    context: &mut KernelContext<'_, HELD>,
    mut record: NonNull<Record>,
) {
    for _ in 0..RELEASE_BATCH {
        let node = unsafe { record.as_ref() };
        let parent = node.parent;
        let page = node.page;
        // Freeing the slot transfers its still-live parent reference here.
        unsafe { allocator.release_derivation(context, page, record) };
        let Some(parent) = parent else {
            return;
        };
        if unsafe { parent.as_ref() }
            .references
            .fetch_sub(1, Ordering::AcqRel)
            != 1
        {
            return;
        }
        record = parent;
    }
    // The queued record keeps both its slab and parent reference live.
    unsafe { allocator.defer_derivation(context, record) };
}
