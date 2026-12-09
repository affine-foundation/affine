// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

use crate::{
    libk::paged_array::{GrowError, PagedArray},
    mm::{
        boot::PAGE_SIZE,
        frames::FrameAllocator,
        pool::{Pool, PoolError},
    },
    sync::KernelContext,
    sys::cspace::{CSpace, CSpaceError},
};
use affine_uf::{object::Handle, status::StatusCode};

pub fn run(context: &mut KernelContext<'_>, frames: &FrameAllocator<'_>) {
    let root = frames.root_pool();
    let baseline = root.usage(context).unwrap();
    check_growth_boundary(context, &root);
    let storage = root.split(context, 8 * PAGE_SIZE).unwrap();
    let target_storage = root.split(context, 4 * PAGE_SIZE).unwrap();
    let initial = storage.usage(context).unwrap();
    let slots_per_page = CSpace::<Pool<'_, '_>>::test_slots_per_page();
    assert!(matches!(
        CSpace::<Pool<'_, '_>>::new(context, &storage, 64 * slots_per_page, u32::MAX),
        Err(CSpaceError::Allocation(PoolError::OutOfPool))
    ));
    assert_eq!(storage.usage(context).unwrap(), initial);

    let mut source = CSpace::new(context, &storage, 2, u32::MAX).unwrap();
    let mut target = CSpace::new(context, &target_storage, 2, 2).unwrap();
    let object = root.split(context, 3 * PAGE_SIZE).unwrap();
    let copied = object.duplicate(context).unwrap();
    let held = source
        .insert(0, object)
        .map_err(|(error, _)| error)
        .unwrap();
    assert_eq!(Handle::from_raw(held.raw()), held);
    assert_eq!(held.raw(), 0x1_0000_0000);
    let occupied = target
        .insert(0, copied)
        .map_err(|(error, _)| error)
        .unwrap();
    assert_eq!(
        source.move_to(held, &mut target, 0),
        Err(CSpaceError::SlotOccupied)
    );
    assert_eq!(
        source.move_to(held, &mut target, 2),
        Err(CSpaceError::InvalidHandle)
    );
    assert_eq!(
        source
            .get(held)
            .unwrap()
            .usage(context)
            .unwrap()
            .total_bytes,
        3 * PAGE_SIZE
    );

    target.remove(occupied).unwrap().close(context);
    let moved = source.move_to(held, &mut target, 0).unwrap();
    assert_eq!(moved.generation(), 2);
    assert!(matches!(
        target.get(occupied),
        Err(CSpaceError::InvalidHandle)
    ));
    assert!(matches!(source.get(held), Err(CSpaceError::InvalidHandle)));
    let moved_again = target.move_within(moved, 1).unwrap();
    assert!(matches!(target.get(moved), Err(CSpaceError::InvalidHandle)));
    assert_eq!(
        target
            .get(moved_again)
            .unwrap()
            .usage(context)
            .unwrap()
            .total_bytes,
        3 * PAGE_SIZE
    );

    source.set_test_generation(1, u32::MAX);
    let last = source
        .insert(1, root.duplicate(context).unwrap())
        .map_err(|(error, _)| error)
        .unwrap();
    assert_eq!(last.generation(), u32::MAX);
    source.remove(last).unwrap().close(context);
    let before_grow = storage.usage(context).unwrap();
    assert_eq!(source.grow(context, 1), Err(CSpaceError::InvalidCount));
    assert_eq!(target.grow(context, 3), Err(CSpaceError::LimitExceeded));
    source.grow(context, 2).unwrap();
    assert_eq!(storage.usage(context).unwrap(), before_grow);
    let failed = source.grow(context, 64 * slots_per_page).unwrap_err();
    assert_eq!(StatusCode::from(failed), StatusCode::OUT_OF_POOL);
    assert_eq!(source.slot_count(), 2);
    assert_eq!(storage.usage(context).unwrap(), before_grow);
    assert_eq!(
        target.move_to(moved_again, &mut source, 1),
        Err(CSpaceError::SlotRetired)
    );
    assert!(target.get(moved_again).is_ok());

    source.grow(context, slots_per_page + 1).unwrap();
    assert_eq!(source.slot_count(), slots_per_page + 1);
    let returned = target
        .move_to(moved_again, &mut source, slots_per_page)
        .unwrap();
    assert_eq!(returned.generation(), 1);
    assert_eq!(
        source
            .get(returned)
            .unwrap()
            .usage(context)
            .unwrap()
            .total_bytes,
        3 * PAGE_SIZE
    );
    assert!(matches!(source.get(last), Err(CSpaceError::InvalidHandle)));
    target.destroy(context, Pool::close);
    target_storage.close(context);
    storage.close(context);
    assert_eq!(
        source.grow(context, 2 * slots_per_page + 1),
        Err(CSpaceError::Allocation(PoolError::Closed))
    );
    source.destroy(context, Pool::close);
    assert_eq!(root.usage(context).unwrap(), baseline);

    check_directory_boundary(context, frames);
    check_move_model(context, frames);
    check_slot_reservation(context, frames);
}

#[inline(never)]
fn check_growth_boundary(context: &mut KernelContext<'_>, root: &Pool<'_, '_>) {
    let slots_per_page = PagedArray::<u64>::elements_per_page();
    let initial = 254 * slots_per_page;
    let maximum = 258 * slots_per_page;
    // 258 leaves, the root and its two directories.
    let quota = 261 * PAGE_SIZE;
    for (bytes, expected) in [(quota, Ok(())), (quota - PAGE_SIZE, Err(PoolError::OutOfPool))] {
        let pool = root.split(context, bytes).unwrap();
        let mut table = PagedArray::<u64>::new(context, &pool, initial, maximum).unwrap();
        *table.get_mut(initial - 1).unwrap() = 42;
        let before = pool.usage(context).unwrap();
        let mut growth = table.reserve_growth(maximum).unwrap().unwrap();
        let result = loop {
            assert_eq!(table.len(), initial);
            match table.reserve_growth_page(context, &mut growth) {
                Ok(false) => {}
                Ok(true) => break Ok(()),
                Err(GrowError::Allocation(error)) => break Err(error),
                Err(error) => panic!("UNEXPECTED CSPACE GROWTH ERROR {error:?}"),
            }
        };
        assert_eq!(result, expected);
        if result.is_ok() {
            table.publish_growth(&mut growth);
            assert_eq!(pool.usage(context).unwrap().charged_bytes, quota);
            assert_eq!(table.get(maximum - 1), Some(&0));
        } else {
            while !growth.discard(context) {}
            assert_eq!(pool.usage(context).unwrap(), before);
            assert_eq!(table.len(), initial);
        }
        assert_eq!(table.get(initial - 1), Some(&42));
        table.destroy(context, |_, _| {});
        assert_eq!(pool.usage(context).unwrap().charged_bytes, 0);
        pool.close(context);
    }
}

fn check_slot_reservation(context: &mut KernelContext<'_>, frames: &FrameAllocator<'_>) {
    let root = frames.root_pool();
    let baseline = root.usage(context).unwrap();
    let mut table = CSpace::new(context, &root, 3, 3).unwrap();
    assert!(matches!(
        table.reserve([Some(1), Some(1)]),
        Err(CSpaceError::SlotOccupied)
    ));

    {
        let mut reservation = table.reserve([Some(1), Some(2)]).unwrap();
        assert_eq!(reservation.handle(0), Some(Handle::new(1, 1)));
        assert_eq!(reservation.handle(1), Some(Handle::new(2, 1)));
        assert_eq!(reservation.storage(0).unwrap().1.handle, Handle::new(1, 1));
        reservation.expose();
    }

    let first = table.insert(1, 11).unwrap();
    let second = table.insert(2, 22).unwrap();
    assert_eq!(first, Handle::new(1, 2));
    assert_eq!(second, Handle::new(2, 2));
    table.destroy(context, |_, _| {});
    assert_eq!(root.usage(context).unwrap(), baseline);
}

// OBJ-2, OBJ-4. Model vacancy and generation independently of the paged
// table. Cover every occupancy pattern, stale source and invalid index.
fn check_move_model(context: &mut KernelContext<'_>, frames: &FrameAllocator<'_>) {
    const SLOTS: u32 = 3;
    let root = frames.root_pool();
    let baseline = frames.root_usage(context);
    for mask in 0..1u32 << SLOTS {
        for source in 0..=SLOTS {
            for destination in 0..=SLOTS {
                for generation in [1, 2] {
                    let mut table = CSpace::new(context, &root, SLOTS, SLOTS).unwrap();
                    for index in 0..SLOTS {
                        if mask & (1 << index) != 0 {
                            assert_eq!(table.insert(index, index), Ok(Handle::new(index, 1)));
                        }
                    }
                    let occupied = |index: u32| mask & (1u32 << index) != 0;
                    let commits = generation == 1
                        && source < SLOTS
                        && destination < SLOTS
                        && occupied(source)
                        && !occupied(destination);
                    let moved = table.move_within(Handle::new(source, generation), destination);
                    if commits {
                        assert_eq!(moved, Ok(Handle::new(destination, 1)));
                    } else {
                        assert!(moved.is_err());
                    }
                    for index in 0..SLOTS {
                        let value = if commits && index == destination {
                            Some(source)
                        } else if occupied(index) && !(commits && index == source) {
                            Some(index)
                        } else {
                            None
                        };
                        assert_eq!(table.get(Handle::new(index, 1)).ok().copied(), value);
                    }
                    if commits {
                        assert_eq!(table.insert(source, source), Ok(Handle::new(source, 2)));
                    }
                    table.destroy(context, |_, _| {});
                }
            }
        }
    }
    assert_eq!(frames.root_usage(context), baseline);
}

fn check_directory_boundary(context: &mut KernelContext<'_>, frames: &FrameAllocator<'_>) {
    let root = frames.root_pool();
    let baseline = root.usage(context).unwrap();
    let slots_per_page = CSpace::<u64>::test_slots_per_page();
    let boundary = 256 * slots_per_page;
    let storage = root.split(context, 260 * PAGE_SIZE).unwrap();
    let reservation = storage.allocate_page(context).unwrap();
    let mut space = CSpace::new(context, &storage, boundary, boundary + 1).unwrap();
    let previous = space.insert(boundary - 1, 0x0aff_1e_u64).unwrap();
    let before = storage.usage(context).unwrap();

    // OBJ-5. The new directory can be funded while its leaf cannot.
    assert_eq!(before.charged_bytes, 259 * PAGE_SIZE);
    assert_eq!(
        space.grow(context, boundary + 1),
        Err(CSpaceError::Allocation(PoolError::OutOfPool))
    );
    assert_eq!(space.slot_count(), boundary);
    assert_eq!(storage.usage(context).unwrap(), before);
    assert_eq!(space.get(previous), Ok(&0x0aff_1e));
    // This page was kept private and carries no mapping.
    unsafe { reservation.release(context) };

    space.grow(context, boundary + 1).unwrap();
    let moved = space.move_within(previous, boundary).unwrap();
    assert_eq!(space.get(previous), Err(CSpaceError::InvalidHandle));
    assert_eq!(space.get(moved), Ok(&0x0aff_1e));
    let mut released = 0;
    space.destroy(context, |value, _| {
        assert_eq!(value, 0x0aff_1e);
        released += 1;
    });
    assert_eq!(released, 1);
    storage.close(context);
    assert_eq!(root.usage(context).unwrap(), baseline);
}
