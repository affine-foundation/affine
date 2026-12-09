// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

use super::port::{Admission, Deadline, Delivery, Port, PortRef, Wait};
use crate::{
    hal::zarch::cpu::{
        clock::{MONOTONIC_CLOCK, TimingFacilities, TodTicks},
        inventory::CPUS,
        ipi,
        percpu::PerCpu,
    },
    libk::object_ref::ObjectRef,
    mm::{
        frames::{FRAME_RANK, FrameAllocator},
        lineage::{Lineage, LiveUse, RetainedLineage},
        pool::{Pool, PoolError, PoolId},
    },
    sync::{KernelContext, QSpinLock},
};
use affine_uf::{
    status::StatusCode,
    syscall::{SIGNAL_POOL_BIT, SIGNAL_TIMER_BIT},
};
use core::{
    cell::Cell,
    ptr::{self, NonNull},
    sync::atomic::{AtomicPtr, AtomicU64, AtomicUsize, Ordering},
};
use intrusive_collections::{
    KeyAdapter, LinkedListAtomicLink, RBTree, RBTreeAtomicLink, UnsafeRef, intrusive_adapter,
};

const DISARMED: u64 = u64::MAX;

use crate::mm::lineage::SignalUseKind;

#[must_use]
pub struct SignalRef<'a, 'ipl>(ObjectRef<'a, 'ipl, Signal<'a, 'ipl>>);

#[derive(Clone, Copy)]
pub(crate) struct PublishedSignal(NonNull<()>);

/// A reserved Port queue entry. The bound Port serializes changes to the
/// word and queue membership. The Signal lock serializes binding and teardown.
#[repr(C)]
pub(crate) struct PendingSignal {
    pub(super) link: LinkedListAtomicLink,
    word: AtomicU64,
    badge: AtomicU64,
    timer_link: RBTreeAtomicLink,
    deadline: AtomicU64,
    timer_port: AtomicPtr<()>,
    timer_raise: AtomicUsize,
    timer_authority: TimerAuthority,
    timer_entry: LiveUse,
    pub(crate) pool_link: RBTreeAtomicLink,
    pool_source: PoolSourceState,
    pool_entries: [LiveUse; 2],
}

impl PendingSignal {
    fn new() -> Self {
        Self {
            link: LinkedListAtomicLink::new(),
            word: AtomicU64::new(0),
            badge: AtomicU64::new(0),
            timer_link: RBTreeAtomicLink::new(),
            deadline: AtomicU64::new(DISARMED),
            timer_port: AtomicPtr::new(ptr::null_mut()),
            timer_raise: AtomicUsize::new(0),
            timer_authority: TimerAuthority(Cell::new(RetainedLineage::empty())),
            timer_entry: LiveUse::new(),
            pool_link: RBTreeAtomicLink::new(),
            pool_entries: [const { LiveUse::new() }; 2],
            pool_source: PoolSourceState {
                source: Cell::new(None),
                authority: Cell::new(core::array::from_fn(|_| RetainedLineage::empty())),
            },
        }
    }

    pub(super) fn add(&self, bits: u64) {
        self.word.fetch_or(bits, Ordering::Relaxed);
    }

    pub(super) fn clear(&self, mask: u64) -> (u64, u64) {
        let previous = self.word.fetch_and(!mask, Ordering::Relaxed);
        (previous & mask, previous & !mask)
    }

    pub(super) fn take(&self) -> (u64, u64) {
        (
            self.badge.load(Ordering::Relaxed),
            self.word.swap(0, Ordering::Relaxed),
        )
    }
}

struct TimerAuthority(Cell<RetainedLineage>);

// The owning CPU's timer queue lock serializes every authority transfer.
unsafe impl Send for TimerAuthority {}
unsafe impl Sync for TimerAuthority {}

#[derive(Clone, Copy)]
pub(crate) struct PoolSource {
    pub pool: PoolId,
    pub threshold: u64,
    pub port: *const (),
}

type TimerRaise = unsafe fn(
    *mut (),
    &mut KernelContext<'_, 2>,
    &PendingSignal,
    &TimingFacilities,
);

struct TimerPort<'a, 'ipl>(core::marker::PhantomData<(&'a (), &'ipl ())>);

impl<'a, 'ipl> TimerPort<'a, 'ipl>
where
    'ipl: 'a,
{
    unsafe fn raise(
        port: *mut (),
        context: &mut KernelContext<'_, 2>,
        signal: &PendingSignal,
        timing: &TimingFacilities,
    ) {
        let port = unsafe { &*port.cast::<Port<'a, 'ipl>>() };
        unsafe { port.raise_signal(context, signal, SIGNAL_TIMER_BIT, timing) };
    }
}

struct PoolSourceState {
    source: Cell<Option<PoolSource>>,
    authority: Cell<[RetainedLineage; 2]>,
}

// The allocator lock serializes the node and its source state. The Signal
// binding retains the Port and the pending record until detach.
unsafe impl Send for PoolSourceState {}
unsafe impl Sync for PoolSourceState {}

impl PendingSignal {
    pub(crate) fn pool_entries(&self) -> &[LiveUse; 2] {
        &self.pool_entries
    }

    /// The caller holds the allocator lock assigned by the Signal binding.
    pub(crate) unsafe fn pool_source(&self) -> Option<PoolSource> {
        self.pool_source.source.get()
    }

    /// The caller holds the allocator lock and has exclusive control of the
    /// unlinked node. An attached source's Port stays pinned through detach.
    pub(crate) unsafe fn install_pool_source(
        &self,
        source: PoolSource,
        authority: [RetainedLineage; 2],
    ) {
        self.pool_source.authority.set(authority);
        self.pool_source.source.set(Some(source));
    }

    /// The source is unlinked under the allocator lock.
    pub(crate) unsafe fn detach_pool_source(&self) -> [RetainedLineage; 2] {
        self.pool_source.source.set(None);
        self.pool_source
            .authority
            .replace(core::array::from_fn(|_| RetainedLineage::empty()))
    }

    /// The attached node is owned by its allocator lock and pins its Port.
    pub(crate) unsafe fn raise_pool(
        &self,
        context: &mut KernelContext<'_, FRAME_RANK>,
        timing: &TimingFacilities,
    ) {
        let source = unsafe { self.pool_source() }.unwrap();
        let port = unsafe { &*source.port.cast::<Port<'static, 'static>>() };
        unsafe { port.raise_signal(context, self, SIGNAL_POOL_BIT, timing) };
    }
}

intrusive_adapter!(Timers = UnsafeRef<PendingSignal>: PendingSignal { timer_link => RBTreeAtomicLink });

impl<'key> KeyAdapter<'key> for Timers {
    type Key = u64;

    fn get_key(&self, signal: &'key PendingSignal) -> u64 {
        signal.deadline.load(Ordering::Relaxed)
    }
}

pub(crate) struct TimerQueue {
    earliest: AtomicU64,
    timers: QSpinLock<RBTree<Timers>, 2>,
}

impl TimerQueue {
    pub(crate) const fn new() -> Self {
        Self {
            earliest: AtomicU64::new(DISARMED),
            timers: QSpinLock::new(RBTree::new(Timers::NEW)),
        }
    }

    pub(crate) fn deadline(&self) -> u64 {
        self.earliest.load(Ordering::Acquire)
    }

    fn publish_first(&self, timers: &RBTree<Timers>) {
        let first = timers
            .front()
            .get()
            .map_or(DISARMED, |signal| signal.deadline.load(Ordering::Relaxed));
        self.earliest.store(first, Ordering::Release);
    }

    /// The binding lock serializes rearm and disarm. The binding retains the
    /// Port and the Signal storage until the timer is removed under this lock.
    unsafe fn arm<'a, 'ipl>(
        &self,
        context: &mut KernelContext<'_, 1>,
        signal: &Signal<'a, 'ipl>,
        owner: PublishedSignal,
        port: &Port<'a, 'ipl>,
        deadline: u64,
        direct: bool,
        authority: &mut RetainedLineage,
    ) -> Result<(), StatusCode>
    where
        'ipl: 'a,
    {
        self.timers.with(context, |timers, held| {
            let previous = self.deadline();
            if deadline < previous && held.cpu().logical_id != signal.cpu.logical_id {
                // The receiver can observe the earlier deadline as soon as
                // the external call returns it to its scheduler.
                self.earliest.store(deadline, Ordering::Release);
                if ipi::signal(signal.cpu).is_err() {
                    self.earliest.store(previous, Ordering::Release);
                    return Err(StatusCode::BUSY);
                }
            }
            let pending = &signal.pending;
            // Only this timer queue can replace the retained authority.
            let old = unsafe { &*pending.timer_authority.0.as_ptr() };
            if let Err(error) = unsafe {
                signal
                    .frames
                    .replace_timer_use(held, &pending.timer_entry, owner, old, authority)
            } {
                self.earliest.store(previous, Ordering::Release);
                return Err(error);
            }
            if direct {
                port.rearm_signal(held);
            }
            let previous = unsafe { remove_timer(timers, pending) };
            if deadline != DISARMED {
                pending
                    .timer_port
                    .store(ptr::from_ref(port).cast_mut().cast(), Ordering::Relaxed);
                pending.timer_raise.store(
                    TimerPort::<'static, 'static>::raise as usize,
                    Ordering::Relaxed,
                );
                pending.deadline.store(deadline, Ordering::Relaxed);
                pending
                    .timer_authority
                    .0
                    .set(core::mem::replace(authority, RetainedLineage::empty()));
                // Final close removes both intrusive links before freeing the page.
                timers.insert(unsafe { UnsafeRef::from_raw(pending) });
            }
            *authority = previous;
            self.publish_first(timers);
            Ok(())
        })
    }

    pub(crate) fn fire(
        &self,
        context: &mut KernelContext<'_>,
        frames: &FrameAllocator<'_>,
        now: TodTicks,
        timing: &TimingFacilities,
    ) {
        // Release the queue lock after each expiration so rearm and close can
        // make progress between simultaneous deadlines.
        while let Some(lineage) = self.timers.with(context, |timers, held| {
            let mut first = timers.front_mut();
            if first
                .get()
                .is_none_or(|signal| signal.deadline.load(Ordering::Relaxed) > now.0)
            {
                return None;
            }
            let signal = first.remove().unwrap();
            let port = signal.timer_port.swap(ptr::null_mut(), Ordering::Relaxed);
            signal.deadline.store(DISARMED, Ordering::Relaxed);
            // The last Signal handle must acquire this lock before releasing
            // the Port reference, even when the timer link is already gone.
            let address = signal.timer_raise.load(Ordering::Relaxed);
            let raise: TimerRaise = unsafe { core::mem::transmute(address) };
            unsafe { raise(port, held, &signal, timing) };
            self.publish_first(timers);
            let authority = signal.timer_authority.0.replace(RetainedLineage::empty());
            if authority.descendant_identity().is_some() {
                unsafe {
                    frames.unregister_live_uses(held, core::slice::from_ref(&signal.timer_entry))
                };
            }
            Some(authority)
        }) {
            // The scheduler and the queued Signal share this allocator.
            unsafe { frames.release_lineage(context, lineage) };
        }
    }
}

/// The timer is owned by this queue or has already been detached.
unsafe fn remove_timer(timers: &mut RBTree<Timers>, signal: &PendingSignal) -> RetainedLineage {
    if signal.timer_link.is_linked() {
        unsafe { timers.cursor_mut_from_ptr(signal) }
            .remove()
            .unwrap();
    }
    signal.deadline.store(DISARMED, Ordering::Relaxed);
    signal.timer_port.store(ptr::null_mut(), Ordering::Relaxed);
    signal.timer_raise.store(0, Ordering::Relaxed);
    signal.timer_authority.0.replace(RetainedLineage::empty())
}

type DetachCallback = fn(&KernelContext<'_>, usize);

struct Binding<'a, 'ipl> {
    port: Option<PortRef<'a, 'ipl>>,
    port_authority: [Lineage<'a, 'ipl>; 2],
    pool: Option<&'a FrameAllocator<'ipl>>,
    on_detach: Option<(DetachCallback, usize)>,
}

impl Binding<'_, '_> {
    fn check_port<const RANK: u8>(
        &self,
        context: &mut KernelContext<'_, RANK>,
    ) -> Result<(), StatusCode> {
        let port = self.port.as_ref().ok_or(StatusCode::HANDLER_UNAVAILABLE)?;
        for authority in &self.port_authority {
            authority.check_live()?;
        }
        if !port.get().can_receive(context) {
            return Err(StatusCode::PEER_CLOSED);
        }
        Ok(())
    }
}

struct Signal<'a, 'ipl> {
    incarnation: u64,
    cpu: &'static PerCpu,
    frames: &'a FrameAllocator<'ipl>,
    binding: QSpinLock<Binding<'a, 'ipl>, 1>,
    binding_entries: [LiveUse; 2],
    pending: PendingSignal,
    direct: Port<'a, 'ipl>,
}

impl<'a, 'ipl> SignalRef<'a, 'ipl> {
    pub fn allocate(
        context: &mut KernelContext<'_>,
        pool: &Pool<'a, 'ipl>,
    ) -> Result<Self, PoolError> {
        let incarnation = pool.new_incarnation(context)?;
        ObjectRef::new(
            context,
            pool,
            Signal {
                incarnation,
                frames: pool.allocator(),
                cpu: CPUS
                    .online(context.cpu().logical_id)
                    .unwrap_or_else(|| unreachable!("SIGNAL CREATED ON AN OFFLINE CPU")),
                binding: QSpinLock::new(Binding {
                    port: None,
                    port_authority: [Lineage::new(), Lineage::new()],
                    pool: None,
                    on_detach: None,
                }),
                binding_entries: [const { LiveUse::new() }; 2],
                pending: PendingSignal::new(),
                direct: Port::new(0, false, 0),
            },
        )
        .map(Self)
        .map_err(|(error, _)| error)
    }

    pub fn incarnation(&self) -> u64 {
        self.0.get().incarnation
    }

    pub fn try_clone(&self) -> Result<Self, PoolError> {
        self.0.try_clone().map(Self)
    }

    pub(super) fn published(&self) -> PublishedSignal {
        PublishedSignal(self.0.published_address())
    }

    /// The caller protects this publication against finalization.
    pub(crate) unsafe fn retain_published(signal: PublishedSignal) -> Option<Self> {
        unsafe { ObjectRef::retain_published(signal.0) }.map(Self)
    }

    pub fn bind(
        &self,
        context: &mut KernelContext<'_>,
        target: &PortRef<'a, 'ipl>,
        authority: [&Lineage<'a, 'ipl>; 2],
        badge: u64,
        timing: &TimingFacilities,
    ) -> Result<(), StatusCode> {
        let signal = self.0.get();
        let signal_lineage = authority[0].admit()?;
        let port_lineage = match authority[1].admit() {
            Ok(lineage) => lineage,
            Err(error) => {
                signal_lineage.release(context);
                return Err(error.into());
            }
        };
        let mut authority = [signal_lineage, port_lineage];
        let outcome = signal.binding.with(context, |binding, held| {
            if binding.port.is_some() {
                return Err(StatusCode::BUSY);
            }
            // Both links are embedded in this pinned Signal. The binding
            // lock orders any subsequent detach against commit or rollback.
            unsafe {
                signal.frames.register_signal_binding(
                    held,
                    &signal.binding_entries,
                    &authority,
                    PublishedSignal(self.0.published_address()),
                )?;
            }
            let timers = &signal.cpu.signal_timers;
            let result = timers.timers.with(held, |_, held| {
                if signal.pending.timer_link.is_linked() || signal.direct.has_receivers(held) {
                    return Err(StatusCode::BUSY);
                }
                let port = target.try_clone()?;
                let bits = unsafe { signal.direct.clear_signal(held, &signal.pending, u64::MAX) };
                signal.pending.badge.store(badge, Ordering::Relaxed);
                if bits != 0 {
                    unsafe { port.get().raise_signal(held, &signal.pending, bits, timing) };
                }
                binding.port = Some(port);
                core::mem::swap(&mut binding.port_authority, &mut authority);
                Ok(())
            });
            if result.is_err()
                && authority
                    .iter()
                    .any(|lineage| lineage.descendant_identity().is_some())
            {
                unsafe {
                    signal
                        .frames
                        .unregister_live_uses(held, &signal.binding_entries)
                };
            }
            result
        });
        for lineage in authority {
            lineage.release(context);
        }
        outcome
    }

    /// The parked Thread pins the Signal until its embedded wait is idle.
    pub(super) unsafe fn wait(
        &self,
        context: &mut KernelContext<'_>,
        wait: *mut Wait<'a, 'ipl>,
        deadline: Deadline,
        timing: &TimingFacilities,
    ) -> Result<Option<Delivery>, StatusCode> {
        let signal = self.0.get();
        signal.binding.with(context, |binding, held| {
            if binding.port.is_some() {
                return Err(StatusCode::BUSY);
            }
            unsafe { signal.direct.receive(held, wait, deadline, timing, Admission::Synchronous) }
                .map_err(StatusCode::from)
        })
    }

    pub(crate) fn wait_port(&self) -> &Port<'a, 'ipl> {
        &self.0.get().direct
    }

    pub fn raise(&self, context: &mut KernelContext<'_>, bits: u64, timing: &TimingFacilities) {
        if bits == 0 {
            return;
        }
        let signal = self.0.get();
        signal.binding.with(context, |binding, held| {
            let port = binding.port.as_ref().map_or(&signal.direct, ObjectRef::get);
            unsafe { port.raise_signal(held, &signal.pending, bits, timing) };
        });
    }

    pub(super) fn check_binding<const RANK: u8>(
        &self,
        context: &mut KernelContext<'_, RANK>,
    ) -> Result<(), StatusCode> {
        self.0
            .get()
            .binding
            .with(context, |binding, held| binding.check_port(held))
    }

    pub(super) fn notify_on_detach(
        &self,
        context: &mut KernelContext<'_>,
        callback: DetachCallback,
        argument: usize,
    ) -> Result<(), StatusCode> {
        self.0.get().binding.with(context, |binding, held| {
            binding.check_port(held)?;
            if binding.on_detach.is_some() {
                return Err(StatusCode::BUSY);
            }
            binding.on_detach = Some((callback, argument));
            Ok(())
        })
    }

    pub(super) fn raise_bound<const RANK: u8>(
        &self,
        context: &mut KernelContext<'_, RANK>,
        bits: u64,
        timing: &TimingFacilities,
    ) {
        let signal = self.0.get();
        signal.binding.with(context, |binding, held| {
            if let Some(port) = &binding.port
                && binding.port_authority.iter().all(|authority| authority.check_live().is_ok())
            {
                unsafe { port.get().raise_signal(held, &signal.pending, bits, timing) };
            }
        });
    }

    pub fn clear(&self, context: &mut KernelContext<'_>, mask: u64) -> u64 {
        let signal = self.0.get();
        signal.binding.with(context, |binding, held| {
            let port = binding.port.as_ref().map_or(&signal.direct, ObjectRef::get);
            unsafe { port.clear_signal(held, &signal.pending, mask) }
        })
    }

    pub fn arm(
        &self,
        context: &mut KernelContext<'_>,
        ns: u64,
        lineage: &Lineage<'a, 'ipl>,
        timing: &TimingFacilities,
    ) -> Result<(), StatusCode> {
        let deadline = if ns == u64::MAX {
            DISARMED
        } else {
            TodTicks::from_ns_ceil(ns)
                .filter(|ticks| ticks.0 <= i64::MAX as u64)
                .ok_or(StatusCode::INVALID_ARGUMENT)?
                .0
        };
        let signal = self.0.get();
        if !lineage.belongs_to(signal.frames) {
            return Err(PoolError::InvalidParent.into());
        }
        let mut authority = if deadline == DISARMED {
            RetainedLineage::empty()
        } else {
            lineage.admit()?.into_retained()
        };
        let mut removed = RetainedLineage::empty();
        let result = signal.binding.with(context, |binding, held| {
            let direct = binding.port.is_none();
            let port = binding.port.as_ref().map_or(&signal.direct, ObjectRef::get);
            let expired = if deadline == DISARMED {
                false
            } else if deadline == 0 {
                true
            } else {
                MONOTONIC_CLOCK
                    .elapsed_ticks(timing)
                    .map_err(|_| StatusCode::INTERNAL_FAILURE)?
                    .0
                    >= deadline
            };
            if expired {
                let timers = &signal.cpu.signal_timers;
                // Replace the prior arm before publishing this expiration.
                timers.timers.with(held, |tree, held| {
                    if direct {
                        port.rearm_signal(held);
                    }
                    removed = signal.cancel_timer(held, tree);
                    unsafe { port.raise_signal(held, &signal.pending, SIGNAL_TIMER_BIT, timing) };
                });
                return Ok(());
            }
            unsafe {
                signal.cpu.signal_timers.arm(
                    held,
                    signal,
                    PublishedSignal(self.0.published_address()),
                    port,
                    deadline,
                    direct,
                    &mut authority,
                )
            }
        });
        // Neither reference remains in an intrusive queue.
        unsafe { signal.frames.release_lineage(context, removed) };
        unsafe { signal.frames.release_lineage(context, authority) };
        result
    }

    pub fn set_pool_source(
        &self,
        context: &mut KernelContext<'_>,
        source: Option<(&Pool<'a, 'ipl>, [&Lineage<'a, 'ipl>; 2])>,
        threshold: u64,
    ) -> Result<(), StatusCode> {
        let signal = self.0.get();
        let mut authority = match source {
            Some((_, [signal, pool])) => {
                let signal = signal.admit()?;
                let pool = match pool.admit() {
                    Ok(pool) => pool,
                    Err(error) => {
                        signal.release(context);
                        return Err(error.into());
                    }
                };
                [signal, pool]
            }
            None => [Lineage::new(), Lineage::new()],
        };
        let result = signal.binding.with(context, |binding, held| {
            let pending = &signal.pending;
            let Some((pool, _)) = source else {
                if let Some(allocator) = binding.pool.take() {
                    unsafe { allocator.detach_threshold(held, pending) };
                }
                return Ok(());
            };
            let port = binding.port.as_ref().ok_or(StatusCode::NOT_QUIESCENT)?;
            if !ptr::eq(signal.frames, pool.allocator()) {
                return Err(StatusCode::INVALID_ARGUMENT);
            }
            unsafe {
                pool.attach_threshold(
                    held,
                    pending,
                    threshold,
                    port.get(),
                    &mut authority,
                    PublishedSignal(self.0.published_address()),
                )
            }?;
            binding.pool = Some(pool.allocator());
            Ok(())
        });
        for lineage in authority {
            lineage.release(context);
        }
        result
    }

    pub fn close(self, context: &mut KernelContext<'_>) {
        self.0.release_in_place(context, |signal, context| {
            signal.detach(context, |_| true);
        });
    }

    pub(crate) fn revoke_use(
        &self,
        context: &mut KernelContext<'_>,
        kind: SignalUseKind,
        descendant: core::num::NonZeroU64,
    ) -> bool {
        let signal = self.0.get();
        match kind {
            SignalUseKind::PortBinding => signal.detach(context, |binding| {
                binding
                    .port_authority
                    .iter()
                    .any(|authority| authority.descendant_identity() == Some(descendant))
            }),
            SignalUseKind::PoolThreshold => signal.binding.with(context, |binding, held| {
                let Some(allocator) = binding.pool else {
                    return false;
                };
                if unsafe { allocator.revoke_threshold(held, &signal.pending, descendant) } {
                    binding.pool = None;
                    true
                } else {
                    false
                }
            }),
            SignalUseKind::Timer => {
                let removed = signal.binding.with(context, |_, held| {
                    signal.cpu.signal_timers.timers.with(held, |tree, held| {
                        // The queue lock pins the current authority.
                        let authority = unsafe { &*signal.pending.timer_authority.0.as_ptr() };
                        (authority.descendant_identity() == Some(descendant))
                            .then(|| signal.cancel_timer(held, tree))
                    })
                });
                if let Some(authority) = removed {
                    unsafe { signal.frames.release_lineage(context, authority) };
                    true
                } else {
                    false
                }
            }
        }
    }
}

impl<'a, 'ipl> Signal<'a, 'ipl> {
    fn cancel_timer(
        &self,
        context: &mut KernelContext<'_, 2>,
        tree: &mut RBTree<Timers>,
    ) -> RetainedLineage {
        let authority = unsafe { remove_timer(tree, &self.pending) };
        if authority.descendant_identity().is_some() {
            unsafe {
                self.frames
                    .unregister_live_uses(context, core::slice::from_ref(&self.pending.timer_entry))
            };
        }
        self.cpu.signal_timers.publish_first(tree);
        authority
    }

    fn detach(
        &self,
        context: &mut KernelContext<'_>,
        matches: impl FnOnce(&Binding<'a, 'ipl>) -> bool,
    ) -> bool {
        let result = self.binding.with(context, |binding, held| {
            if !matches(binding) {
                return None;
            }
            if binding
                .port_authority
                .iter()
                .any(|lineage| lineage.descendant_identity().is_some())
            {
                unsafe {
                    self.frames
                        .unregister_live_uses(held, &self.binding_entries)
                };
            }
            if let Some(allocator) = binding.pool.take() {
                unsafe { allocator.detach_threshold(held, &self.pending) };
            }
            let timers = &self.cpu.signal_timers;
            let timer = timers
                .timers
                .with(held, |tree, held| self.cancel_timer(held, tree));
            let port = binding.port.as_ref().map_or(&self.direct, ObjectRef::get);
            unsafe { port.clear_signal(held, &self.pending, u64::MAX) };
            Some((
                binding.port.take(),
                core::mem::replace(
                    &mut binding.port_authority,
                    [Lineage::new(), Lineage::new()],
                ),
                timer,
                binding.on_detach.take(),
            ))
        });
        let Some((port, authority, timer, notification)) = result else {
            return false;
        };
        if let Some((callback, argument)) = notification {
            callback(context, argument);
        }
        if let Some(port) = port {
            port.release(context, |_, _| {});
        }
        for lineage in authority {
            lineage.release(context);
        }
        // The timer releases its reference only after queue removal.
        unsafe { self.frames.release_lineage(context, timer) };
        true
    }
}
