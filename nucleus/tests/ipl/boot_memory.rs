// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

use super::*;
use affine_ipl::protocol::{CpuInfo, CpuState, ZXFL_MAGIC, ZXFL_VERSION_4};

const OFFSET: u64 = 0xFFFF_8000_0000_0000;
const COVERAGE: u64 = 0x1_0000_0000;
const IMAGE_START: u64 = 0x10_0000;
const IMAGE_END: u64 = 0x11_0000;
const POOL_START: u64 = 0x200_0000;
const POOL_END: u64 = 0x201_0000;
const HANDOFF: u64 = 0x30_000;
const MAP: u64 = 0x33_000;

fn protocol(map: &[MemRegion]) -> Protocol {
    let mut protocol = Protocol::ZERO;
    protocol.magic = ZXFL_MAGIC;
    protocol.version = ZXFL_VERSION_4;
    protocol.flags = ProtocolFlags::SMP | ProtocolFlags::MEM_MAP | ProtocolFlags::LOWCORE;
    protocol.kernel_phys_start = IMAGE_START;
    protocol.kernel_phys_end = IMAGE_END;
    protocol.kernel_entry = OFFSET + IMAGE_START;
    protocol.lowcore_phys = POOL_START;
    protocol.pgtbl_pool_end = POOL_END;
    protocol.hhdm_phys_coverage_end = COVERAGE;
    protocol.mem_map_count = map.len() as u32;
    protocol.mem_map_addr = OFFSET + MAP;
    protocol.mem_total_bytes = map
        .iter()
        .filter(|region| matches!(region.kind, MemType::USABLE | MemType::KERNEL))
        .map(|region| region.length)
        .sum();
    protocol.cpu_count = 1;
    protocol.cpu_map[0] = CpuInfo {
        state: CpuState::ONLINE,
        ..CpuInfo::ZERO
    };
    protocol
}

fn memory<'a>(
    layout: &'a mut BootMemoryLayout,
    protocol: &Protocol,
    map: &[MemRegion],
    handoff: u64,
    image_end: u64,
) -> Result<BootMemory<'a>, BootMemoryError> {
    let hhdm = Hhdm::new(OFFSET, COVERAGE).unwrap();
    let validated = protocol.validate(hhdm).unwrap();
    let image = VirtRange::new(
        VirtAddr::new(OFFSET + IMAGE_START),
        VirtAddr::new(OFFSET + image_end),
    )
    .unwrap();
    BootMemory::from_ipl(
        layout,
        validated,
        map,
        VirtAddr::new(OFFSET + handoff),
        image,
    )
}

fn region(start: u64, end: u64, kind: MemType) -> MemRegion {
    MemRegion {
        base: start,
        length: end - start,
        kind,
        ..MemRegion::default()
    }
}

fn request(
    memory: &mut BootMemory<'_>,
    pages: usize,
    alignment: usize,
    end: u64,
) -> Result<BootAllocation, BootAllocError> {
    memory.allocate(
        NonZeroUsize::new(pages).unwrap(),
        NonZeroUsize::new(alignment).unwrap(),
        PhysAddr::new(end),
    )
}

fn normalizes_sparse_unsorted_map_and_hands_off_ownership() {
    let mut ledger = BootMemoryLayout::EMPTY;
    let map = [
        region(POOL_END, POOL_END + 0x7000, MemType::USABLE),
        region(0x20_0001, 0x20_2005, MemType::USABLE),
        region(POOL_START, POOL_END, MemType::LOADER),
        region(0, IMAGE_START, MemType::RESERVED),
        region(0x20_2005, 0x20_4001, MemType::USABLE),
        region(IMAGE_START, IMAGE_END, MemType::KERNEL),
        region(0x7FFF_E000, 0x8000_0000, MemType::USABLE),
        region(0xFFFF_E000, COVERAGE, MemType::USABLE),
    ];
    let mut memory = memory(&mut ledger, &protocol(&map), &map, HANDOFF, IMAGE_END).unwrap();
    assert_eq!(
        memory.layout().free_ranges(),
        &[
            physical(0x20_1000, 0x20_4000),
            physical(POOL_END, POOL_END + 0x7000),
            physical(0x7FFF_E000, 0x8000_0000),
            physical(0xFFFF_E000, COVERAGE),
        ]
    );
    let high = request(&mut memory, 2, 2, COVERAGE).unwrap();
    assert_eq!(high.physical(), physical(0xFFFF_E000, COVERAGE));
    assert_eq!(high.virtual_range().end(), VirtAddr::new(OFFSET + COVERAGE));

    let prefix = request(&mut memory, 2, 2, PREFIX_CEILING).unwrap();
    assert_eq!(prefix.physical(), physical(0x7FFF_E000, PREFIX_CEILING));
    let split = request(&mut memory, 2, 2, POOL_END + 0x6001).unwrap();
    assert_eq!(
        split.physical(),
        physical(POOL_END + 0x4000, POOL_END + 0x6000)
    );

    let layout = memory.finish();
    assert_eq!(
        layout.free_ranges(),
        &[
            physical(0x20_1000, 0x20_4000),
            physical(POOL_END, POOL_END + 0x4000),
            physical(POOL_END + 0x6000, POOL_END + 0x7000),
        ]
    );
    assert!(layout.owned_ranges().contains(&prefix.physical()));
    assert!(layout.owned_ranges().contains(&high.physical()));
    assert!(layout.owned_ranges().contains(&split.physical()));
    assert!(
        layout
            .owned_ranges()
            .contains(&physical(0, ZXFL_LOW_STORAGE_END))
    );
    assert!(
        layout
            .owned_ranges()
            .contains(&physical(POOL_START, POOL_END))
    );
}

fn rejects_live_storage_marked_usable() {
    let mut ledger = BootMemoryLayout::EMPTY;
    let map = [
        region(POOL_START, POOL_END + PAGE_SIZE, MemType::USABLE),
        region(IMAGE_START, IMAGE_END, MemType::KERNEL),
    ];
    assert!(matches!(
        memory(&mut ledger, &protocol(&map), &map, HANDOFF, IMAGE_END),
        Err(BootMemoryError::LiveStorageUsable(range)) if range == physical(POOL_START, POOL_END)
    ));
    assert!(ledger.free_ranges().is_empty());
    assert!(ledger.owned_ranges().is_empty());

    let map = [
        region(0x50_0000, 0x51_0000, MemType::USABLE),
        region(POOL_START, POOL_END, MemType::LOADER),
    ];
    assert!(matches!(
        memory(&mut ledger, &protocol(&map), &map, 0x50_0000, IMAGE_END),
        Err(BootMemoryError::LiveStorageUsable(range)) if range.start() == PhysAddr::new(0x50_0000)
    ));
    assert!(matches!(
        memory(&mut ledger, &protocol(&map), &map, HANDOFF, IMAGE_END + 1),
        Err(BootMemoryError::KernelExtent)
    ));
}

fn rejects_dat_pool_without_continuous_loader_coverage() {
    let mut ledger = BootMemoryLayout::EMPTY;
    let map = [
        region(POOL_START, POOL_START + PREFIX_SIZE, MemType::LOADER),
        region(
            POOL_START + PREFIX_SIZE + PAGE_SIZE,
            POOL_END,
            MemType::LOADER,
        ),
        region(POOL_END, POOL_END + PAGE_SIZE, MemType::USABLE),
    ];
    assert!(matches!(
        memory(&mut ledger, &protocol(&map), &map, HANDOFF, IMAGE_END),
        Err(BootMemoryError::DatPool)
    ));

    let map = [
        region(POOL_START + PREFIX_SIZE, POOL_END, MemType::LOADER),
        region(POOL_START, POOL_START + PREFIX_SIZE, MemType::LOADER),
        region(POOL_END, POOL_END + PAGE_SIZE, MemType::USABLE),
    ];
    assert!(memory(&mut ledger, &protocol(&map), &map, HANDOFF, IMAGE_END).is_ok());
}

fn rejects_no_usable_storage_and_disjoint_fragments() {
    let mut ledger = BootMemoryLayout::EMPTY;
    let map = [
        region(POOL_START, POOL_END, MemType::LOADER),
        region(IMAGE_START, IMAGE_END, MemType::KERNEL),
    ];
    assert!(matches!(
        memory(&mut ledger, &protocol(&map), &map, HANDOFF, IMAGE_END),
        Err(BootMemoryError::Protocol(
            ProtocolValidationError::NoUsableMemory
        ))
    ));

    let map = [
        region(POOL_START, POOL_END, MemType::LOADER),
        region(POOL_END, POOL_END + 1, MemType::USABLE),
        region(POOL_END + 2, POOL_END + PAGE_SIZE, MemType::USABLE),
    ];
    assert!(matches!(
        memory(&mut ledger, &protocol(&map), &map, HANDOFF, IMAGE_END),
        Err(BootMemoryError::NoFreePages)
    ));
}

fn failed_requests_preserve_the_ledger() {
    let mut ledger = BootMemoryLayout::EMPTY;
    let map = [
        region(POOL_START, POOL_END, MemType::LOADER),
        region(0x7FFF_F000, 0x8000_0000, MemType::USABLE),
        region(0x8000_0000, COVERAGE, MemType::USABLE),
    ];
    let mut memory = memory(&mut ledger, &protocol(&map), &map, HANDOFF, IMAGE_END).unwrap();
    assert!(matches!(
        request(&mut memory, 2, 2, PREFIX_CEILING),
        Err(BootAllocError::Exhausted)
    ));
    assert!(matches!(
        request(&mut memory, 1, 3, COVERAGE),
        Err(BootAllocError::Alignment)
    ));
    assert!(matches!(
        request(&mut memory, usize::MAX, 1, COVERAGE),
        Err(BootAllocError::SizeOverflow)
    ));
    assert_eq!(
        memory.layout().free_ranges(),
        &[physical(0x7FFF_F000, COVERAGE)]
    );
    assert_eq!(
        memory.layout().owned_ranges(),
        &[
            physical(0, ZXFL_LOW_STORAGE_END),
            physical(POOL_START, POOL_END)
        ]
    );
    let last_low_page = request(&mut memory, 1, 1, PREFIX_CEILING).unwrap();
    assert_eq!(
        last_low_page.physical(),
        physical(0x7FFF_F000, PREFIX_CEILING)
    );
}

fn full_free_list_can_allocate_at_lower_edge() {
    let mut free = Extents::new();
    for index in 0..MAX_EXTENTS as u64 {
        let start = (4 * index + 1) * PAGE_SIZE;
        free.insert(physical(start, start + PAGE_SIZE)).unwrap();
    }
    let highest = (4 * MAX_EXTENTS as u64) * PAGE_SIZE;
    free.entries[MAX_EXTENTS - 1] = physical(highest, highest + 5 * PAGE_SIZE);
    let mut ledger = BootMemoryLayout {
        free,
        owned: Extents::new(),
        ..BootMemoryLayout::EMPTY
    };
    let mut boot = BootMemory {
        hhdm: Hhdm::new(OFFSET, COVERAGE).unwrap(),
        layout: &mut ledger,
    };
    let allocation = request(&mut boot, 1, 2, highest + 4 * PAGE_SIZE).unwrap();
    let expected = physical(highest, highest + PAGE_SIZE);
    assert_eq!(allocation.physical(), expected);
    assert_eq!(boot.layout().owned_ranges(), &[expected]);
    assert_eq!(boot.layout().free_ranges().len(), MAX_EXTENTS);
}

fn capacity_failures_leave_both_extent_lists_unchanged() {
    let mut free = Extents::new();
    let mut owned = Extents::new();
    for index in 0..MAX_EXTENTS as u64 {
        let start = (2 * index + 1) * PAGE_SIZE;
        free.insert(physical(start, start + PAGE_SIZE)).unwrap();
    }
    let highest = (2 * MAX_EXTENTS as u64 + 1) * PAGE_SIZE;
    free.entries[MAX_EXTENTS - 1] = physical(highest, highest + 3 * PAGE_SIZE);
    let mut ledger = BootMemoryLayout {
        free,
        owned: Extents::new(),
        ..BootMemoryLayout::EMPTY
    };
    let mut boot = BootMemory {
        hhdm: Hhdm::new(OFFSET, COVERAGE).unwrap(),
        layout: &mut ledger,
    };
    let original = boot.layout.free.entries;
    assert!(matches!(
        request(&mut boot, 1, 2, highest + 2 * PAGE_SIZE),
        Err(BootAllocError::ExtentCapacity)
    ));
    assert_eq!(boot.layout.free.as_slice(), &original);
    assert!(boot.layout.owned.as_slice().is_empty());

    for index in 0..MAX_EXTENTS as u64 {
        let start = highest + (2 * index + 5) * PAGE_SIZE;
        owned.insert(physical(start, start + PAGE_SIZE)).unwrap();
    }
    let original_owned = owned.entries;
    boot.layout.owned = owned;
    assert!(matches!(
        request(&mut boot, 1, 1, COVERAGE),
        Err(BootAllocError::ExtentCapacity)
    ));
    assert_eq!(boot.layout.free.as_slice(), &original);
    assert_eq!(boot.layout.owned.as_slice(), &original_owned);
}

fn partitions_fragmented_storage_without_losing_pages() {
    let mut layout = BootMemoryLayout::EMPTY;
    let base = 16 * PAGE_SIZE;
    let lower = physical(base, base + 4 * PAGE_SIZE);
    let upper = physical(base + 8 * PAGE_SIZE, base + 11 * PAGE_SIZE);
    layout.free.insert(lower).unwrap();
    layout.free.insert(upper).unwrap();
    let hhdm = Hhdm::new(OFFSET, COVERAGE).unwrap();
    let mut boot = BootMemory {
        hhdm,
        layout: &mut layout,
    };
    {
        let reservation = boot
            .reserve(NonZeroUsize::MIN, NonZeroUsize::MIN, upper.end())
            .unwrap();
        assert_eq!(reservation.allocation().physical().end(), upper.end());
    }
    assert_eq!(boot.layout().free_ranges(), &[lower, upper]);
    assert!(boot.layout().owned_ranges().is_empty());

    let excessive = NonZeroUsize::new(7).unwrap();
    assert!(matches!(
        boot.finish_with_pool(excessive, NonZeroUsize::MIN),
        Err(BootAllocError::Exhausted)
    ));
    assert_eq!(layout.free_ranges(), &[lower, upper]);
    assert!(layout.owned_ranges().is_empty());
    assert!(layout.pool_ranges().is_empty());

    let boot = BootMemory {
        hhdm,
        layout: &mut layout,
    };
    let pool_pages = NonZeroUsize::new(4).unwrap();
    let (layout, bitmap) = boot
        .finish_with_pool(pool_pages, NonZeroUsize::MIN)
        .unwrap();
    let root = physical(base + 8 * PAGE_SIZE, base + 10 * PAGE_SIZE);
    assert_eq!(layout.free_ranges(), &[root]);
    assert_eq!(layout.pool_ranges(), &[lower]);
    assert_eq!(layout.owned_ranges(), &[bitmap.physical()]);

    // This synthetic ledger transfers the only ownership of its root range.
    let mut roots = unsafe { crate::mm::region::RootRegions::new(layout.free_ranges()) };
    let original = roots.next().unwrap();
    assert!(roots.next().is_none());
    let original = original.split(PAGE_SIZE - 1).unwrap_err();
    assert_eq!(original.physical(), root);
    let (left, right) = original.split(PAGE_SIZE).unwrap();
    assert_eq!(
        left.physical(),
        physical(base + 8 * PAGE_SIZE, base + 9 * PAGE_SIZE)
    );
    assert_eq!(
        right.physical(),
        physical(base + 9 * PAGE_SIZE, root.end().get())
    );
}

pub fn run() {
    normalizes_sparse_unsorted_map_and_hands_off_ownership();
    rejects_live_storage_marked_usable();
    rejects_dat_pool_without_continuous_loader_coverage();
    rejects_no_usable_storage_and_disjoint_fragments();
    failed_requests_preserve_the_ledger();
    full_free_list_can_allocate_at_lower_edge();
    capacity_failures_leave_both_extent_lists_unchanged();
    partitions_fragmented_storage_without_losing_pages();
}
