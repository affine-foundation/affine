// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

use super::dat;
use crate::{
    hal::zarch::cpu::{interrupt, inventory::CPUS, irq, percpu::PerCpu, sigp, spin},
    mm::{dat::Dat, frames::FrameAllocator},
    sync::{KernelContext, QSpinLock},
    sys::logging::log,
};
use core::{
    num::NonZeroU16,
    ptr,
    sync::atomic::{AtomicBool, AtomicPtr, AtomicU16, AtomicUsize, Ordering},
};

const ITERATIONS: usize = 1_000;
const APS_PER_BATCH: usize = 7;
static LAST_STARTED: AtomicUsize = AtomicUsize::new(0);
static LINK_PREDECESSOR: AtomicU16 = AtomicU16::new(0);
static LINK_ALLOWED: AtomicBool = AtomicBool::new(false);
static DONE: AtomicUsize = AtomicUsize::new(0);
static INSIDE: AtomicBool = AtomicBool::new(false);
static WORKLOAD: AtomicPtr<()> = AtomicPtr::new(ptr::null_mut());
static OUTER: QSpinLock<usize, 1> = QSpinLock::new(0);
static INNER: QSpinLock<usize, 2> = QSpinLock::new(0);

struct Workload<'a, 'ipl> {
    frames: &'a FrameAllocator<'ipl>,
    dat: &'a Dat,
}

pub fn run(context: &mut KernelContext<'_>, frames: &FrameAllocator<'_>, dat: &Dat) {
    let cpus = CPUS.online_cpus().count();
    assert_eq!(cpus, CPUS.count());
    assert!(cpus >= 4);
    assert!(irq::external_enabled());
    let initial = frames.root_usage(context);
    let workload = Workload { frames, dat };
    WORKLOAD.store(
        ptr::from_ref(&workload).cast_mut().cast(),
        Ordering::Release,
    );
    let mut peers = CPUS
        .online_cpus()
        .filter(|cpu| cpu.logical_id != CPUS.bsp_id());
    let mut started = OUTER.with(context, |_, held| {
        assert!(!irq::external_enabled());
        let started = start_batch(&mut peers);
        // Retain ownership until contenders have exercised both slow paths.
        while !OUTER.pending_and_queued() || LINK_PREDECESSOR.load(Ordering::Acquire) == 0 {
            spin::yield_slice(held.cpu());
        }
        started
    });
    assert!(irq::external_enabled());
    let predecessor = LINK_PREDECESSOR.load(Ordering::Acquire) - 1;
    // The predecessor must claim the lock while its successor's link is still
    // absent. Allow the successor to link only after observing that word.
    while OUTER.owner() != Some(predecessor) {
        spin::yield_slice(context.cpu());
    }
    LINK_ALLOWED.store(true, Ordering::Release);
    irq::with_disabled(|| {
        OUTER.with(context, |_, _| assert!(!irq::external_enabled()));
        assert!(!irq::external_enabled());
    });
    assert!(irq::external_enabled());
    contend(context);
    dat::stress_remap(context, frames, dat);
    loop {
        while DONE.load(Ordering::Acquire) != started {
            spin::yield_slice(context.cpu());
        }
        let newly_started = start_batch(&mut peers);
        if newly_started == 0 {
            break;
        }
        started += newly_started;
    }
    assert_eq!(started, cpus - 1);
    WORKLOAD.store(ptr::null_mut(), Ordering::Relaxed);
    assert_eq!(frames.root_usage(context), initial);
    OUTER.with(context, |outer, held| {
        assert_eq!(*outer, cpus * ITERATIONS);
        INNER.with(held, |inner, _| assert_eq!(*inner, *outer));
    });
    log!(
        AFNSYTS004I,
        cpus as u16,
        cpus as u32 * ITERATIONS as u32,
        cpus as u32 * dat::REMAP_ITERATIONS
    );
}

pub fn secondary(context: &mut KernelContext<'_>) {
    let cpu = usize::from(context.cpu().logical_id.get());
    interrupt::wait_for_ipl_test(|| cpu < LAST_STARTED.load(Ordering::Acquire));
    {
        let workload = WORKLOAD.load(Ordering::Acquire).cast::<Workload<'_, '_>>();
        // The BSP retains this record and both borrows until every AP finishes.
        let workload = unsafe { workload.as_ref() }.unwrap();
        contend(context);
        dat::stress_remap(context, workload.frames, workload.dat);
    }
    DONE.fetch_add(1, Ordering::AcqRel);
}

fn start_batch<'a>(peers: &mut impl Iterator<Item = &'a PerCpu>) -> usize {
    let mut started = 0;
    for cpu in peers.take(APS_PER_BATCH) {
        LAST_STARTED.store(usize::from(cpu.logical_id.get()) + 1, Ordering::Release);
        // An external call wakes a parked AP. The AP only starts work once
        // the matching logical ID is published in LAST_STARTED.
        let attempts = NonZeroU16::new(256).unwrap();
        unsafe { sigp::issue_bounded(cpu.address, sigp::Order::ExternalCall, attempts) }.unwrap();
        started += 1;
    }
    started
}

pub fn before_qspinlock_link(predecessor: u16) {
    if LINK_PREDECESSOR
        .compare_exchange(0, predecessor + 1, Ordering::Release, Ordering::Relaxed)
        .is_ok()
    {
        while !LINK_ALLOWED.load(Ordering::Acquire) {
            let cpu = crate::hal::zarch::cpu::percpu::current().unwrap();
            spin::yield_slice(cpu);
        }
    }
}

fn contend(context: &mut KernelContext<'_>) {
    for _ in 0..ITERATIONS {
        OUTER.with(context, |outer, held| {
            assert!(!INSIDE.swap(true, Ordering::Relaxed));
            *outer += 1;
            INNER.with(held, |inner, _| {
                assert!(!irq::external_enabled());
                *inner += 1;
                assert_eq!(*inner, *outer);
            });
            assert!(INSIDE.swap(false, Ordering::Relaxed));
        });
        assert!(irq::external_enabled());
    }
}
