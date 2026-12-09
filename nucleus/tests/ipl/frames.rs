// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

use crate::{
    hal::zarch::cpu::inventory::CPUS,
    mm::{
        boot::{BootAllocError, PAGE_SIZE, ZXFL_LOW_STORAGE_END},
        frames::FrameAllocator,
        pool::PoolError,
        region::RootRegions,
    },
    sync::KernelContext,
};
use affine_uf::address::{PhysAddr, PhysRange};
use core::{num::NonZeroUsize, ptr};

pub fn run(context: &mut KernelContext<'_>, frames: &FrameAllocator<'_>, roots: &RootRegions<'_>) {
    let initial = frames.root_usage(context);
    assert_eq!(initial.charged_bytes, 0);
    assert_eq!(
        initial.total_bytes,
        frames
            .pool_ranges()
            .iter()
            .map(|range| range.byte_len())
            .sum()
    );
    assert!(roots.ranges().iter().all(|root| {
        frames
            .pool_ranges()
            .iter()
            .all(|pool| !root.overlaps(*pool))
    }));
    for cpu in CPUS.online_cpus() {
        let run = PhysRange::from_start_len(
            PhysAddr::new(u64::from(cpu.prefix)),
            crate::hal::zarch::cpu::inventory::prefix_storage_bytes(cpu),
        )
        .unwrap();
        assert!(roots.ranges().iter().all(|root| !root.overlaps(run)));
        assert!(frames.pool_ranges().iter().all(|pool| !pool.overlaps(run)));
    }
    let pages = NonZeroUsize::new(65).unwrap();
    let alignment = NonZeroUsize::new(64).unwrap();
    let ceiling = frames.pool_ranges().last().unwrap().end();
    let above_quota = NonZeroUsize::new((initial.total_bytes / PAGE_SIZE) as usize + 1).unwrap();
    assert!(matches!(
        frames.allocate(context, above_quota, NonZeroUsize::MIN, ceiling),
        Err(PoolError::OutOfPool)
    ));
    assert_eq!(frames.root_usage(context), initial);
    assert!(matches!(
        frames.allocate(
            context,
            pages,
            alignment,
            PhysAddr::new(ZXFL_LOW_STORAGE_END)
        ),
        Err(PoolError::OutOfFrames)
    ));
    assert!(matches!(
        frames.allocate(context, pages, NonZeroUsize::new(3).unwrap(), ceiling),
        Err(PoolError::Allocation(BootAllocError::Alignment))
    ));
    let first = frames.allocate(context, pages, alignment, ceiling).unwrap();
    let range = first.physical();
    assert!(range.start().get().is_multiple_of(64 * PAGE_SIZE));
    assert!(range.end() <= ceiling);
    assert_eq!(range.end().get() - range.start().get(), 65 * PAGE_SIZE);
    for cpu in CPUS.online_cpus() {
        let lowcore =
            PhysRange::from_start_len(PhysAddr::new(u64::from(cpu.prefix)), 8192).unwrap();
        assert!(!range.overlaps(lowcore));
    }
    // The ceiling hides any higher free frames. Find a page below the
    // occupied 65-page run, then verify that freeing it updates the summary.
    let one = NonZeroUsize::MIN;
    let free = frames.allocate(context, one, one, range.end()).unwrap();
    let expected = free.physical();
    assert!(expected.end() <= range.start());
    unsafe { free.release(context) };
    let free = frames.allocate(context, one, one, range.end()).unwrap();
    assert_eq!(free.physical(), expected);
    unsafe { free.release(context) };
    let second = frames.allocate(context, pages, alignment, ceiling).unwrap();
    assert!(!range.overlaps(second.physical()));
    assert_eq!(frames.root_usage(context).charged_bytes, 130 * PAGE_SIZE);
    let virtual_range = first.virtual_range();
    unsafe {
        // This lease owns the two tested addresses. The volatile round trip
        // verifies actual DAT backing before the frames are returned.
        let start = virtual_range.start().get() as *mut u8;
        let last = (virtual_range.end().get() - 1) as *mut u8;
        ptr::write_volatile(start, 0xa5);
        ptr::write_volatile(last, 0x5a);
        assert_eq!(ptr::read_volatile(start), 0xa5);
        assert_eq!(ptr::read_volatile(last), 0x5a);
        first.release(context);
    }
    let recycled = frames.allocate(context, pages, alignment, ceiling).unwrap();
    assert_eq!(recycled.physical(), range);
    unsafe {
        recycled.release(context);
        second.release(context);
    }
    assert_eq!(frames.root_usage(context), initial);
}
