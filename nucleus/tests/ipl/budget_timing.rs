// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

use crate::{
    hal::zarch::cpu::{
        clock::timer::TimerInterrupt,
        interrupt,
        inventory::{CPUS, LogicalCpuId},
        sigp, spin,
    },
    mm::dat::SpaceRef,
    sync::KernelContext,
    sys::logging::log,
};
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
}

impl Phase {
    const COUNT: usize = Self::RevocationStep as usize + 1;
}

#[derive(Clone, Copy)]
#[repr(u8)]
pub(super) enum Workload {
    PortRevocation,
    RangeUnmap,
    ContendedRangeUnmap,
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
static SAMPLES: [Samples; Phase::COUNT] = [const {
    Samples {
        count: AtomicU64::new(0),
        total: AtomicU64::new(0),
        maximum: AtomicU64::new(0),
    }
}; Phase::COUNT];

struct EditRequest<'request, 'a, 'ipl> {
    space: &'request SpaceRef<'a, 'ipl>,
    acquired: AtomicBool,
    finished: AtomicBool,
    done: AtomicBool,
}

static EDIT_REQUEST: AtomicPtr<()> = AtomicPtr::new(ptr::null_mut());

pub(super) fn with_contended_edit<T>(
    context: &mut KernelContext<'_>,
    space: &SpaceRef<'_, '_>,
    run: impl FnOnce(&mut KernelContext<'_>) -> T,
) -> T {
    let peer = CPUS
        .online_cpus()
        .find(|cpu| cpu.logical_id != CPUS.bsp_id())
        .unwrap();
    let request = EditRequest {
        space,
        acquired: AtomicBool::new(false),
        finished: AtomicBool::new(false),
        done: AtomicBool::new(false),
    };
    EDIT_REQUEST.store(ptr::from_ref(&request).cast_mut().cast(), Release);
    let attempts = NonZeroU16::new(256).unwrap();
    unsafe { sigp::issue_bounded(peer.address, sigp::Order::ExternalCall, attempts) }.unwrap();
    while !request.acquired.load(Acquire) {
        spin::yield_slice(context.cpu());
    }
    let result = run(context);
    request.finished.store(true, Release);
    while !request.done.load(Acquire) {
        spin::yield_slice(context.cpu());
    }
    EDIT_REQUEST.store(ptr::null_mut(), Relaxed);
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
    interrupt::wait_for_ipl_test(|| !EDIT_REQUEST.load(Acquire).is_null());
    let request = EDIT_REQUEST.load(Acquire).cast::<EditRequest<'_, '_, '_>>();
    // The BSP keeps the request and Space borrow alive until acquiring done.
    let request = unsafe { request.as_ref() }.unwrap();
    request.space.hold_edit_until_contended(
        context,
        || request.acquired.store(true, Release),
        || request.finished.load(Acquire),
    );
    request.done.store(true, Release);
}

pub(super) fn measure<T>(
    cpu: LogicalCpuId,
    workload: Workload,
    phases: &[Phase],
    run: impl FnOnce() -> T,
) -> T {
    assert_eq!(CPU.load(Relaxed), u16::MAX);
    for samples in &SAMPLES {
        samples.count.store(0, Relaxed);
        samples.total.store(0, Relaxed);
        samples.maximum.store(0, Relaxed);
    }
    CPU.store(cpu.get(), Relaxed);
    let result = run();
    CPU.store(u16::MAX, Relaxed);
    if matches!(workload, Workload::ContendedRangeUnmap) {
        assert!(SAMPLES[Phase::LockWait as usize].count.load(Relaxed) > 0);
    }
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
