// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

use super::{
    boot::{BootAllocError, BootMemory, PAGE_SIZE},
    dat::RetirementQueue,
    lineage::{
        self, CapabilitySlot, FirstDerivation, IndexedUse, Lineage, LineageIndex, LineageKey,
        LineageRecords, LiveUse, MappingUse, MappingUsePage, Page as LineagePage, PublishedUse,
        Record as LineageRecord, RetainedLineage, RetiredRecord, RetiredRecords, SignalUseKind,
        Uses,
    },
    pool::{Account, Life, Pool, PoolError, PoolId, PoolInfo, PoolUsage},
    region::RootRegions,
};
use crate::{
    libk::bitmap::Bitmap,
    sync::{KernelContext, QSpinLock},
    sys::{
        objects::{IpcTransfers, PublishedThread},
        signal::{PendingSignal, PoolSource, PublishedSignal},
    },
};
use affine_uf::{
    address::{Hhdm, PhysAddr, PhysRange, VirtRange},
    status::StatusCode,
};
use core::{
    mem::MaybeUninit,
    num::{NonZeroU64, NonZeroUsize},
    ptr::{self, NonNull},
    slice,
    sync::atomic::{AtomicBool, Ordering},
};
use intrusive_collections::{LinkedList, LinkedListAtomicLink, UnsafeRef, intrusive_adapter};

use {crate::sys::signal::SignalRef, lineage::UseOwner};

pub(crate) const FRAME_RANK: u8 = 3;
const USE_INDEX_RANK: u8 = 5;
pub(crate) const POOL_REAP_BATCH: usize = 16;

pub struct FrameAllocator<'ipl> {
    ranges: &'ipl [PhysRange],
    hhdm: Hhdm,
    total_pages: usize,
    state: QSpinLock<FrameState<'ipl>, FRAME_RANK>,
    live_uses: QSpinLock<Uses, USE_INDEX_RANK>,
    lineage_pending: AtomicBool,
    pools_pending: AtomicBool,
    revocation_pending: AtomicBool,
    revocation_started: AtomicBool,
    pub(super) space_retirements: RetirementQueue,
    pub(crate) task_closes: crate::sys::task::CloseQueue,
}

struct FrameState<'ipl> {
    bitmap: Bitmap<'ipl>,
    allocated_pages: usize,
    root: Account,
    last_incarnation: u64,
    retired_lineage: RetiredRecords,
    retired_pools: LinkedList<RetiredPool>,
    orphaned_revocations: RetiredRecords,
    lineage_index: LineageIndex,
}

impl FrameState<'_> {
    fn new_incarnation(&mut self) -> Result<u64, PoolError> {
        let next = self
            .last_incarnation
            .checked_add(1)
            .ok_or(PoolError::IncarnationLimit)?;
        self.last_incarnation = next;
        Ok(next)
    }
}

struct ChildPool {
    retired: LinkedListAtomicLink,
    address: PhysAddr,
    account: Account,
    parent: PoolId,
    references: usize,
    bitmap_index: usize,
    reaping: bool,
}

intrusive_adapter!(RetiredPool = UnsafeRef<ChildPool>: ChildPool { retired => LinkedListAtomicLink });

const _: () = assert!(size_of::<ChildPool>() <= PAGE_SIZE as usize);

impl<'ipl> FrameAllocator<'ipl> {
    /// The boot ledger and HHDM must describe the live IPL mappings. Free
    /// pages in the ledger must be writable and exclusively owned by IPL.
    pub unsafe fn from_boot(
        boot: BootMemory<'ipl>,
        pages: NonZeroUsize,
    ) -> Result<(Self, RootRegions<'ipl>), BootAllocError> {
        let hhdm = boot.hhdm();
        let word_count = Bitmap::words(pages.get());
        let bytes = word_count * size_of::<u64>();
        let bitmap_pages = NonZeroUsize::new(bytes.div_ceil(PAGE_SIZE as usize))
            .ok_or(BootAllocError::Exhausted)?;
        let (layout, allocation) = boot.finish_with_pool(pages, bitmap_pages)?;
        let storage = allocation.virtual_range().start().get() as *mut MaybeUninit<u64>;
        // The IPL ledger permanently excluded the bitmap storage before
        // handing ranges to either owner.
        let storage = unsafe { slice::from_raw_parts_mut(storage, word_count) };
        let bitmap = Bitmap::new(storage, pages.get()).ok_or(BootAllocError::SizeOverflow)?;
        let allocator = Self {
            ranges: layout.pool_ranges(),
            hhdm,
            total_pages: pages.get(),
            state: QSpinLock::new(FrameState {
                bitmap,
                allocated_pages: 0,
                root: Account::new(pages.get() as u64 * PAGE_SIZE, 1),
                last_incarnation: 1,
                retired_lineage: RetiredRecords::new(RetiredRecord::NEW),
                retired_pools: LinkedList::new(RetiredPool::NEW),
                orphaned_revocations: RetiredRecords::new(RetiredRecord::NEW),
                lineage_index: LineageIndex::new(LineageRecords::NEW),
            }),
            live_uses: QSpinLock::new(Uses::new(IndexedUse::NEW)),
            lineage_pending: AtomicBool::new(false),
            pools_pending: AtomicBool::new(false),
            revocation_pending: AtomicBool::new(false),
            task_closes: crate::sys::task::CloseQueue::new(),
            space_retirements: RetirementQueue::new(),
            revocation_started: AtomicBool::new(false),
        };
        // finish_with_pool consumed the ledger and removed every extent
        // the allocator uses, including the bitmap and all live IPL pages.
        let roots = unsafe { RootRegions::new(layout.free_ranges()) };
        Ok((allocator, roots))
    }

    pub fn root_pool(&self) -> Pool<'_, 'ipl> {
        Pool::root(self)
    }

    pub fn root_usage(&self, context: &mut KernelContext<'_>) -> PoolUsage {
        self.state.with(context, |state, _| state.root.usage)
    }

    pub(super) fn new_incarnation(
        &self,
        context: &mut KernelContext<'_>,
    ) -> Result<u64, PoolError> {
        self.state.with(context, |state, _| state.new_incarnation())
    }

    // Only the allocator lock admits access to initialized child descriptors.
    // A Pool reference, table charge, or child descriptor pins the account.
    fn child(&self, address: PhysAddr) -> *mut ChildPool {
        (self.hhdm.offset() + address.get()) as *mut ChildPool
    }

    fn account<'a>(&self, state: &'a mut FrameState<'_>, pool: PoolId) -> &'a mut Account {
        match pool {
            PoolId::Root => &mut state.root,
            PoolId::Child(address) => unsafe { &mut (*self.child(address)).account },
        }
    }

    /// The identifier belongs to this allocator and an owning reference pins it.
    pub(super) unsafe fn pool_info(
        &self,
        context: &mut KernelContext<'_>,
        pool: PoolId,
    ) -> Result<PoolInfo, PoolError> {
        self.state.with(context, |state, _| {
            let account = self.account(state, pool);
            account.check_live()?;
            Ok(PoolInfo {
                incarnation: account.incarnation,
                usage: account.usage,
            })
        })
    }

    /// An owning Pool reference pins the account during attach and the Signal
    /// retains both its own storage and the configured Port through detach.
    pub(super) unsafe fn attach_threshold<'a>(
        &'a self,
        context: &mut KernelContext<'_, 1>,
        signal: &PendingSignal,
        source: PoolSource,
        authority: &mut [Lineage<'a, 'ipl>; 2],
        owner: PublishedSignal,
    ) -> Result<(), StatusCode> {
        if authority.iter().any(|lineage| !lineage.belongs_to(self)) {
            return Err(StatusCode::INVALID_ARGUMENT);
        }
        self.state.with(context, |state, held| {
            for lineage in authority.iter() {
                lineage.check_live()?;
            }
            let identities = authority.each_ref().map(Lineage::descendant_identity);
            unsafe {
                self.account(state, source.pool)
                    .attach_threshold(held, signal, source, || {
                        core::mem::replace(authority, [Lineage::new(), Lineage::new()])
                            .map(Lineage::into_retained)
                    })?;
                self.register_live_uses(
                    held,
                    signal.pool_entries(),
                    identities,
                    PublishedUse::Signal(owner, SignalUseKind::PoolThreshold),
                );
            }
            Ok(())
        })
    }

    /// The Signal binding provides the allocator which owns this node.
    pub(crate) unsafe fn detach_threshold(
        &self,
        context: &mut KernelContext<'_, 1>,
        signal: &PendingSignal,
    ) {
        self.state.with(context, |state, held| {
            self.detach_pool_source(state, held, signal)
        });
    }

    pub(crate) unsafe fn revoke_threshold(
        &self,
        context: &mut KernelContext<'_, 1>,
        signal: &PendingSignal,
        descendant: NonZeroU64,
    ) -> bool {
        self.state.with(context, |state, held| {
            if !self.live_uses.with(held, |_, _| {
                signal
                    .pool_entries()
                    .iter()
                    .any(|entry| entry.matches(descendant))
            }) {
                return false;
            }
            self.detach_pool_source(state, held, signal);
            true
        })
    }

    fn detach_pool_source(
        &self,
        state: &mut FrameState<'_>,
        held: &mut KernelContext<'_, FRAME_RANK>,
        signal: &PendingSignal,
    ) {
        if let Some(source) = unsafe { signal.pool_source() } {
            let account = self.account(state, source.pool);
            let authority = unsafe { account.detach_threshold(signal) };
            self.retire_pool_source(state, held, signal, authority);
        }
    }

    fn retire_pool_source(
        &self,
        state: &mut FrameState<'_>,
        held: &mut KernelContext<'_, FRAME_RANK>,
        signal: &PendingSignal,
        authority: [RetainedLineage; 2],
    ) {
        if authority
            .iter()
            .any(|lineage| lineage.descendant_identity().is_some())
        {
            unsafe { self.unregister_live_uses(held, signal.pool_entries()) };
        }
        for record in authority.into_iter().filter_map(RetainedLineage::retire) {
            // The source transfers the last reference while the lock is held.
            unsafe {
                state
                    .retired_lineage
                    .push_back(UnsafeRef::from_raw(record.as_ptr()))
            };
            self.lineage_pending.store(true, Ordering::Release);
        }
    }

    /// The detached record must belong to this allocator.
    pub unsafe fn release_lineage<const HELD: u8>(
        &self,
        context: &mut KernelContext<'_, HELD>,
        lineage: RetainedLineage,
    ) {
        if let Some(record) = lineage.retire() {
            unsafe { lineage::reclaim(self, context, record) };
        }
    }

    /// The parent belongs to this allocator and an owning reference pins it.
    pub(super) unsafe fn split_pool(
        &self,
        context: &mut KernelContext<'_>,
        parent: PoolId,
        quota: u64,
    ) -> Result<PoolId, PoolError> {
        self.state.with(context, |state, held| {
            let charge = quota.checked_add(PAGE_SIZE).ok_or(PoolError::OutOfPool)?;
            self.account(state, parent).check_charge(charge)?;
            let incarnation = state.new_incarnation()?;
            let run = self.reserve_run(
                state,
                parent,
                NonZeroUsize::MIN,
                PAGE_SIZE,
                PAGE_SIZE,
                PhysAddr::new(self.hhdm.physical_coverage_end()),
            )?;
            let address = run.physical.start();
            unsafe {
                self.child(address).write(ChildPool {
                    retired: LinkedListAtomicLink::new(),
                    address,
                    account: Account::new(quota, incarnation),
                    parent,
                    references: 1,
                    bitmap_index: run.first,
                    reaping: false,
                });
            }
            self.account(state, parent)
                .commit_charge(held, PAGE_SIZE, quota);
            Ok(PoolId::Child(address))
        })
    }

    /// The identifier belongs to this allocator and an owning reference pins it.
    pub(super) unsafe fn retain_pool(
        &self,
        context: &mut KernelContext<'_>,
        pool: PoolId,
    ) -> Result<(), PoolError> {
        let PoolId::Child(address) = pool else {
            return Ok(());
        };
        self.state.with(context, |_, _| {
            let child = unsafe { &mut *self.child(address) };
            child.account.check_live()?;
            child.references = child
                .references
                .checked_add(1)
                .ok_or(PoolError::ReferenceLimit)?;
            Ok(())
        })
    }

    /// Both identifiers belong to this allocator and owning references pin them.
    pub(super) unsafe fn merge_pool(
        &self,
        context: &mut KernelContext<'_>,
        parent: PoolId,
        child: PoolId,
    ) -> Result<(), PoolError> {
        let PoolId::Child(address) = child else {
            return Err(PoolError::InvalidParent);
        };
        self.state.with(context, |state, held| {
            let child = unsafe { &mut *self.child(address) };
            if child.parent != parent {
                return Err(PoolError::InvalidParent);
            }
            child.account.check_live()?;
            self.account(state, parent).check_live()?;
            if !child.account.idle() {
                return Err(PoolError::Busy);
            }
            child.account.detach_thresholds(|signal, authority| {
                self.retire_pool_source(state, held, signal, authority)
            });
            child.account.life = Life::Dead;
            self.account(state, parent).usage.delegated_bytes -= child.account.usage.total_bytes;
            Ok(())
        })
    }

    /// The caller transfers one outstanding owning reference to this allocator.
    pub(super) unsafe fn close_pool<const RANK: u8>(
        &self,
        context: &mut KernelContext<'_, RANK>,
        pool: PoolId,
    ) {
        let PoolId::Child(address) = pool else {
            return;
        };
        let reap = self.state.with(context, |_, _| {
            let child = unsafe { &mut *self.child(address) };
            child.references -= 1;
            if child.references == 0 && child.account.life != Life::Dead {
                child.account.life = Life::Closing;
            }
            self.claim_reap(pool)
        });
        self.reap_pools(context, reap);
    }

    // Claim under the allocator lock. The address stays reserved while the
    // caller or retirement queue owns the claim.
    fn claim_reap(&self, pool: PoolId) -> Option<PhysAddr> {
        let PoolId::Child(address) = pool else {
            return None;
        };
        let child = unsafe { &mut *self.child(address) };
        if child.references != 0
            || child.reaping
            || (!child.account.has_thresholds() && !child.account.idle())
        {
            return None;
        }
        child.reaping = true;
        Some(address)
    }

    fn reap_pools<const HELD: u8>(
        &self,
        context: &mut KernelContext<'_, HELD>,
        mut reap: Option<PhysAddr>,
    ) {
        for _ in 0..POOL_REAP_BATCH {
            let Some(address) = reap else {
                return;
            };
            reap = self
                .state
                .with(context, |state, held| self.reap_pool(state, held, address));
        }
        if let Some(address) = reap {
            self.state
                .with(context, |state, _| self.defer_pool_reap(state, address));
        }
    }

    /// The caller holds the allocator lock and owns the claim made by
    /// claim_reap. The parent stays pinned by the descriptor charge.
    fn reap_pool(
        &self,
        state: &mut FrameState<'_>,
        held: &mut KernelContext<'_, FRAME_RANK>,
        address: PhysAddr,
    ) -> Option<PhysAddr> {
        let child = unsafe { &mut *self.child(address) };
        if child.account.detach_one_threshold(|signal, authority| {
            self.retire_pool_source(state, held, signal, authority)
        }) {
            return Some(address);
        }
        if !child.account.idle() {
            // An outstanding charge is now responsible for requesting reap again.
            child.reaping = false;
            return None;
        }
        let parent = child.parent;
        let index = child.bitmap_index;
        let quota = if child.account.life == Life::Dead {
            0
        } else {
            child.account.usage.total_bytes
        };
        let usage = &mut self.account(state, parent).usage;
        usage.delegated_bytes -= quota;
        usage.charged_bytes -= PAGE_SIZE;
        state.bitmap.fill(index..index + 1, false);
        state.allocated_pages -= 1;
        self.claim_reap(parent)
    }

    fn defer_pool_reap(&self, state: &mut FrameState<'_>, address: PhysAddr) {
        // The claim excludes other reapers and the frame remains reserved.
        let child = self.child(address);
        state
            .retired_pools
            .push_back(unsafe { UnsafeRef::from_raw(child) });
        self.pools_pending.store(true, Ordering::Release);
    }

    pub(crate) fn reclaim_pool_batch(&self, context: &mut KernelContext<'_>) -> bool {
        for _ in 0..POOL_REAP_BATCH {
            if !self.pools_pending.load(Ordering::Acquire) {
                return false;
            }
            let acquired = self.state.try_with(context, |state, held| {
                if let Some(child) = state.retired_pools.pop_front() {
                    let child = UnsafeRef::into_raw(child);
                    let address = unsafe { (*child).address };
                    if let Some(next) = self.reap_pool(state, held, address) {
                        self.defer_pool_reap(state, next);
                    }
                }
                self.pools_pending
                    .store(!state.retired_pools.is_empty(), Ordering::Release);
            });
            if acquired.is_none() {
                break;
            }
        }
        self.pools_pending.load(Ordering::Acquire)
    }

    #[cfg(feature = "ipl-tests")]
    pub fn pool_ranges(&self) -> &[PhysRange] {
        self.ranges
    }

    pub(super) fn contains_page(&self, address: PhysAddr) -> bool {
        let Ok(page) = PhysRange::from_start_len(address, PAGE_SIZE) else {
            return false;
        };
        self.ranges.iter().any(|range| range.contains(page))
    }

    pub fn allocate(
        &self,
        context: &mut KernelContext<'_>,
        pages: NonZeroUsize,
        alignment_pages: NonZeroUsize,
        ceiling: PhysAddr,
    ) -> Result<FrameRun<'_, 'ipl>, PoolError> {
        self.allocate_charged(context, PoolId::Root, pages, alignment_pages, ceiling)
    }

    /// The Pool must remain pinned until the charge has been installed.
    pub(super) unsafe fn allocate_in<const HELD: u8>(
        &self,
        context: &mut KernelContext<'_, HELD>,
        pool: PoolId,
        pages: NonZeroUsize,
        alignment_pages: NonZeroUsize,
        ceiling: PhysAddr,
    ) -> Result<FrameRun<'_, 'ipl>, PoolError> {
        self.allocate_charged(context, pool, pages, alignment_pages, ceiling)
    }

    /// The live root charge pins the Pool. Reserve the whole copied path
    /// before charging it so a failed reservation publishes no threshold crossing.
    pub(super) fn try_allocate_dat_path<'a, const N: usize>(
        &'a self,
        context: &mut KernelContext<'_, 1>,
        pool: PoolId,
        requests: &[(NonZeroUsize, NonZeroUsize)],
    ) -> Option<heapless::Vec<FrameRun<'a, 'ipl>, N>> {
        let bytes = requests.iter().map(|(pages, _)| pages.get() as u64 * PAGE_SIZE).sum();
        self.state.try_with(context, |state, held| {
            self.account(state, pool).check_charge(bytes).ok()?;
            let mut runs = heapless::Vec::new();
            for &(pages, alignment) in requests {
                match self.reserve_run(
                    state,
                    pool,
                    pages,
                    pages.get() as u64 * PAGE_SIZE,
                    alignment.get() as u64 * PAGE_SIZE,
                    PhysAddr::new(self.hhdm.physical_coverage_end()),
                ) {
                    Ok(run) => assert!(runs.push(run).is_ok()),
                    Err(_) => {
                        for run in runs {
                            run.return_frames(state);
                        }
                        return None;
                    }
                }
            }
            self.account(state, pool).commit_charge(held, bytes, 0);
            Some(runs)
        }).flatten()
    }

    fn allocate_charged<const HELD: u8>(
        &self,
        context: &mut KernelContext<'_, HELD>,
        pool: PoolId,
        pages: NonZeroUsize,
        alignment_pages: NonZeroUsize,
        ceiling: PhysAddr,
    ) -> Result<FrameRun<'_, 'ipl>, PoolError> {
        if !alignment_pages.get().is_power_of_two() {
            return Err(BootAllocError::Alignment.into());
        }
        let bytes = (pages.get() as u64)
            .checked_mul(PAGE_SIZE)
            .ok_or(BootAllocError::SizeOverflow)?;
        let alignment = (alignment_pages.get() as u64)
            .checked_mul(PAGE_SIZE)
            .ok_or(BootAllocError::SizeOverflow)?;
        self.state.with(context, |state, held| {
            self.account(state, pool).check_charge(bytes)?;
            let run = self.reserve_run(state, pool, pages, bytes, alignment, ceiling)?;
            self.account(state, pool).commit_charge(held, bytes, 0);
            Ok(run)
        })
    }

    fn allocate_derivation(
        &self,
        context: &mut KernelContext<'_>,
        pool: PoolId,
        root: NonZeroU64,
        parent: NonNull<LineageRecord>,
        location: Option<CapabilitySlot>,
    ) -> Result<NonNull<LineageRecord>, StatusCode> {
        self.state.with(context, |state, held| {
            // The applicant keeps its parent live. This lock also orders
            // the epoch change against accepting a new child record.
            let epoch = if self.revocation_started() {
                unsafe { parent.as_ref() }.derivation_epoch()?
            } else {
                0
            };
            let (_, slot) =
                self.reserve_lineage_slot(state, held, pool, root, Some((parent, epoch)), 1)?;
            unsafe { slot.as_ref().set_slot(location) };
            Ok(slot)
        })
    }

    pub(super) fn revocation_started(&self) -> bool {
        self.revocation_started.load(Ordering::Acquire)
    }

    /// The embedded entries and their Lineage references stay owned by the
    /// Signal through unregister. The address names its ObjectRef record.
    pub(crate) unsafe fn register_signal_binding(
        &self,
        context: &mut KernelContext<'_, 1>,
        entries: &[LiveUse; 2],
        authority: &[Lineage<'_, 'ipl>; 2],
        signal: PublishedSignal,
    ) -> Result<(), StatusCode> {
        unsafe {
            self.register_authorized_uses(
                context, entries, authority,
                PublishedUse::Signal(signal, SignalUseKind::PortBinding),
                || Ok(()),
            )
        }
    }

    /// The owner lock pins these entries and the target until unregister.
    /// Additional checks run under the same lock that raises revocation barriers.
    pub(crate) unsafe fn register_authorized_uses<const HELD: u8, const COUNT: usize>(
        &self,
        context: &mut KernelContext<'_, HELD>,
        entries: &[LiveUse; COUNT],
        authority: &[Lineage<'_, 'ipl>; COUNT],
        target: PublishedUse,
        authorize: impl FnOnce() -> Result<(), StatusCode>,
    ) -> Result<(), StatusCode> {
        if authority.iter().any(|lineage| !lineage.belongs_to(self)) {
            return Err(StatusCode::INVALID_ARGUMENT);
        }
        let identities = authority.each_ref().map(Lineage::descendant_identity);
        self.live_uses.with(context, |index, _| {
            for lineage in authority {
                lineage.check_live()?;
            }
            authorize()?;
            for (entry, identity) in entries.iter().zip(identities) {
                if let Some(identity) = identity {
                    unsafe {
                        entry.register(index, identity, target);
                    };
                }
            }
            Ok(())
        })
    }

    /// The owner and each source reference outlive its registration.
    unsafe fn register_live_uses<const HELD: u8, const COUNT: usize>(
        &self,
        context: &mut KernelContext<'_, HELD>,
        entries: &[LiveUse; COUNT],
        identities: [Option<NonZeroU64>; COUNT],
        target: PublishedUse,
    ) {
        if identities.iter().any(Option::is_some) {
            self.live_uses.with(context, |index, _| {
                for (entry, identity) in entries.iter().zip(identities) {
                    if let Some(identity) = identity {
                        unsafe { entry.register(index, identity, target) };
                    }
                }
            });
        }
    }

    /// The entries must belong to this allocator or be unlinked. Their
    /// owner lock excludes concurrent replacement through unregister.
    pub(crate) unsafe fn unregister_live_uses<const HELD: u8>(
        &self,
        context: &mut KernelContext<'_, HELD>,
        entries: &[LiveUse],
    ) {
        self.live_uses.with(context, |index, _| {
            for entry in entries {
                unsafe { entry.unregister(index) };
            }
        });
    }

    /// The owning timer queue protects the old and new authority as well
    /// as the embedded entry. References belong to this allocator.
    pub(crate) unsafe fn replace_timer_use(
        &self,
        context: &mut KernelContext<'_, 2>,
        entry: &LiveUse,
        signal: PublishedSignal,
        old: &RetainedLineage,
        new: &RetainedLineage,
    ) -> Result<(), StatusCode> {
        let identity = new.descendant_identity();
        if identity.is_none() && old.descendant_identity().is_none() {
            return Ok(());
        }
        self.live_uses.with(context, |index, _| {
            new.check_live()?;
            unsafe { entry.unregister(index) };
            if let Some(identity) = identity {
                unsafe {
                    entry.register(
                        index,
                        identity,
                        PublishedUse::Signal(signal, SignalUseKind::Timer),
                    )
                };
            }
            Ok(())
        })
    }

    /// The Thread fault lock protects the entry and both references.
    pub(crate) unsafe fn replace_fault_use(
        &self,
        context: &mut KernelContext<'_, 2>,
        entry: &LiveUse,
        thread: PublishedThread,
        old: Option<&Lineage<'_, 'ipl>>,
        new: Option<&Lineage<'_, 'ipl>>,
    ) -> Result<(), StatusCode> {
        let identity = new.and_then(Lineage::descendant_identity);
        if identity.is_none() && old.and_then(Lineage::descendant_identity).is_none() {
            return Ok(());
        }
        self.live_uses.with(context, |index, _| {
            if let Some(new) = new {
                if !new.belongs_to(self) {
                    return Err(StatusCode::INVALID_ARGUMENT);
                }
                new.check_live()?;
            }
            unsafe { entry.unregister(index) };
            if let Some(identity) = identity {
                unsafe { entry.register(index, identity, PublishedUse::FaultPort(thread)) };
            }
            Ok(())
        })
    }

    /// The Space edit lock serializes publication with mutation and teardown.
    pub(super) fn reserve_mapping_use<const HELD: u8>(
        &self,
        context: &mut KernelContext<'_, HELD>,
        pool: PoolId,
        authority: &Lineage<'_, 'ipl>,
        target: PublishedUse,
    ) -> Result<Option<NonNull<MappingUse>>, super::dat::DatError> {
        use super::dat::DatError;
        if !authority.belongs_to(self) {
            return Err(DatError::WrongAllocator);
        }
        let Some(identity) = authority.descendant_identity() else {
            return Ok(None);
        };
        let mut retained = Some(authority.admit()?);
        let result = self.state.try_with(context, |state, held| {
            if authority.check_live().is_err() {
                return Err(DatError::Revoked);
            }
            let account = self.account(state, pool);
            account.check_live()?;
            if account.mapping_pages.is_empty() {
                account.check_charge(PAGE_SIZE)?;
                let run = self
                    .reserve_run(
                        state,
                        pool,
                        NonZeroUsize::MIN,
                        PAGE_SIZE,
                        PAGE_SIZE,
                        PhysAddr::new(self.hhdm.physical_coverage_end()),
                    )
                    .map_err(PoolError::from)?;
                let page = run.virtual_range.start().get() as *mut MappingUsePage;
                let account = self.account(state, pool);
                unsafe {
                    page.write(MappingUsePage::new(pool, run.first));
                    account.mapping_pages.push_front(UnsafeRef::from_raw(page));
                }
                account.commit_charge(held, PAGE_SIZE, 0);
            }
            let mut pages = self.account(state, pool).mapping_pages.front_mut();
            let page = pages.get().unwrap();
            let lineage = retained.take().unwrap().into_retained();
            let (entry, full) = unsafe { page.allocate(identity, lineage) };
            if full {
                pages.remove();
            }
            self.live_uses.with(held, |index, _| unsafe {
                entry.as_ref().entry.register(index, identity, target);
            });
            Ok(Some(entry))
        }).unwrap_or(Err(DatError::EditContended));
        if let Some(authority) = retained {
            authority.release(context);
        }
        result
    }

    /// The caller owns the entry and has invalidated any leaf that used it.
    pub(super) unsafe fn release_mapping_use<const HELD: u8>(
        &self,
        context: &mut KernelContext<'_, HELD>,
        entry: NonNull<MappingUse>,
    ) {
        let (lineage, reap) = self.state.with(context, |state, held| {
            let record = unsafe { entry.as_ref() };
            let page = record.page;
            unsafe { self.unregister_live_uses(held, core::slice::from_ref(&record.entry)) };
            let page_ref = unsafe { page.as_ref() };
            let (pool, first) = (page_ref.pool, page_ref.first);
            let (lineage, full, empty) = unsafe { page_ref.free(entry) };
            let account = self.account(state, pool);
            if empty {
                unsafe { account.mapping_pages.cursor_mut_from_ptr(page.as_ptr()) }.remove();
                account.usage.charged_bytes -= PAGE_SIZE;
                state.bitmap.fill(first..first + 1, false);
                state.allocated_pages -= 1;
                (lineage, self.claim_reap(pool))
            } else {
                if full {
                    account
                        .mapping_pages
                        .push_front(unsafe { UnsafeRef::from_raw(page.as_ptr()) });
                }
                (lineage, None)
            }
        });
        unsafe { self.release_lineage(context, lineage) };
        self.reap_pools(context, reap);
    }

    pub(super) unsafe fn register_use<const HELD: u8>(
        &self,
        context: &mut KernelContext<'_, HELD>,
        entry: &LiveUse,
        authority: &Lineage<'_, 'ipl>,
        identity: NonZeroU64,
        target: PublishedUse,
    ) -> Result<(), StatusCode> {
        self.live_uses.with(context, |index, _| {
            authority.check_live()?;
            unsafe { entry.register(index, identity, target) };
            Ok(())
        })
    }

    /// Order final authority checks and publication against revocation and
    /// Task close. The operation must not acquire locks or release references.
    pub(crate) fn with_publication_barrier<const HELD: u8, T>(
        &self,
        context: &mut KernelContext<'_, HELD>,
        operation: impl FnOnce() -> T,
    ) -> T {
        self.live_uses.with(context, |_, _| operation())
    }

    pub(crate) fn try_publication_barrier<const HELD: u8, T>(
        &self,
        context: &mut KernelContext<'_, HELD>,
        operation: impl FnOnce() -> T,
    ) -> Option<T> {
        self.live_uses.try_with(context, |_, _| operation())
    }

    /// Commit the checked COPY slots and the reply use under the same
    /// barrier lock used to start revocation.
    ///
    /// The caller pins the reply entry and its target through unregister.
    /// The publisher holds the destination CSpace gate and only installs
    /// reserved slots. It must not acquire locks or release references.
    pub(crate) unsafe fn commit_ipc_transfers<'a, const HELD: u8>(
        &self,
        context: &mut KernelContext<'_, HELD>,
        transfers: &mut IpcTransfers<'a, 'ipl>,
        reply: (&Lineage<'a, 'ipl>, &LiveUse, PublishedUse),
        publish: impl FnOnce(&mut IpcTransfers<'a, 'ipl>),
    ) -> Result<(), StatusCode> {
        self.live_uses.with(context, |index, _| {
            let (authority, entry, target) = reply;
            for authority in core::iter::once(authority)
                .chain(transfers.iter().flatten().map(|cap| cap.lineage()))
            {
                if !authority.belongs_to(self) {
                    return Err(StatusCode::INVALID_ARGUMENT);
                }
                authority.check_live()?;
            }
            if let Some(identity) = authority.descendant_identity() {
                unsafe { entry.register(index, identity, target) };
            }
            publish(transfers);
            Ok(())
        })
    }

    pub(crate) fn with_wait<const HELD: u8, T>(
        &self,
        context: &mut KernelContext<'_, HELD>,
        descendant: NonZeroU64,
        entry: usize,
        operation: impl FnOnce(PublishedUse) -> T,
    ) -> Option<T> {
        self.live_uses.with(context, |index, _| {
            let cursor = index.find(&(descendant, entry));
            let entry = cursor.get()?;
            Some(operation(entry.target(descendant)?))
        })
    }

    pub(super) fn find_use<'a>(
        &'a self,
        context: &mut KernelContext<'_>,
        branch: NonNull<LineageRecord>,
        epoch: u64,
    ) -> Option<(UseOwner<'a, 'ipl>, NonZeroU64)> {
        use intrusive_collections::Bound;
        self.state.try_with(context, |_, held| {
            // The caller owns the branch. The allocator lock keeps the
            // cursor stable and the use index protects the owner record.
            let descendant = unsafe { branch.as_ref() }.swept_descendant(epoch)?;
            self.live_uses.try_with(held, |index, _| {
                let cursor = index.lower_bound(Bound::Included(&(descendant, 0)));
                let entry = cursor.get()?;
                let address = ptr::from_ref(entry).addr();
                let owner = match entry.target(descendant)? {
                    PublishedUse::Signal(signal, kind) => {
                        UseOwner::Signal(unsafe { SignalRef::retain_published(signal) }?, kind)
                    }
                    PublishedUse::FaultPort(thread) => {
                        UseOwner::FaultPort(unsafe { thread.retain() }?)
                    }
                    PublishedUse::DeviceDma(device) => UseOwner::DeviceDma(
                        unsafe { crate::libk::object_ref::ObjectRef::retain_published(device) }?,
                    ),
                    PublishedUse::DeviceTransfer(device) => UseOwner::DeviceTransfer(
                        unsafe { crate::libk::object_ref::ObjectRef::retain_published(device) }?,
                    ),
                    PublishedUse::Mapping(space, address) => {
                        UseOwner::Mapping(unsafe { space.retain() }?, address)
                    }
                    PublishedUse::Reply(port, _) => UseOwner::Reply(
                        unsafe { crate::libk::object_ref::ObjectRef::retain_published(port) }?,
                        address,
                    ),
                    PublishedUse::PortWait(port, _) => UseOwner::PortWait(
                        unsafe { crate::libk::object_ref::ObjectRef::retain_published(port) }?,
                        address,
                    ),
                    PublishedUse::SignalWait(signal, _) => UseOwner::SignalWait(
                        unsafe { SignalRef::retain_published(signal) }?,
                        address,
                    ),
                    PublishedUse::FutexWait(region, _) => UseOwner::FutexWait(
                        unsafe { crate::libk::object_ref::ObjectRef::retain_published(region) }?,
                        address,
                    ),
                    PublishedUse::Window(thread) => UseOwner::Window(unsafe { thread.retain() }?),
                };
                Some((owner, descendant))
            }).flatten()
        }).flatten()
    }

    pub(super) fn set_lineage_slot(
        &self,
        context: &mut KernelContext<'_>,
        record: NonNull<LineageRecord>,
        slot: Option<CapabilitySlot>,
    ) {
        self.state.with(context, |_, _| {
            // The Lineage keeps its record live throughout this update.
            unsafe { record.as_ref().set_slot(slot) };
        });
    }

    #[cfg(feature = "ipl-tests")]
    pub(super) fn lineage_slot(
        &self,
        context: &mut KernelContext<'_>,
        record: NonNull<LineageRecord>,
    ) -> Option<CapabilitySlot> {
        self.state
            .with(context, |_, _| unsafe { record.as_ref().slot() })
    }
    pub(super) fn begin_revocation(
        &self,
        context: &mut KernelContext<'_>,
        record: NonNull<LineageRecord>,
    ) -> Result<u64, StatusCode> {
        self.state
            .try_with(context, |state, held| {
                self.live_uses.try_with(held, |_, _| {
                    self.revocation_started.store(true, Ordering::Release);
                    // The calling capability owns this record throughout the call.
                    unsafe { record.as_ref().begin_revocation(state.last_incarnation) }
                })
            })
            .flatten()
            .unwrap_or(Err(StatusCode::BUSY))
    }

    pub(super) fn sweep_lineage(
        &self,
        context: &mut KernelContext<'_>,
        record: NonNull<LineageRecord>,
        epoch: u64,
    ) -> Result<lineage::SweepStep, StatusCode> {
        self.state.try_with(context, |state, _| unsafe {
            record.as_ref().sweep(&state.lineage_index, epoch)
        }).unwrap_or(Err(StatusCode::BUSY))
    }

    pub(super) fn complete_revocation(
        &self,
        context: &mut KernelContext<'_>,
        record: NonNull<LineageRecord>,
        epoch: u64,
    ) -> Result<(), StatusCode> {
        self.state.try_with(context, |_, _| {
            // The calling capability owns this record throughout the call.
            unsafe { record.as_ref().complete_revocation(epoch) }
        }).unwrap_or(Err(StatusCode::BUSY))
    }

    pub(super) fn take_revoked_slot<'a>(
        &'a self,
        context: &mut KernelContext<'_>,
        branch: NonNull<LineageRecord>,
        epoch: u64,
    ) -> Option<crate::sys::objects::Capability<'a, 'ipl>> {
        self.state.try_with(context, |state, held| {
            let (slot, record) =
                unsafe { branch.as_ref() }.descendant_slot(&state.lineage_index, epoch)?;
            let record = unsafe { record.as_ref() };
            // The slot's owning lineage keeps the location valid until
            // its local owner clears it under this lock. The table gate
            // never waits with this lock held.
            let capability = unsafe {
                crate::sys::objects::take_revoked_slot(
                    held,
                    slot,
                    record.identity(),
                    |held, pool| self.drain_revoked_pool(state, held, pool),
                )
            }?;
            unsafe { record.set_slot(None) };
            Some(capability)
        }).flatten()
    }

    fn drain_revoked_pool(
        &self,
        state: &mut FrameState<'_>,
        held: &mut KernelContext<'_, FRAME_RANK>,
        pool: &Pool<'_, 'ipl>,
    ) -> bool {
        if !ptr::eq(pool.allocator(), self) {
            return false;
        }
        let PoolId::Child(address) = pool.id() else {
            return false;
        };
        // The caller retains the actual Pool reference until all observer
        // hooks are detached. Closing denies new references or charges.
        let child = unsafe { &mut *self.child(address) };
        if child.references != 1 || child.account.life == Life::Dead {
            return false;
        }
        child.account.life = Life::Closing;
        child.account.detach_one_threshold(|signal, authority| {
            self.retire_pool_source(state, held, signal, authority);
        })
    }

    pub(super) fn pin_revocation(
        &self,
        context: &mut KernelContext<'_>,
        key: LineageKey,
    ) -> Result<Option<Lineage<'_, 'ipl>>, PoolError> {
        self.state.with(context, |state, _| self.pin_lineage(state, key))
    }

    pub(super) fn try_pin_revocation(
        &self,
        context: &mut KernelContext<'_>,
        key: LineageKey,
    ) -> Option<Result<Option<Lineage<'_, 'ipl>>, PoolError>> {
        self.state.try_with(context, |state, _| self.pin_lineage(state, key))
    }

    fn pin_lineage(
        &self,
        state: &FrameState<'_>,
        key: LineageKey,
    ) -> Result<Option<Lineage<'_, 'ipl>>, PoolError> {
        let cursor = state.lineage_index.find(&key);
        let Some(record) = cursor.get() else {
            return Ok(None);
        };
        unsafe { Lineage::pin_indexed(self, NonNull::from(record)) }
    }

    pub(super) fn queue_revocation(
        &self,
        context: &mut KernelContext<'_>,
        record: NonNull<LineageRecord>,
        epoch: u64,
    ) -> bool {
        self.state.with(context, |state, _| {
            // The queue takes a live reference, so this link cannot be
            // used for retirement while it is on the revocation queue.
            if !unsafe { record.as_ref() }.queue_revocation(epoch) {
                return false;
            }
            state
                .orphaned_revocations
                .push_back(unsafe { UnsafeRef::from_raw(record.as_ptr()) });
            self.revocation_pending.store(true, Ordering::Release);
            true
        })
    }

    pub fn service_revocation(&self, context: &mut KernelContext<'_>) -> bool {
        RetirementQueue::service(self, context);
        if !self.revocation_pending.load(Ordering::Acquire) {
            return self.space_retirements.pending();
        }
        let work = self.state.with(context, |state, _| {
            let next = state.orphaned_revocations.pop_front();
            self.revocation_pending
                .store(!state.orphaned_revocations.is_empty(), Ordering::Release);
            let record = next?;
            let epoch = record.dequeue_revocation();
            Some((NonNull::new(UnsafeRef::into_raw(record)).unwrap(), epoch))
        });
        let Some((record, epoch)) = work else {
            return self.space_retirements.pending();
        };
        let work = lineage::Revocation::from_record(self, unsafe { record.as_ref() }, epoch);
        let branch = unsafe { Lineage::from_queued(self, record) };
        for _ in 0..lineage::REVOCATION_BATCH {
            match work.step_pinned(context, &branch) {
                lineage::RevocationStep::Progress => {}
                lineage::RevocationStep::Pending => break,
                lineage::RevocationStep::Complete => {
                    branch.release(context);
                    return self.space_retirements.pending()
                        || self.revocation_pending.load(Ordering::Acquire);
                }
            }
        }
        work.queue_pinned(context, branch);
        true
    }

    fn allocate_lineage(
        &self,
        context: &mut KernelContext<'_>,
        pool: PoolId,
        location: Option<CapabilitySlot>,
    ) -> Result<FirstDerivation, PoolError> {
        self.state.with(context, |state, held| {
            let identity =
                NonZeroU64::new(state.new_incarnation()?).ok_or(PoolError::IncarnationLimit)?;
            let (page, root) = self.reserve_lineage_slot(state, held, pool, identity, None, 2)?;
            match self.reserve_lineage_slot(state, held, pool, identity, Some((root, 0)), 1) {
                Ok((_, child)) => {
                    unsafe { child.as_ref().set_slot(location) };
                    Ok((root, child))
                }
                Err(error) => {
                    // A fresh page always fits both records. A failure here
                    // can only follow filling a page that already held records.
                    unsafe { self.return_lineage_slot(state, page, root) };
                    Err(error)
                }
            }
        })
    }

    fn reserve_lineage_slot(
        &self,
        state: &mut FrameState<'_>,
        held: &mut KernelContext<'_, FRAME_RANK>,
        pool: PoolId,
        root: NonZeroU64,
        parent: Option<(NonNull<LineageRecord>, u64)>,
        references: usize,
    ) -> Result<(NonNull<LineagePage>, NonNull<LineageRecord>), PoolError> {
        let identity =
            NonZeroU64::new(state.new_incarnation()?).ok_or(PoolError::IncarnationLimit)?;
        let account = self.account(state, pool);
        account.check_live()?;
        if account.lineage_pages.is_empty() {
            account.check_charge(PAGE_SIZE)?;
            let run = self.reserve_run(
                state,
                pool,
                NonZeroUsize::MIN,
                PAGE_SIZE,
                PAGE_SIZE,
                PhysAddr::new(self.hhdm.physical_coverage_end()),
            )?;
            let page = run.virtual_range.start().get() as *mut LineagePage;
            let account = self.account(state, pool);
            // The reserved bitmap frame becomes the slab's backing.
            unsafe {
                page.write(LineagePage::new(pool, run.first));
                account.lineage_pages.push_front(UnsafeRef::from_raw(page));
            }
            account.commit_charge(held, PAGE_SIZE, 0);
        }
        let mut cursor = self.account(state, pool).lineage_pages.front_mut();
        // Only non-full pages are linked, under the allocator lock.
        let page = cursor.get().unwrap();
        let pointer = page.page();
        let (parent, epoch) = parent.map_or((None, 0), |(parent, epoch)| (Some(parent), epoch));
        let (slot, full) = unsafe { page.allocate(root, identity, parent, epoch, references) };
        if let Some(parent) = parent {
            // Before publication the child already owns a parent reference.
            unsafe { parent.as_ref().register_child() };
        }
        if full {
            cursor.remove();
        }
        unsafe {
            state
                .lineage_index
                .insert(UnsafeRef::from_raw(slot.as_ptr()))
        };
        Ok((pointer, slot))
    }

    /// The caller owns the last reference to this record on the given page.
    pub(super) unsafe fn release_derivation<const HELD: u8>(
        &self,
        context: &mut KernelContext<'_, HELD>,
        page: NonNull<LineagePage>,
        record: NonNull<LineageRecord>,
    ) {
        let reap = self.state.with(context, |state, _| unsafe {
            self.return_lineage_slot(state, page, record)
        });
        self.reap_pools(context, reap);
    }

    /// Transfer exclusive ownership of a zero-reference line of ancestry.
    pub(super) unsafe fn defer_derivation<const HELD: u8>(
        &self,
        context: &mut KernelContext<'_, HELD>,
        record: NonNull<LineageRecord>,
    ) {
        self.state.with(context, |state, _| {
            // The retired record remains charged until it leaves this list.
            state
                .retired_lineage
                .push_back(unsafe { UnsafeRef::from_raw(record.as_ptr()) });
            self.lineage_pending.store(true, Ordering::Release);
        });
    }

    pub fn reclaim_lineage_batch(&self, context: &mut KernelContext<'_>) -> bool {
        if !self.lineage_pending.load(Ordering::Acquire) {
            return false;
        }
        let record = self.state.with(context, |state, _| {
            let record = state.retired_lineage.pop_front();
            self.lineage_pending
                .store(!state.retired_lineage.is_empty(), Ordering::Release);
            record
        });
        if let Some(record) = record {
            // Removing the link transfers exclusive ownership to this CPU.
            let record = NonNull::new(UnsafeRef::into_raw(record)).unwrap();
            unsafe { lineage::reclaim(self, context, record) };
        }
        self.lineage_pending.load(Ordering::Acquire)
    }

    /// The initialized slot is either unpublished or exclusively retired.
    unsafe fn return_lineage_slot(
        &self,
        state: &mut FrameState<'_>,
        page: NonNull<LineagePage>,
        record: NonNull<LineageRecord>,
    ) -> Option<PhysAddr> {
        let slab = unsafe { page.as_ref() };
        unsafe {
            state
                .lineage_index
                .cursor_mut_from_ptr(record.as_ptr())
                .remove();
            record.as_ref().unlink();
        }
        let pool = slab.pool;
        let first = slab.first;
        let (full, empty) = unsafe { slab.free(record) };
        let account = self.account(state, pool);
        if full {
            unsafe {
                account
                    .lineage_pages
                    .push_front(UnsafeRef::from_raw(page.as_ptr()))
            };
        }
        if !empty {
            return None;
        }
        // The empty slab owns no records. Unlink it before freeing
        // the frame and its charge under the same lock.
        unsafe { account.lineage_pages.cursor_mut_from_ptr(page.as_ptr()) }.remove();
        account.usage.charged_bytes -= PAGE_SIZE;
        state.bitmap.fill(first..first + 1, false);
        state.allocated_pages -= 1;
        self.claim_reap(pool)
    }

    fn reserve_run(
        &self,
        state: &mut FrameState<'_>,
        pool: PoolId,
        pages: NonZeroUsize,
        bytes: u64,
        alignment: u64,
        ceiling: PhysAddr,
    ) -> Result<FrameRun<'_, 'ipl>, BootAllocError> {
        if pages.get() > self.total_pages - state.allocated_pages {
            return Err(BootAllocError::Exhausted);
        }
        let mut offset = self.total_pages;
        for range in self.ranges.iter().rev() {
            let base = range.start().get();
            offset -= pages_in(*range);
            let mut limit = range.end().get().min(ceiling.get()) & !(PAGE_SIZE - 1);
            if bytes == PAGE_SIZE && alignment == PAGE_SIZE {
                let end = offset + (limit.saturating_sub(base) / PAGE_SIZE) as usize;
                let Some(free) = state.bitmap.last_clear(offset..end) else {
                    continue;
                };
                limit = base + (free - offset + 1) as u64 * PAGE_SIZE;
            }
            while let Some(start) = limit.checked_sub(bytes) {
                let start = start & !(alignment - 1);
                if start < base {
                    break;
                }
                let first = offset + ((start - base) / PAGE_SIZE) as usize;
                if let Some(occupied) = state.bitmap.last_set(first..first + pages.get()) {
                    limit = base + (occupied - offset) as u64 * PAGE_SIZE;
                    continue;
                }
                let physical = PhysRange::from_start_len(PhysAddr::new(start), bytes)
                    .map_err(|_| BootAllocError::SizeOverflow)?;
                let virtual_range = self
                    .hhdm
                    .physical_to_virtual(physical)
                    .map_err(BootAllocError::Address)?;
                state.bitmap.fill(first..first + pages.get(), true);
                state.allocated_pages += pages.get();
                return Ok(FrameRun {
                    allocator: self,
                    pool,
                    first,
                    pages: pages.get(),
                    physical,
                    virtual_range,
                });
            }
        }
        Err(BootAllocError::Exhausted)
    }
    /// Recover the exclusive lease represented by an owned DAT entry.
    /// The caller has removed every hardware reference to the run and
    /// guarantees that no other lease exists for these frames and the
    /// original charge is still held by this Pool.
    pub(super) unsafe fn recover_run(
        &self,
        physical: PhysRange,
        pool: PoolId,
    ) -> Option<FrameRun<'_, 'ipl>> {
        if !physical.start().get().is_multiple_of(PAGE_SIZE)
            || !physical.end().get().is_multiple_of(PAGE_SIZE)
        {
            return None;
        }
        let virtual_range = self.hhdm.physical_to_virtual(physical).ok()?;
        let mut first = 0;
        for range in self.ranges {
            if range.contains(physical) {
                first += ((physical.start().get() - range.start().get()) / PAGE_SIZE) as usize;
                return Some(FrameRun {
                    allocator: self,
                    pool,
                    first,
                    pages: pages_in(physical),
                    physical,
                    virtual_range,
                });
            }
            first += pages_in(*range);
        }
        None
    }
}

#[must_use]
pub struct FrameRun<'allocator, 'ipl> {
    allocator: &'allocator FrameAllocator<'ipl>,
    pool: PoolId,
    first: usize,
    pages: usize,
    physical: PhysRange,
    virtual_range: VirtRange,
}

impl<'allocator, 'ipl> FrameRun<'allocator, 'ipl> {
    pub(crate) fn allocator(&self) -> &'allocator FrameAllocator<'ipl> {
        self.allocator
    }

    pub(super) fn allocate_derivation(
        &self,
        context: &mut KernelContext<'_>,
        root: NonZeroU64,
        parent: NonNull<LineageRecord>,
        location: Option<CapabilitySlot>,
    ) -> Result<NonNull<LineageRecord>, StatusCode> {
        self.allocator
            .allocate_derivation(context, self.pool, root, parent, location)
    }

    pub(super) fn allocate_lineage(
        &self,
        context: &mut KernelContext<'_>,
        location: Option<CapabilitySlot>,
    ) -> Result<FirstDerivation, PoolError> {
        self.allocator
            .allocate_lineage(context, self.pool, location)
    }

    pub(super) fn belongs_to(&self, allocator: &FrameAllocator<'ipl>) -> bool {
        ptr::eq(self.allocator, allocator)
    }

    pub fn physical(&self) -> PhysRange {
        self.physical
    }

    pub fn virtual_range(&self) -> VirtRange {
        self.virtual_range
    }

    /// Allocate from the same Pool. This run keeps its account in storage,
    /// including after the last Pool handle closes it to new allocations.
    pub fn allocate_page(
        &self,
        context: &mut KernelContext<'_>,
    ) -> Result<FrameRun<'allocator, 'ipl>, PoolError> {
        self.allocate_page_below(context, PhysAddr::new(u64::MAX))
    }

    pub fn allocate_page_below(
        &self,
        context: &mut KernelContext<'_>,
        ceiling: PhysAddr,
    ) -> Result<FrameRun<'allocator, 'ipl>, PoolError> {
        self.allocator.allocate_charged(
            context,
            self.pool,
            NonZeroUsize::MIN,
            NonZeroUsize::MIN,
            ceiling,
        )
    }

    pub unsafe fn release<const HELD: u8>(self, context: &mut KernelContext<'_, HELD>) {
        let reap = self.allocator.state.with(context, |state, _| {
            self.return_frames(state);
            let account = self.allocator.account(state, self.pool);
            account.usage.charged_bytes -= self.physical.byte_len();
            self.allocator.claim_reap(self.pool)
        });
        self.allocator.reap_pools(context, reap);
    }

    fn return_frames(&self, state: &mut FrameState<'_>) {
        state.bitmap.fill(self.first..self.first + self.pages, false);
        state.allocated_pages -= self.pages;
    }
}

fn pages_in(range: PhysRange) -> usize {
    ((range.end().get() - range.start().get()) / PAGE_SIZE) as usize
}
