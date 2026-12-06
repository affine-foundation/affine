// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

use crate::{
    hal::zarch::cpu::{
        clock::timer::TimerInterrupt,
        facility::Facility,
        interrupt,
        inventory::{CPUS, LogicalCpuId},
        sigp, spin,
        uaccess::{self, AccessFault, Direction},
    },
    mm::dat::SpaceRef,
    sync::KernelContext,
    sys::logging::log,
};
use affine_uf::address::VirtAddr;
use core::{
    num::NonZeroU16,
    ptr,
    sync::atomic::{
        AtomicBool, AtomicPtr, AtomicU16, AtomicU64,
        Ordering::{Acquire, Relaxed, Release},
    },
};

#[derive(Clone, Copy)]
#[repr(u8)]
pub(crate) enum Phase {
    LeafInvalidation,
    MappingRelease,
    TableScan,
    TableReclaim,
    LockWait,
    RevocationStep,
    SubtreeInvalidation,
}

impl Phase {
    const COUNT: usize = Self::SubtreeInvalidation as usize + 1;
}

#[derive(Clone, Copy)]
#[repr(u8)]
pub(super) enum Workload {
    PortRevocation,
    RangeUnmap,
    ContendedRangeUnmap,
    TemporaryCopyRangeUnmap,
    ReturnedDispatchRangeUnmap,
    ActivePeerRangeUnmap,
}

#[derive(Clone, Copy)]
pub(super) enum PeerUse {
    Dispatch,
    TemporaryCopy,
    ReturnedDispatch,
    ActiveDispatch,
}

impl PeerUse {
    pub(super) const CASES: [Self; 4] = [
        Self::Dispatch,
        Self::TemporaryCopy,
        Self::ReturnedDispatch,
        Self::ActiveDispatch,
    ];
}

struct Samples {
    count: AtomicU64,
    total: AtomicU64,
    maximum: AtomicU64,
}

// Only the boot CPU collects samples, including during SMP tests. An idle
// collector uses a logical ID outside the kernel's supported CPU range.
static CPU: AtomicU16 = AtomicU16::new(u16::MAX);
static IN_CONTINUATION: AtomicBool = AtomicBool::new(false);
static INVALIDATED_PAGES: AtomicU64 = AtomicU64::new(0);
static SAMPLES: [Samples; Phase::COUNT] = [const {
    Samples {
        count: AtomicU64::new(0),
        total: AtomicU64::new(0),
        maximum: AtomicU64::new(0),
    }
}; Phase::COUNT];

struct EditRequest<'request, 'a, 'ipl> {
    space: &'request SpaceRef<'a, 'ipl>,
    removed: &'request [VirtAddr],
    retained: VirtAddr,
    use_kind: PeerUse,
    acquired: AtomicBool,
    gate: EditGate,
    finished: AtomicBool,
    done: AtomicBool,
}

pub(super) struct EditGate {
    release: AtomicBool,
    released: AtomicBool,
}

impl EditGate {
    pub(super) fn release(&self, context: &KernelContext<'_>) {
        self.release.store(true, Release);
        while !self.released.load(Acquire) {
            spin::yield_slice(context.cpu());
        }
    }
}

static EDIT_REQUEST: AtomicPtr<()> = AtomicPtr::new(ptr::null_mut());

pub(super) fn with_peer_edit<T>(
    context: &mut KernelContext<'_>,
    space: &SpaceRef<'_, '_>,
    removed: &[VirtAddr],
    retained: VirtAddr,
    use_kind: PeerUse,
    run: impl FnOnce(&mut KernelContext<'_>, Option<&EditGate>) -> T,
) -> T {
    let peer = CPUS
        .online_cpus()
        .find(|cpu| cpu.logical_id != CPUS.bsp_id())
        .unwrap();
    let request = EditRequest {
        space,
        removed,
        retained,
        use_kind,
        acquired: AtomicBool::new(false),
        gate: EditGate {
            release: AtomicBool::new(false),
            released: AtomicBool::new(false),
        },
        finished: AtomicBool::new(false),
        done: AtomicBool::new(false),
    };
    EDIT_REQUEST.store(ptr::from_ref(&request).cast_mut().cast(), Release);
    let attempts = NonZeroU16::new(256).unwrap();
    unsafe { sigp::issue_bounded(peer.address, sigp::Order::ExternalCall, attempts) }.unwrap();
    while !request.acquired.load(Acquire) {
        spin::yield_slice(context.cpu());
    }
    let gate = (!matches!(use_kind, PeerUse::ActiveDispatch)).then_some(&request.gate);
    let result = run(context, gate);
    request.finished.store(true, Release);
    while !request.done.load(Acquire) {
        spin::yield_slice(context.cpu());
    }
    result
}

pub(super) fn secondary(context: &mut KernelContext<'_>) {
    let peer = CPUS
        .online_cpus()
        .find(|cpu| cpu.logical_id != CPUS.bsp_id())
        .unwrap();
    if context.cpu().logical_id != peer.logical_id {
        return;
    }
    for _ in PeerUse::CASES {
        interrupt::wait_for_ipl_test(|| !EDIT_REQUEST.load(Acquire).is_null());
        let request = EDIT_REQUEST.load(Acquire).cast::<EditRequest<'_, '_, '_>>();
        // The BSP keeps the request and Space borrow alive until done.
        let request = unsafe { request.as_ref() }.unwrap();
        if matches!(request.use_kind, PeerUse::ActiveDispatch) {
            check_active_peer(context, request);
        } else {
            check_peer_copy(context, request);
        }
        EDIT_REQUEST.store(ptr::null_mut(), Release);
        request.done.store(true, Release);
    }
}

fn check_active_peer(context: &mut KernelContext<'_>, request: &EditRequest<'_, '_, '_>) {
    let space = request.space.get();
    let mut byte = 0;
    space
        .with_dispatch_primary(context, None, || {
            let mut read = |address| copy_primary(&mut byte, address);
            for &address in request.removed {
                read(address).unwrap();
            }
            read(request.retained).unwrap();
            request.acquired.store(true, Release);
            let mut remaining = request.removed;
            while !request.finished.load(Acquire) {
                if let Some((&address, tail)) = remaining.split_first() {
                    match read(address) {
                        Ok(()) => {}
                        Err(AccessFault::Translation) => remaining = tail,
                        Err(error) => panic!("UNEXPECTED PEER COPY FAULT: {error:?}"),
                    }
                }
                read(request.retained).unwrap();
            }
            // Check the same CR1 attachment after every invalidation
            // completes, before the return path can purge its TLB.
            for &address in request.removed {
                assert_eq!(read(address), Err(AccessFault::Translation));
            }
            read(request.retained).unwrap();
        })
        .unwrap();
}

fn copy_primary(byte: &mut u8, address: VirtAddr) -> Result<(), AccessFault> {
    // The dispatch attachment installs CR1. The destination is home-space
    // supervisor storage and MVCOS reports an invalidated source as a fault.
    unsafe {
        uaccess::copy(
            Direction::FromUser,
            core::ptr::from_mut(byte).addr() as u64,
            address.get(),
            1,
        )
    }
}

fn check_peer_copy(context: &mut KernelContext<'_>, request: &EditRequest<'_, '_, '_>) {
    let mut byte = 0;
    let space = request.space.get();
    let cpu = context.cpu().logical_id;
    let dispatch = matches!(request.use_kind, PeerUse::Dispatch);
    let retain_history = dispatch || !context.cpu().facilities.has(Facility::LocalTlbClearing);
    assert!(!space.has_cpu_history(cpu));
    let addresses = request.removed.iter().copied().chain([request.retained]);
    if matches!(request.use_kind, PeerUse::ReturnedDispatch) {
        space
            .with_dispatch_primary(context, None, || {
                assert!(space.has_cpu_history(cpu));
                for address in addresses {
                    copy_primary(&mut byte, address).unwrap();
                }
            })
            .unwrap();
    } else {
        if dispatch {
            space.record_execution(context).unwrap();
        }
        for address in addresses {
            space
                .copy_from_user(context, core::slice::from_mut(&mut byte), address)
                .unwrap();
        }
    }
    assert_eq!(space.has_cpu_history(cpu), retain_history);
    request.space.hold_test_edit(
        context,
        || request.acquired.store(true, Release),
        || request.gate.release.load(Acquire),
    );
    request.gate.released.store(true, Release);
    while !request.finished.load(Acquire) {
        spin::yield_slice(context.cpu());
    }
    for &address in request.removed {
        assert!(
            space
                .copy_from_user(context, core::slice::from_mut(&mut byte), address)
                .is_err()
        );
        assert_eq!(space.has_cpu_history(cpu), retain_history);
    }
    space
        .copy_from_user(context, core::slice::from_mut(&mut byte), request.retained)
        .unwrap();
}

pub(super) fn measure<T>(
    cpu: LogicalCpuId,
    workload: Workload,
    phases: &[Phase],
    run: impl FnOnce() -> T,
) -> T {
    assert_eq!(CPU.load(Relaxed), u16::MAX);
    INVALIDATED_PAGES.store(0, Relaxed);
    for samples in &SAMPLES {
        samples.count.store(0, Relaxed);
        samples.total.store(0, Relaxed);
        samples.maximum.store(0, Relaxed);
    }
    CPU.store(cpu.get(), Relaxed);
    let result = run();
    CPU.store(u16::MAX, Relaxed);
    for &phase in phases {
        let samples = &SAMPLES[phase as usize];
        log!(
            AFNSYTS014I,
            u16::from_be_bytes([workload as u8, phase as u8]),
            samples.count.load(Relaxed),
            samples.total.load(Relaxed),
            samples.maximum.load(Relaxed)
        );
    }
    result
}

pub(super) fn invalidation_counts() -> (u64, u64) {
    let count = |phase: Phase| SAMPLES[phase as usize].count.load(Relaxed);
    (
        count(Phase::LeafInvalidation),
        count(Phase::SubtreeInvalidation),
    )
}

pub(crate) fn record_leaf_invalidation(cpu: LogicalCpuId, pages: usize) {
    if CPU.load(Relaxed) == cpu.get() && IN_CONTINUATION.load(Relaxed) {
        INVALIDATED_PAGES.fetch_add(pages as u64, Relaxed);
    }
}

pub(super) fn invalidated_pages() -> u64 {
    INVALIDATED_PAGES.load(Relaxed)
}

pub(crate) struct Probe {
    start: Option<i64>,
    phase: Phase,
}

pub(crate) struct Continuation(bool);

impl Continuation {
    pub(crate) fn enter(cpu: LogicalCpuId) -> Self {
        let collect = CPU.load(Relaxed) == cpu.get();
        if collect {
            IN_CONTINUATION.store(true, Relaxed);
        }
        Self(collect)
    }
}

impl Drop for Continuation {
    fn drop(&mut self) {
        if self.0 {
            IN_CONTINUATION.store(false, Relaxed);
        }
    }
}

impl Probe {
    #[inline]
    pub(crate) fn start(cpu: LogicalCpuId, phase: Phase) -> Self {
        let start = (CPU.load(Relaxed) == cpu.get() && IN_CONTINUATION.load(Relaxed))
            .then(TimerInterrupt::store_cpu_timer);
        Self { start, phase }
    }
}

impl Drop for Probe {
    #[inline]
    fn drop(&mut self) {
        if let Some(start) = self.start {
            let elapsed = start.wrapping_sub(TimerInterrupt::store_cpu_timer()).max(0) as u64;
            let samples = &SAMPLES[self.phase as usize];
            // A single CPU writes, including for probes nested in other phases.
            samples
                .count
                .store(samples.count.load(Relaxed) + 1, Relaxed);
            samples
                .total
                .store(samples.total.load(Relaxed) + elapsed, Relaxed);
            samples
                .maximum
                .store(samples.maximum.load(Relaxed).max(elapsed), Relaxed);
        }
    }
}
