// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

use super::*;
use super::successor::RetiredRoot;
use crate::hal::zarch::cpu::ipi::{self, TlbPurge};
use core::sync::atomic::Ordering::SeqCst;
use intrusive_collections::{LinkedList, UnsafeRef, intrusive_adapter};

/// Maximum incomplete purge polls in one uninterrupted live-edit attempt.
pub(crate) const LIVE_EDIT_PURGE_PASS_LIMIT: usize = 1 << 20;

/// A hardware attachment, from admission through restoration of CR1 and
/// any secondary or program-call state. Nested copies borrow the outer use.
pub(super) struct Attachment<'s> {
    pub(super) asce: Asce,
    active: &'s CpuHistory,
    history: &'s CpuHistory,
    cpu: LogicalCpuId,
    outer: bool,
    temporary: bool,
}

impl<'s> Attachment<'s> {
    pub(super) fn nested(space: &'s AddressSpace<'_, '_>, cpu: LogicalCpuId) -> Option<Self> {
        let root = space.roots.iter().find(|root| root.active.is_active(cpu))?;
        Some(Self {
            asce: root.asce(space.root_level),
            active: &root.active,
            history: &root.history,
            cpu,
            outer: false,
            temporary: false,
        })
    }

    // The edit lock orders attachment admission and history with root publication.
    pub(super) fn enter(space: &'s AddressSpace<'_, '_>, cpu: LogicalCpuId) -> Option<Self> {
        if space.quiescing.load(SeqCst) {
            return None;
        }
        let root = space.current_version();
        let temporary = !root.history.contains(cpu);
        if temporary {
            root.history.record(cpu);
        }
        root.active.set_active(cpu, true);
        Some(Self {
            asce: root.asce(space.root_level),
            active: &root.active,
            history: &root.history,
            cpu,
            outer: true,
            temporary,
        })
    }

    pub(super) fn retain(&mut self) {
        self.temporary = false;
    }

    pub(super) fn retain_for_dispatch(&mut self, local_clearing: bool) {
        if self.temporary && (!local_clearing || self.history.keep_after_dispatch(self.cpu)) {
            self.retain();
        }
    }
}

impl Drop for Attachment<'_> {
    fn drop(&mut self) {
        if self.temporary {
            irq::with_disabled(|| {
                dat::purge_local_tlb();
                self.active.set_active(self.cpu, false);
                self.history.forget(self.cpu);
            });
        } else if self.outer {
            self.active.set_active(self.cpu, false);
        }
    }
}

pub(super) struct TranslationPurge {
    next_cpu: u16,
    pending: Option<TlbPurge>,
}

impl TranslationPurge {
    pub(super) const fn new() -> Self {
        Self {
            next_cpu: 0,
            pending: None,
        }
    }

    /// The caller has closed attachment admission. Issue a purge only
    /// after a CPU has restored its registers, so it cannot refill the TLB.
    pub(super) fn poll<const RANK: u8>(
        &mut self,
        context: &KernelContext<'_, RANK>,
        history: &CpuHistory,
        active: &CpuHistory,
    ) -> bool {
        if let Some(purge) = &mut self.pending {
            if !purge.poll() {
                return false;
            }
            self.pending = None;
            return false;
        }
        let Some(index) = history.next_cpu(self.next_cpu) else {
            return true;
        };
        {
            let cpu = CPUS
                .online_index(index)
                .expect("RECORDED SPACE CPU REMAINS ONLINE");
            if active.is_active(cpu.logical_id) {
                ipi::try_signal(cpu);
                return false;
            }
            if cpu.logical_id == context.cpu().logical_id {
                dat::purge_local_tlb();
                self.next_cpu = index + 1;
                return false;
            }
            self.pending =
                TlbPurge::try_request(cpu).unwrap_or_else(|error| terminate(Some(error.record())));
            if self.pending.is_some() {
                self.next_cpu = index + 1;
            }
            return false;
        }
    }
}

pub(super) struct EditState {
    pub(super) purge: TranslationPurge,
    pub(super) revoked_mapping: Option<(VirtAddr, NonZeroU64)>,
    pub(super) retired_root: Option<RetiredRoot>,
    pub(super) retirement: Option<TableDrain>,
}

impl EditState {
    pub(super) const fn new() -> Self {
        Self {
            purge: TranslationPurge::new(),
            revoked_mapping: None,
            retired_root: None,
            retirement: None,
        }
    }

    pub(super) fn check_root_edit(&self) -> Result<(), DatError> {
        if self.retired_root.is_some() {
            return Err(DatError::EditContended);
        }
        Ok(())
    }
}

/// Retains the Space while its translation users drain. No mapping changes
/// before the caller commits, so cancellation can reopen admission at once.
#[must_use]
pub(crate) struct SpaceQuiesce<'a, 'ipl> {
    space: SpaceRef<'a, 'ipl>,
    owns_gate: bool,
    passes: usize,
}

impl<'a, 'ipl> SpaceQuiesce<'a, 'ipl> {
    pub(super) fn begin(space: SpaceRef<'a, 'ipl>, progress: &mut TranslationPurge) -> Self {
        let mut pending = Self {
            space,
            owns_gate: false,
            passes: 0,
        };
        assert!(pending.acquire(progress));
        pending
    }

    // Called with the edit lock. Resume starts a fresh acknowledgement
    // pass because other threads could have attached during suspension.
    pub(super) fn acquire(&mut self, progress: &mut TranslationPurge) -> bool {
        if !self.owns_gate {
            let space = self.space.get();
            if space.quiescing.load(SeqCst) {
                return false;
            }
            *progress = TranslationPurge::new();
            space.quiescing.store(true, SeqCst);
            self.owns_gate = true;
            self.passes = 0;
        }
        true
    }

    pub(super) fn poll(
        &mut self,
        progress: &mut TranslationPurge,
        context: &KernelContext<'_, SPACE_EDIT_RANK>,
    ) -> Result<bool, DatError> {
        if !self.acquire(progress) {
            return Ok(false);
        }
        let space = self.space.get();
        let root = space.current_version();
        if progress.poll(context, &root.history, &root.active) {
            return Ok(true);
        }
        // A successful purge can be followed by several commit retries.
        // Count only passes that actually found the purge incomplete.
        self.passes += 1;
        if self.passes >= LIVE_EDIT_PURGE_PASS_LIMIT {
            return Err(DatError::InvalidationUnavailable);
        }
        Ok(false)
    }

    pub(crate) fn pause(&mut self) {
        if self.owns_gate {
            self.space.get().quiescing.store(false, SeqCst);
            self.owns_gate = false;
        }
    }

    pub(crate) fn release(mut self) -> SpaceRef<'a, 'ipl> {
        self.pause();
        self.space
    }

    pub(super) fn space(&self) -> &AddressSpace<'a, 'ipl> {
        self.space.get()
    }
}

intrusive_adapter!(ClosingSpaces = UnsafeRef<AddressSpace<'static, 'static>>:
    AddressSpace<'static, 'static> { retirement_link => LinkedListAtomicLink });

/// Holds final Space references from revocation until each root is drained.
/// The queue is stored in the Space's allocator, which owns the erased lifetime.
pub(in crate::mm) struct RetirementQueue {
    spaces: QSpinLock<LinkedList<ClosingSpaces>, SPACE_EDIT_RANK>,
    pending: AtomicBool,
}

impl RetirementQueue {
    pub(in crate::mm) const fn new() -> Self {
        Self {
            spaces: QSpinLock::new(LinkedList::new(ClosingSpaces::NEW)),
            pending: AtomicBool::new(false),
        }
    }

    pub(super) fn push(context: &mut KernelContext<'_>, retirement: SpaceRetirement<'_, '_>) {
        let queue = &retirement.space.get().frames.space_retirements;
        queue.spaces.with(context, |spaces, _| {
            let space = retirement.space.into_raw().cast();
            spaces.push_back(unsafe { UnsafeRef::from_raw(space) });
            queue.pending.store(true, Ordering::Release);
        });
    }

    pub(in crate::mm) fn pending(&self) -> bool {
        self.pending.load(Ordering::Acquire)
    }

    pub(in crate::mm) fn service(frames: &FrameAllocator<'_>, context: &mut KernelContext<'_>) {
        let queue = &frames.space_retirements;
        if !queue.pending() {
            return;
        }
        let retirement = queue.spaces.try_with(context, |spaces, _| {
            let space = spaces.pop_front();
            queue.pending.store(!spaces.is_empty(), Ordering::Release);
            space.map(|space| SpaceRetirement {
                space: unsafe { RetiredRef::from_raw(UnsafeRef::into_raw(space).cast()) },
            })
        });
        if let Some(Some(mut retirement)) = retirement {
            match retirement.step(context, false) {
                SpaceRetirementStep::Complete => retirement.finish(context),
                _ => Self::push(context, retirement),
            }
        }
    }
}
