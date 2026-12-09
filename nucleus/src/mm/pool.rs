// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

use super::{
    boot::BootAllocError,
    frames::{FRAME_RANK, FrameAllocator, FrameRun},
    lineage::{
        AvailableMappingPage, AvailableMappingPages, AvailablePage, AvailablePages, Lineage,
        RetainedLineage,
    },
};
use crate::{
    hal::zarch::cpu::clock::TimingFacilities,
    sync::KernelContext,
    sys::{
        port::Port,
        signal::{PendingSignal, PoolSource, PublishedSignal},
    },
};
use affine_uf::{address::PhysAddr, status::StatusCode};
use affine_messages::{Diagnostic, Record, ids};
use core::{iter, num::NonZeroUsize};
use intrusive_collections::{
    Bound, KeyAdapter, RBTree, RBTreeAtomicLink, UnsafeRef, intrusive_adapter,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PoolError {
    OutOfPool,
    OutOfFrames,
    Closed,
    InvalidParent,
    Busy,
    ReferenceLimit,
    IncarnationLimit,
    Allocation(BootAllocError),
}

impl From<BootAllocError> for PoolError {
    fn from(error: BootAllocError) -> Self {
        match error {
            BootAllocError::Exhausted => Self::OutOfFrames,
            _ => Self::Allocation(error),
        }
    }
}

impl From<PoolError> for StatusCode {
    fn from(error: PoolError) -> Self {
        match error {
            PoolError::OutOfPool => Self::OUT_OF_POOL,
            PoolError::OutOfFrames => Self::OUT_OF_FRAMES,
            PoolError::Closed => Self::PEER_CLOSED,
            PoolError::InvalidParent => Self::INVALID_ARGUMENT,
            PoolError::Busy => Self::BUSY,
            PoolError::ReferenceLimit | PoolError::IncarnationLimit => Self::LIMIT_EXCEEDED,
            PoolError::Allocation(_) => Self::INTERNAL_FAILURE,
        }
    }
}

impl Diagnostic for PoolError {
    fn record(&self) -> Record {
        match *self {
            Self::OutOfPool => ids::AFNMMPL001E,
            Self::OutOfFrames => ids::AFNMMPL006E,
            Self::Closed => ids::AFNMMPL002E,
            Self::InvalidParent => ids::AFNMMPL003E,
            Self::Busy => ids::AFNMMPL004E,
            Self::ReferenceLimit => ids::AFNMMPL005E,
            Self::IncarnationLimit => ids::AFNMMPL007E,
            Self::Allocation(error) => error.record(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PoolUsage {
    pub total_bytes: u64,
    pub charged_bytes: u64,
    pub delegated_bytes: u64,
}

pub struct PoolInfo {
    pub incarnation: u64,
    pub usage: PoolUsage,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PoolId {
    Root,
    Child(PhysAddr),
}

/// An owning reference to a child Pool, or a view of the permanent root Pool.
/// The owner releases a child reference with `close` in kernel context.
#[must_use]
pub struct Pool<'a, 'ipl> {
    frames: &'a FrameAllocator<'ipl>,
    id: PoolId,
}

impl<'a, 'ipl> Pool<'a, 'ipl> {
    pub(super) fn root(frames: &'a FrameAllocator<'ipl>) -> Self {
        Self {
            frames,
            id: PoolId::Root,
        }
    }

    pub(crate) fn allocator(&self) -> &'a FrameAllocator<'ipl> {
        self.frames
    }

    pub(super) fn id(&self) -> PoolId {
        self.id
    }

    /// The Signal binding pins the observation node and its Port.
    pub(crate) unsafe fn attach_threshold(
        &self,
        context: &mut KernelContext<'_, 1>,
        signal: &PendingSignal,
        threshold: u64,
        port: &Port<'a, 'ipl>,
        authority: &mut [Lineage<'a, 'ipl>; 2],
        owner: PublishedSignal,
    ) -> Result<(), StatusCode> {
        unsafe {
            self.frames.attach_threshold(
                context,
                signal,
                PoolSource {
                    pool: self.id,
                    threshold,
                    port: core::ptr::from_ref(port).cast(),
                },
                authority,
                owner,
            )
        }
    }

    pub fn usage(&self, context: &mut KernelContext<'_>) -> Result<PoolUsage, PoolError> {
        Ok(self.info(context)?.usage)
    }

    pub fn info(&self, context: &mut KernelContext<'_>) -> Result<PoolInfo, PoolError> {
        // This owning reference pins the account in its allocator.
        unsafe { self.frames.pool_info(context, self.id) }
    }

    pub fn new_incarnation(&self, context: &mut KernelContext<'_>) -> Result<u64, PoolError> {
        self.frames.new_incarnation(context)
    }

    pub fn split(&self, context: &mut KernelContext<'_>, quota: u64) -> Result<Self, PoolError> {
        let id = unsafe { self.frames.split_pool(context, self.id, quota) }?;
        Ok(Self {
            frames: self.frames,
            id,
        })
    }

    pub fn duplicate(&self, context: &mut KernelContext<'_>) -> Result<Self, PoolError> {
        unsafe { self.frames.retain_pool(context, self.id) }?;
        Ok(Self {
            frames: self.frames,
            id: self.id,
        })
    }

    pub fn merge(
        &self,
        context: &mut KernelContext<'_>,
        child: &Pool<'_, 'ipl>,
    ) -> Result<(), PoolError> {
        if !core::ptr::eq(self.frames, child.frames) {
            return Err(PoolError::InvalidParent);
        }
        // Both references pin accounts in the same allocator.
        unsafe { self.frames.merge_pool(context, self.id, child.id) }
    }

    pub fn close<const RANK: u8>(self, context: &mut KernelContext<'_, RANK>) {
        // Consuming self releases exactly this reference.
        unsafe { self.frames.close_pool(context, self.id) };
    }

    pub fn allocate_page(
        &self,
        context: &mut KernelContext<'_>,
    ) -> Result<FrameRun<'a, 'ipl>, PoolError> {
        // The reference keeps the Pool live in storage until allocation has
        // either installed its own charge or returned an error.
        unsafe {
            self.frames.allocate_in(
                context,
                self.id,
                NonZeroUsize::MIN,
                NonZeroUsize::MIN,
                PhysAddr::new(u64::MAX),
            )
        }
    }

    pub fn allocate_page_below(
        &self,
        context: &mut KernelContext<'_>,
        ceiling: PhysAddr,
    ) -> Result<FrameRun<'a, 'ipl>, PoolError> {
        unsafe {
            self.frames.allocate_in(
                context,
                self.id,
                NonZeroUsize::MIN,
                NonZeroUsize::MIN,
                ceiling,
            )
        }
    }

    pub fn allocate_run(
        &self,
        context: &mut KernelContext<'_>,
        pages: NonZeroUsize,
        ceiling: PhysAddr,
    ) -> Result<FrameRun<'a, 'ipl>, PoolError> {
        unsafe {
            self.frames
                .allocate_in(context, self.id, pages, NonZeroUsize::MIN, ceiling)
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Life {
    Live,
    Closing,
    Dead,
}

intrusive_adapter!(Thresholds = UnsafeRef<PendingSignal>: PendingSignal { pool_link => RBTreeAtomicLink });

impl<'key> KeyAdapter<'key> for Thresholds {
    type Key = u64;

    fn get_key(&self, signal: &'key PendingSignal) -> u64 {
        // Tree access is serialized by the allocator. Every indexed node has a source.
        unsafe { signal.pool_source() }.unwrap().threshold
    }
}

pub(super) struct Account {
    pub life: Life,
    pub incarnation: u64,
    pub usage: PoolUsage,
    pub lineage_pages: AvailablePages,
    pub mapping_pages: AvailableMappingPages,
    thresholds: RBTree<Thresholds>,
}

impl Account {
    pub fn new(quota: u64, incarnation: u64) -> Self {
        Self {
            life: Life::Live,
            thresholds: RBTree::new(Thresholds::NEW),
            lineage_pages: AvailablePages::new(AvailablePage::NEW),
            mapping_pages: AvailableMappingPages::new(AvailableMappingPage::NEW),
            incarnation,
            usage: PoolUsage {
                total_bytes: quota,
                charged_bytes: 0,
                delegated_bytes: 0,
            },
        }
    }

    pub fn check_live(&self) -> Result<(), PoolError> {
        match self.life {
            Life::Live => Ok(()),
            Life::Closing | Life::Dead => Err(PoolError::Closed),
        }
    }

    fn uncommitted(&self) -> u64 {
        self.usage.total_bytes - self.usage.charged_bytes - self.usage.delegated_bytes
    }

    /// The allocator lock is held. The Signal and its Port stay pinned until removal.
    pub(super) unsafe fn attach_threshold(
        &mut self,
        context: &mut KernelContext<'_, FRAME_RANK>,
        signal: &PendingSignal,
        source: PoolSource,
        authority: impl FnOnce() -> [RetainedLineage; 2],
    ) -> Result<(), PoolError> {
        self.check_live()?;
        if unsafe { signal.pool_source() }.is_some() {
            return Err(PoolError::Busy);
        }
        unsafe { signal.install_pool_source(source, authority()) };
        self.thresholds
            .insert(unsafe { UnsafeRef::from_raw(signal) });
        if self.uncommitted() <= source.threshold {
            let timing = TimingFacilities::detect(&context.cpu().facilities);
            unsafe { signal.raise_pool(context, &timing) };
        }
        Ok(())
    }

    /// The source is indexed in this account under the allocator lock.
    pub(super) unsafe fn detach_threshold(
        &mut self,
        signal: &PendingSignal,
    ) -> [RetainedLineage; 2] {
        unsafe { self.thresholds.cursor_mut_from_ptr(signal) }.remove();
        unsafe { signal.detach_pool_source() }
    }

    /// Commit a successful reservation and publish each downward crossing
    /// before releasing the allocator lock.
    pub(super) fn commit_charge(
        &mut self,
        context: &mut KernelContext<'_, FRAME_RANK>,
        charged: u64,
        delegated: u64,
    ) {
        let previous = self.uncommitted();
        self.usage.charged_bytes += charged;
        self.usage.delegated_bytes += delegated;
        let remaining = self.uncommitted();
        if self.thresholds.is_empty() || remaining >= previous {
            return;
        }
        let mut crossed = self
            .thresholds
            .range(Bound::Included(&remaining), Bound::Excluded(&previous));
        let Some(first) = crossed.next() else {
            return;
        };
        let timing = TimingFacilities::detect(&context.cpu().facilities);
        for watcher in iter::once(first).chain(crossed) {
            unsafe { watcher.raise_pool(context, &timing) };
        }
    }

    pub fn detach_thresholds(
        &mut self,
        mut retire: impl FnMut(&PendingSignal, [RetainedLineage; 2]),
    ) {
        while self.detach_one_threshold(&mut retire) {}
    }

    pub(super) fn detach_one_threshold(
        &mut self,
        retire: impl FnOnce(&PendingSignal, [RetainedLineage; 2]),
    ) -> bool {
        if let Some(watcher) = self.thresholds.front_mut().remove() {
            retire(&watcher, unsafe { watcher.detach_pool_source() });
            true
        } else {
            false
        }
    }

    pub(super) fn has_thresholds(&self) -> bool {
        !self.thresholds.is_empty()
    }

    pub fn check_charge(&self, bytes: u64) -> Result<(), PoolError> {
        self.check_live()?;
        if bytes > self.uncommitted() {
            return Err(PoolError::OutOfPool);
        }
        Ok(())
    }

    pub fn idle(&self) -> bool {
        self.usage.charged_bytes == 0 && self.usage.delegated_bytes == 0
    }
}
