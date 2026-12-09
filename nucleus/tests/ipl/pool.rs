// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

use crate::{
    hal::zarch::cpu::{clock::TimingFacilities, interrupt, inventory::CPUS, sigp, spin},
    mm::{
        boot::PAGE_SIZE,
        dat::{Dat, DatError, Granule, PRIVATE_PAGE_TABLE_CHARGE, Permissions, Root},
        frames::{FrameAllocator, POOL_REAP_BATCH},
        lineage::Lineage,
        pool::{Pool, PoolError, PoolUsage},
    },
    sync::KernelContext,
    sys::{port::Port, signal::SignalRef},
};
use affine_uf::{address::VirtAddr, status::StatusCode};
use core::{
    num::NonZeroU16,
    ptr,
    sync::atomic::{AtomicBool, AtomicPtr, AtomicU8, Ordering},
};

const TABLE_BYTES: u64 = 4 * PAGE_SIZE;
const SPACE_CREATED: u8 = 1;
const POOL_CLOSED: u8 = 2;
static POOL: AtomicPtr<()> = AtomicPtr::new(ptr::null_mut());
static DAT: AtomicPtr<Dat> = AtomicPtr::new(ptr::null_mut());
static RACE_RESULT: AtomicU8 = AtomicU8::new(0);
static MERGE_CHECKED: AtomicBool = AtomicBool::new(false);
static DONE: AtomicBool = AtomicBool::new(false);

pub fn run(context: &mut KernelContext<'_>, frames: &FrameAllocator<'_>, dat: &Dat) {
    let root = frames.root_pool();
    let initial = root.usage(context).unwrap();
    assert!(matches!(
        root.split(context, u64::MAX),
        Err(PoolError::OutOfPool)
    ));
    assert_eq!(root.usage(context).unwrap(), initial);

    let child = root.split(context, 2 * TABLE_BYTES).unwrap();
    let duplicate = child.duplicate(context).unwrap();
    let grandchild = child.split(context, PAGE_SIZE).unwrap();
    assert_eq!(
        root.merge(context, &grandchild),
        Err(PoolError::InvalidParent)
    );
    assert_eq!(root.merge(context, &child), Err(PoolError::Busy));
    assert_eq!(
        root.usage(context).unwrap(),
        PoolUsage {
            charged_bytes: initial.charged_bytes + PAGE_SIZE,
            delegated_bytes: initial.delegated_bytes + 2 * TABLE_BYTES,
            ..initial
        }
    );
    child.close(context);
    child_quota_follows_references(context, &root, duplicate, grandchild, initial);

    // POOL-1, POOL-2. A partial 5-level branch must roll back every charge.
    let child = root.split(context, 2 * TABLE_BYTES).unwrap();
    let mut space = dat.new_space(&child, context, Root::RegionFirst).unwrap();
    let original = child.usage(context).unwrap();
    assert_eq!(original.charged_bytes, TABLE_BYTES);
    let backing = dat.allocate(frames, context, Granule::Page).unwrap();
    let address = VirtAddr::new(0x20_0801_8040_5000);
    let err = space.map(context, address, backing, Permissions::ReadExecute);
    let Err((DatError::Allocation(PoolError::OutOfPool), backing)) = err else {
        panic!("DAT FAILED TO REJECT UNFUNDED MAPPING");
    };
    assert!(space.translate(address).is_none());
    assert_eq!(child.usage(context).unwrap(), original);
    backing.release(context);
    assert_eq!(root.merge(context, &child), Err(PoolError::Busy));
    child.close(context);
    assert!(root.usage(context).unwrap().delegated_bytes > initial.delegated_bytes);
    space.destroy(context);
    assert_eq!(root.usage(context).unwrap(), initial);

    let child = root
        .split(context, TABLE_BYTES + PRIVATE_PAGE_TABLE_CHARGE)
        .unwrap();
    let mut space = dat.new_space(&child, context, Root::Segment).unwrap();
    let backing = dat.allocate(frames, context, Granule::Page).unwrap();
    let address = VirtAddr::new(0x4000);
    space
        .map(context, address, backing, Permissions::ReadExecute)
        .map_err(|(error, _)| error)
        .unwrap();
    let full = child.usage(context).unwrap();
    assert_eq!(full.charged_bytes, full.total_bytes);
    let backing = space.unmap(context, address).unwrap().unwrap();
    assert_eq!(child.usage(context).unwrap().charged_bytes, TABLE_BYTES);
    backing.release(context);
    space.destroy(context);
    assert_eq!(child.usage(context).unwrap().charged_bytes, 0);
    root.merge(context, &child).unwrap();
    assert!(matches!(
        dat.new_space(&child, context, Root::Segment),
        Err(DatError::Allocation(PoolError::Closed))
    ));
    child.close(context);
    assert_eq!(root.usage(context).unwrap(), initial);

    // The closing child and its charge remain pinned by its live descendant.
    let child = root.split(context, 2 * TABLE_BYTES).unwrap();
    let grandchild = child.split(context, PAGE_SIZE).unwrap();
    child.close(context);
    assert!(root.usage(context).unwrap().delegated_bytes > initial.delegated_bytes);
    grandchild.close(context);
    assert_eq!(root.usage(context).unwrap(), initial);

    check_teardown_order(context, dat, &root, initial);

    let child = root.split(context, TABLE_BYTES).unwrap();
    race_merge(context, dat, &root, &child);
    assert_eq!(child.usage(context), Err(PoolError::Closed));
    assert_eq!(root.merge(context, &child), Err(PoolError::Closed));
    assert_eq!(
        root.usage(context).unwrap(),
        PoolUsage {
            charged_bytes: initial.charged_bytes + PAGE_SIZE,
            ..initial
        }
    );
    child.close(context);
    assert_eq!(root.usage(context).unwrap(), initial);

    check_deep_teardown(context, frames, &root);
    check_threshold_teardown(context, frames, &root);
}

fn check_threshold_teardown<'a, 'ipl>(
    context: &mut KernelContext<'_>,
    frames: &'a FrameAllocator<'ipl>,
    root: &Pool<'a, 'ipl>,
) {
    let before = root.usage(context).unwrap();
    let child = root.split(context, PAGE_SIZE).unwrap();
    let port = Port::allocate(context, root, true, 0).unwrap();
    let timing = TimingFacilities::detect(&context.cpu().facilities);
    let authority = Lineage::new();
    let rights = [&authority; 2];
    let mut signals = heapless::Vec::<_, { POOL_REAP_BATCH + 1 }>::new();
    for threshold in 0..=POOL_REAP_BATCH {
        let signal = SignalRef::allocate(context, root).unwrap();
        signal.bind(context, &port, rights, 0, &timing).unwrap();
        signal
            .set_pool_source(context, Some((&child, rights)), threshold as u64)
            .unwrap();
        assert!(signals.push(signal).is_ok());
    }
    child.close(context);
    let last = signals.last().unwrap();
    assert_eq!(
        last.set_pool_source(context, Some((root, rights)), 0),
        Err(StatusCode::BUSY),
    );
    assert_eq!(
        root.usage(context).unwrap().delegated_bytes,
        before.delegated_bytes + PAGE_SIZE
    );
    assert!(!frames.reclaim_pool_batch(context));
    last.set_pool_source(context, Some((root, rights)), 0)
        .unwrap();
    for signal in signals {
        signal.close(context);
    }
    port.release(context, |_, _| {});
    assert_eq!(root.usage(context).unwrap(), before);
}

fn check_deep_teardown(
    context: &mut KernelContext<'_>,
    frames: &FrameAllocator<'_>,
    root: &Pool<'_, '_>,
) {
    let before = root.usage(context).unwrap();
    let depth = (2 * POOL_REAP_BATCH + 2) as u64;
    let delegated = depth * PAGE_SIZE;
    let mut pool = root.split(context, delegated).unwrap();
    for remaining in (1..depth).rev() {
        let child = pool.split(context, remaining * PAGE_SIZE).unwrap();
        pool.close(context);
        pool = child;
    }
    pool.close(context);
    let pending = PoolUsage {
        charged_bytes: before.charged_bytes + PAGE_SIZE,
        delegated_bytes: before.delegated_bytes + delegated,
        ..before
    };
    assert_eq!(root.usage(context).unwrap(), pending);
    assert!(frames.reclaim_pool_batch(context));
    assert_eq!(root.usage(context).unwrap(), pending);
    assert!(!frames.reclaim_pool_batch(context));
    assert_eq!(root.usage(context).unwrap(), before);
}

// POOL-6. The child exists while the model has any live reference, a Space
// charge, or a descendant. Exercise every order in which those can drain.
fn check_teardown_order<'ipl>(
    context: &mut KernelContext<'_>,
    dat: &Dat,
    root: &Pool<'_, 'ipl>,
    initial: PoolUsage,
) {
    const CHILD_QUOTA: u64 = TABLE_BYTES + 2 * PAGE_SIZE;
    const FIRST_HANDLE: usize = 0;
    const SECOND_HANDLE: usize = 1;
    const SPACE: usize = 2;
    const DESCENDANT: usize = 3;

    for first in 0..4 {
        for second in (0..4).filter(|&event| event != first) {
            for third in (0..4).filter(|&event| event != first && event != second) {
                let fourth = (0..4)
                    .find(|event| ![first, second, third].contains(event))
                    .unwrap();
                let child = root.split(context, CHILD_QUOTA).unwrap();
                let duplicate = child.duplicate(context).unwrap();
                let grandchild = child.split(context, PAGE_SIZE).unwrap();
                let space = dat.new_space(&child, context, Root::Segment).unwrap();
                let mut handles = [Some(child), Some(duplicate)];
                let mut descendant = Some(grandchild);
                let mut space = Some(space);
                let mut live = [true; 4];

                for event in [first, second, third, fourth] {
                    match event {
                        FIRST_HANDLE | SECOND_HANDLE => {
                            handles[event].take().unwrap().close(context)
                        }
                        SPACE => space.take().unwrap().destroy(context),
                        DESCENDANT => descendant.take().unwrap().close(context),
                        _ => unreachable!(),
                    }
                    live[event] = false;
                    let child_exists = u64::from(live.iter().any(|&present| present));
                    assert_eq!(
                        root.usage(context).unwrap(),
                        PoolUsage {
                            charged_bytes: initial.charged_bytes + child_exists * PAGE_SIZE,
                            delegated_bytes: initial.delegated_bytes + child_exists * CHILD_QUOTA,
                            ..initial
                        }
                    );
                    if let Some(handle) = handles.iter().flatten().next() {
                        let descendant_bytes = u64::from(live[DESCENDANT]) * PAGE_SIZE;
                        let space_bytes = u64::from(live[SPACE]) * TABLE_BYTES;
                        assert_eq!(
                            handle.usage(context).unwrap(),
                            PoolUsage {
                                total_bytes: CHILD_QUOTA,
                                charged_bytes: descendant_bytes + space_bytes,
                                delegated_bytes: descendant_bytes,
                            }
                        );
                    }
                }
            }
        }
    }
}

fn child_quota_follows_references<'ipl>(
    context: &mut KernelContext<'_>,
    root: &Pool<'_, 'ipl>,
    child: Pool<'_, 'ipl>,
    grandchild: Pool<'_, 'ipl>,
    initial: PoolUsage,
) {
    assert_eq!(child.usage(context).unwrap().delegated_bytes, PAGE_SIZE);
    child.merge(context, &grandchild).unwrap();
    assert_eq!(child.usage(context).unwrap().delegated_bytes, 0);
    assert_eq!(root.merge(context, &child), Err(PoolError::Busy));
    grandchild.close(context);
    child.close(context);
    assert_eq!(root.usage(context).unwrap(), initial);
}

fn race_merge<'ipl>(
    context: &mut KernelContext<'_>,
    dat: &Dat,
    root: &Pool<'_, 'ipl>,
    child: &Pool<'_, 'ipl>,
) {
    let peer = CPUS
        .online_cpus()
        .find(|cpu| cpu.logical_id != CPUS.bsp_id())
        .unwrap();
    DAT.store(ptr::from_ref(dat).cast_mut(), Ordering::Relaxed);
    POOL.store(ptr::from_ref(child).cast_mut().cast(), Ordering::Release);
    let attempts = NonZeroU16::new(256).unwrap();
    unsafe { sigp::issue_bounded(peer.address, sigp::Order::ExternalCall, attempts) }.unwrap();

    // POOL-5. Whichever operation takes the lock first must fully commit.
    let merged = root.merge(context, child);
    while RACE_RESULT.load(Ordering::Acquire) == 0 {
        spin::yield_slice(context.cpu());
    }
    match RACE_RESULT.load(Ordering::Relaxed) {
        SPACE_CREATED => assert_eq!(merged, Err(PoolError::Busy)),
        POOL_CLOSED => assert_eq!(merged, Ok(())),
        _ => unreachable!(),
    }
    MERGE_CHECKED.store(true, Ordering::Release);
    while !DONE.load(Ordering::Acquire) {
        spin::yield_slice(context.cpu());
    }
    POOL.store(ptr::null_mut(), Ordering::Relaxed);
    DAT.store(ptr::null_mut(), Ordering::Relaxed);
    if merged == Err(PoolError::Busy) {
        root.merge(context, child).unwrap();
    }
}

pub fn secondary(context: &mut KernelContext<'_>) {
    let peer = CPUS
        .online_cpus()
        .find(|cpu| cpu.logical_id != CPUS.bsp_id())
        .unwrap();
    if context.cpu().logical_id != peer.logical_id {
        return;
    }
    interrupt::wait_for_ipl_test(|| !POOL.load(Ordering::Acquire).is_null());
    let child = POOL.load(Ordering::Acquire).cast::<Pool<'_, '_>>();
    // The BSP owns both objects until observing DONE.
    let child = unsafe { child.as_ref() }.unwrap();
    let dat = unsafe { DAT.load(Ordering::Relaxed).as_ref() }.unwrap();
    match dat.new_space(child, context, Root::Segment) {
        Ok(space) => {
            RACE_RESULT.store(SPACE_CREATED, Ordering::Release);
            while !MERGE_CHECKED.load(Ordering::Acquire) {
                spin::yield_slice(context.cpu());
            }
            space.destroy(context);
        }
        Err(DatError::Allocation(PoolError::Closed)) => {
            RACE_RESULT.store(POOL_CLOSED, Ordering::Release);
        }
        Err(_) => panic!("UNEXPECTED RESULT IN POOL MERGE RACE"),
    }
    DONE.store(true, Ordering::Release);
}
