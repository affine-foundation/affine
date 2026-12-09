// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

use crate::{
    hal::zarch::cpu::{
        ctlreg::{Cr0, Cr1, Cr13},
        dat::Level,
        facility::Facility,
        fixup,
    },
    mm::{
        boot::PAGE_SIZE,
        dat::{
            AccessFault, Dat, DatError, Granule, PRIVATE_PAGE_TABLE_CHARGE, Permissions, Root,
            SpaceOwner, SpaceRetirementStep, UNMAP_BATCH_STEPS, UserCopyError,
        },
        frames::FrameAllocator,
        hhdm::KERNEL_VIRTUAL_OFFSET,
        lineage::{Lineage, SweepStep},
        region::Region,
    },
    sync::KernelContext,
};
use affine_uf::{
    address::{PhysAddr, VirtAddr, VirtRange},
    status::StatusCode,
};
use core::{arch::asm, num::NonZeroUsize, ptr};

pub const REMAP_ITERATIONS: u32 = 128;

pub fn stress_remap(context: &mut KernelContext<'_>, frames: &FrameAllocator<'_>, dat: &Dat) {
    const ADDRESS: VirtAddr = VirtAddr::new(0x0020_0000);
    const ROOT_BYTES: u64 = 4 * PAGE_SIZE;
    let root = frames.root_pool();
    let pool = root
        .split(context, ROOT_BYTES + PRIVATE_PAGE_TABLE_CHARGE)
        .unwrap();
    let mut space = dat.new_space(&pool, context, Root::Segment).unwrap();
    let mut backing = dat.allocate(frames, context, Granule::Page).unwrap();
    let mut replacement = dat.allocate(frames, context, Granule::Page).unwrap();
    assert_ne!(backing.physical(), replacement.physical());
    let primary = unsafe { Cr1::read() };
    let cpu = u32::from(context.cpu().logical_id.get());
    for generation in 0..REMAP_ITERATIONS {
        let expected = ((u64::from(cpu) << 32) | u64::from(generation + 1)).to_be_bytes();
        backing.write(0, &expected).unwrap();
        let physical = backing.physical();
        space
            .map(context, ADDRESS, backing, Permissions::ReadExecute)
            .map_err(|(error, _)| error)
            .unwrap();
        assert_eq!(space.translate(ADDRESS).unwrap().physical, physical.start());
        let mut actual = [0; 8];
        space.copy_from_user(context, &mut actual, ADDRESS).unwrap();
        assert_eq!(actual, expected, "WRONG CPU OR GENERATION IN DAT REMAP");
        backing = space.unmap(context, ADDRESS).unwrap().unwrap();
        assert_eq!(backing.physical(), physical);
        assert!(space.translate(ADDRESS).is_none());
        assert_eq!(pool.usage(context).unwrap().charged_bytes, ROOT_BYTES);
        core::mem::swap(&mut backing, &mut replacement);
    }
    assert_eq!(unsafe { Cr1::read() }, primary);
    backing.release(context);
    replacement.release(context);
    space.destroy(context);
    root.merge(context, &pool).unwrap();
    pool.close(context);
}

pub fn run(context: &mut KernelContext<'_>, frames: &FrameAllocator<'_>, dat: &Dat) {
    let probe = VirtAddr::new(0xffff_8000_2468_ace0);
    for level in [
        Level::RegionFirst,
        Level::RegionSecond,
        Level::RegionThird,
        Level::Segment,
    ] {
        let operand = level.invalidation_index(probe);
        assert_eq!(
            operand,
            ((probe.get() >> level.shift()) & 0x7ff) << level.shift()
        );
        assert_eq!(operand & ((1 << 20) - 1), 0);
    }

    unsafe extern "C" {
        #[link_name = "ld!__affine_vma_start"]
        static TEXT: u8;
        #[link_name = "ld!__rodata_start"]
        static RODATA: u8;
        #[link_name = "ld!__bss_start"]
        static BSS: u8;
    }
    let iep = dat.has_execute_protection();
    assert_eq!(
        iep,
        context
            .cpu()
            .facilities
            .has(Facility::InstructionExecProtection)
    );
    if iep {
        assert!(
            rodata_fetch_is_protected(),
            "IEP ALLOWED INSTRUCTION FETCH FROM RODATA"
        );
    }
    for address in [0, KERNEL_VIRTUAL_OFFSET] {
        let lowcore = dat.boot_mapping(context, VirtAddr::new(address)).unwrap();
        assert_eq!(lowcore.granule, Granule::Page);
        assert_eq!(lowcore.physical, PhysAddr::new(0));
        assert!(lowcore.writable);
    }
    for (mark, writable, execute) in [
        (ptr::addr_of!(TEXT).addr(), false, true),
        (ptr::addr_of!(RODATA).addr(), false, !iep),
        (ptr::addr_of!(BSS).addr(), true, !iep),
    ] {
        let high = dat
            .boot_mapping(context, VirtAddr::new(mark as u64))
            .unwrap();
        let identity = dat
            .boot_mapping(context, VirtAddr::new(mark as u64 - KERNEL_VIRTUAL_OFFSET))
            .unwrap();
        assert_eq!(high.physical, identity.physical);
        assert_eq!((high.writable, high.executable), (writable, execute));
        assert_eq!(
            (identity.writable, identity.executable),
            (writable, execute)
        );
    }

    let mut space = dat
        .new_space(&frames.root_pool(), context, Root::RegionFirst)
        .unwrap();
    let va = VirtAddr::new((4 << 53) | (2 << 42) | (3 << 31) | (4 << 20) | (5 << 12));
    let map_permissions = Permissions::ReadWrite;
    let mut backing = dat.allocate(frames, context, Granule::Page).unwrap();
    let physical = backing.physical();
    backing.write(0, &[0x37]).unwrap();
    assert_eq!(backing.write(4096, &[1]), Err(DatError::Address));
    let (error, backing) = space
        .map(
            context,
            VirtAddr::new(va.get() + 1),
            backing,
            map_permissions,
        )
        .unwrap_err();
    assert_eq!(error, DatError::Address);
    assert!(space.translate(va).is_none());
    space
        .map(context, va, backing, map_permissions)
        .map_err(|(error, _)| error)
        .unwrap();
    assert_eq!(
        space
            .translate(VirtAddr::new(va.get() + 1))
            .unwrap()
            .physical,
        physical.start()
    );
    let other = dat.allocate(frames, context, Granule::Page).unwrap();
    let (error, other) = space.map(context, va, other, map_permissions).unwrap_err();
    assert_eq!(error, DatError::Conflict);
    other.release(context);

    let original = unsafe { Cr1::read() };
    let home = unsafe { Cr13::read() };
    let mvcos = context.cpu().facilities.has(Facility::Mvcos);
    if mvcos {
        space
            .with_primary(context, || {
                assert_ne!(unsafe { Cr1::read() }, original);
                assert_eq!(unsafe { Cr13::read() }, home);
            })
            .unwrap();
        let mut byte = [0];
        space.copy_from_user(context, &mut byte, va).unwrap();
        assert_eq!(byte, [0x37]);
        space.copy_to_user(context, va, &[0x52]).unwrap();
        assert_eq!(unsafe { Cr1::read() }, original);
    }

    space.protect(context, va, Permissions::ReadOnly).unwrap();
    let mapping = space.translate(va).unwrap();
    assert!(!mapping.writable && !mapping.executable);
    if mvcos {
        assert_eq!(
            space.copy_to_user(context, va, &[0x63]),
            Err(UserCopyError::Fault {
                address: va,
                copied: 0,
                cause: AccessFault::Protection,
            })
        );
        let mut byte = [0];
        space.copy_from_user(context, &mut byte, va).unwrap();
        assert_eq!(byte, [0x52]);

        let last = VirtAddr::new(va.get() + 4095);
        let next = VirtAddr::new(va.get() + 4096);
        let mut boundary = [0xff; 2];
        assert_eq!(
            space.copy_from_user(context, &mut boundary, last),
            Err(UserCopyError::Fault {
                address: next,
                copied: 1,
                cause: AccessFault::Translation,
            })
        );
        assert_eq!(boundary, [0, 0xff]);
        assert_eq!(unsafe { Cr1::read() }, original);
        assert_eq!(unsafe { Cr13::read() }, home);
    }

    space
        .protect(context, va, Permissions::ReadExecute)
        .unwrap();
    assert!(space.translate(va).unwrap().executable);
    for address in [
        physical.start().get(),
        KERNEL_VIRTUAL_OFFSET + physical.start().get(),
    ] {
        let alias = dat.boot_mapping(context, VirtAddr::new(address)).unwrap();
        assert!(!alias.writable);
        assert_eq!(alias.executable, !iep);
    }

    let backing = space.unmap(context, va).unwrap().unwrap();
    assert_eq!(backing.physical(), physical);
    assert!(space.translate(va).is_none());
    for address in [
        physical.start().get(),
        KERNEL_VIRTUAL_OFFSET + physical.start().get(),
    ] {
        let alias = dat.boot_mapping(context, VirtAddr::new(address)).unwrap();
        assert!(alias.writable);
        assert_eq!(alias.executable, !iep);
    }
    if mvcos {
        assert_eq!(
            space.copy_from_user(context, &mut [0], va),
            Err(UserCopyError::Fault {
                address: va,
                copied: 0,
                cause: AccessFault::Translation,
            })
        );
    }
    let mut replacement = dat.allocate(frames, context, Granule::Page).unwrap();
    assert_ne!(replacement.physical(), physical);
    replacement.write(0, &[0x8a]).unwrap();
    space
        .map(context, va, replacement, map_permissions)
        .map_err(|(error, _)| error)
        .unwrap();
    backing.release(context);
    if mvcos {
        let mut byte = [0];
        space.copy_from_user(context, &mut byte, va).unwrap();
        assert_eq!(byte, [0x8a]);
        let top = VirtAddr::new(u64::MAX);
        assert_eq!(
            space.copy_from_user(context, &mut [0; 2], top),
            Err(UserCopyError::Address)
        );
        assert_eq!(space.copy_from_user(context, &mut [], top), Ok(()));
    }

    if unsafe { Cr0::read() }.edat_enablement_control() {
        let large = VirtAddr::new(0x800000);
        let mut backing = dat.allocate(frames, context, Granule::Segment).unwrap();
        let segment_physical = backing.physical();
        backing.write((1 << 20) - 1, &[0x94]).unwrap();
        space
            .map(context, large, backing, Permissions::ReadWrite)
            .map_err(|(error, _)| error)
            .unwrap();
        assert_eq!(space.translate(large).unwrap().granule, Granule::Segment);
        if mvcos {
            let mut buffer = [0xff; 4097];
            let start = VirtAddr::new(large.get() + (1 << 20) - buffer.len() as u64);
            space.copy_from_user(context, &mut buffer, start).unwrap();
            assert_eq!(buffer[4096], 0x94);
            assert!(buffer[..4096].iter().all(|&byte| byte == 0));
        }
        space
            .protect(context, large, Permissions::ReadOnly)
            .unwrap();
        let mapping = space.translate(large).unwrap();
        assert!(!mapping.writable && !mapping.executable);
        if mvcos {
            assert_eq!(
                space.copy_to_user(context, large, &[3]),
                Err(UserCopyError::Fault {
                    address: large,
                    copied: 0,
                    cause: AccessFault::Protection,
                })
            );
        }
        let segment_backing = space.unmap(context, large).unwrap().unwrap();
        let alias = dat
            .boot_mapping(
                context,
                VirtAddr::new(KERNEL_VIRTUAL_OFFSET + segment_physical.start().get()),
            )
            .unwrap();
        assert!(alias.writable);
        segment_backing.release(context);
    }

    // A full 2 GiB allocation is outside the default fixture's aligned free
    // extents. Check the native region leaf encoding without populating RAM.
    let region = Level::RegionThird.leaf(PhysAddr::new(4 << 30), Permissions::ReadOnly, true);
    assert_eq!(
        Level::RegionThird.leaf_granule(region),
        Some(Granule::Region)
    );
    assert_eq!(region.physical(Granule::Region).get(), 4 << 30);
    assert!(!region.writable() && !region.executable());

    space.destroy(context);
    // The allocator searches down from its ceiling. Bound the search to
    // the former mapping so other freed runs cannot win the search.
    let reclaimed = frames
        .allocate(
            context,
            NonZeroUsize::MIN,
            NonZeroUsize::MIN,
            physical.end(),
        )
        .unwrap();
    assert_eq!(reclaimed.physical(), physical);
    // This lease was never installed in a mapping or given to a device.
    unsafe { reclaimed.release(context) };

    for (root, limit) in [
        (Root::Segment, 1 << 31),
        (Root::RegionThird, 1 << 42),
        (Root::RegionSecond, 1 << 53),
    ] {
        let mut shallow = dat.new_space(&frames.root_pool(), context, root).unwrap();
        let backing = dat.allocate(frames, context, Granule::Page).unwrap();
        let (error, backing) = shallow
            .map(
                context,
                VirtAddr::new(limit),
                backing,
                Permissions::ReadOnly,
            )
            .unwrap_err();
        assert_eq!(error, DatError::Address);
        let last_page = VirtAddr::new(limit - 4096);
        shallow
            .map(context, last_page, backing, Permissions::ReadOnly)
            .map_err(|(error, _)| error)
            .unwrap();
        assert!(shallow.translate(last_page).is_some());
        shallow.destroy(context);
    }
}

pub fn check_shared_region(
    context: &mut KernelContext<'_>,
    frames: &FrameAllocator<'_>,
    dat: &Dat,
    region: Region,
) -> Region {
    let physical = region.physical().start();
    let alias = VirtAddr::new(KERNEL_VIRTUAL_OFFSET + physical.get());
    let initial_alias = dat.boot_mapping(context, alias).unwrap();
    let initial_pool = frames.root_usage(context);
    let mut owner = region.share(context, &frames.root_pool()).unwrap();
    let mut rejected = dat
        .new_space(&frames.root_pool(), context, Root::Segment)
        .unwrap();
    let first_va = VirtAddr::new(0x4000);
    assert_eq!(
        rejected.map_region(context, first_va, &owner, Permissions::ReadExecute),
        Err(DatError::RegionUninitialized)
    );
    assert!(rejected.translate(first_va).is_none());
    rejected.destroy(context);
    dat.initialize_region_page(owner.get_mut().unwrap(), &[0xa5])
        .unwrap();
    let mut first = dat
        .new_space(&frames.root_pool(), context, Root::Segment)
        .unwrap();
    let mut second = dat
        .new_space(&frames.root_pool(), context, Root::Segment)
        .unwrap();
    let second_va = VirtAddr::new(0x8000);

    first
        .map_region(context, first_va, &owner, Permissions::ReadExecute)
        .unwrap();
    second
        .map_region(context, second_va, &owner, Permissions::ReadExecute)
        .unwrap();
    let owner = match owner.try_unwrap(context) {
        Ok(_) => panic!("MAPPED REGION LOST ITS OWNERS"),
        Err(owner) => owner,
    };
    assert_eq!(first.translate(first_va).unwrap().physical, physical);
    assert_eq!(second.translate(second_va).unwrap().physical, physical);
    assert!(!dat.boot_mapping(context, alias).unwrap().writable);
    assert_eq!(
        second.map_region(context, second_va, &owner, Permissions::ReadExecute),
        Err(DatError::Conflict)
    );

    assert_eq!(
        first.protect(context, first_va, Permissions::ReadWrite),
        Err(DatError::MappingPermissions)
    );
    assert_eq!(
        second.map_region(
            context,
            VirtAddr::new(second_va.get() + 4096),
            &owner,
            Permissions::ReadWrite,
        ),
        Err(DatError::MappingPermissions)
    );

    first.destroy(context);
    assert!(!dat.boot_mapping(context, alias).unwrap().writable);
    let mvcos = context.cpu().facilities.has(Facility::Mvcos);
    if mvcos {
        let mut bytes = [0xff; 2];
        second
            .copy_from_user(context, &mut bytes, second_va)
            .unwrap();
        assert_eq!(bytes, [0xa5, 0]);
    }

    second
        .protect(context, second_va, Permissions::ReadWrite)
        .unwrap();
    assert!(dat.boot_mapping(context, alias).unwrap().writable);
    let other_va = VirtAddr::new(second_va.get() + 4096);
    assert_eq!(
        second.map_region(context, other_va, &owner, Permissions::ReadExecute),
        Err(DatError::MappingPermissions)
    );
    assert!(second.translate(other_va).is_none());
    if mvcos {
        second.copy_to_user(context, second_va, &[0x5a]).unwrap();
    }

    assert!(second.unmap(context, second_va).unwrap().is_none());
    assert!(second.translate(second_va).is_none());
    assert!(dat.boot_mapping(context, alias).unwrap().writable);
    second.destroy(context);

    let mut space = dat
        .new_space_owner(&frames.root_pool(), context, Root::Segment)
        .unwrap();
    let end_of_root = VirtAddr::new((1 << (Level::Segment.shift() + 11)) - PAGE_SIZE);
    let out_of_root = VirtRange::from_start_len(end_of_root, 2 * PAGE_SIZE).unwrap();
    assert!(matches!(
        space.begin_unmap(out_of_root),
        Err(DatError::Address)
    ));

    let pages = UNMAP_BATCH_STEPS + 2;
    let start = VirtAddr::new(Granule::Segment.bytes() - 3 * PAGE_SIZE);
    let address = |index| VirtAddr::new(start.get() + index * PAGE_SIZE);
    // Leave one mapped page immediately beyond the requested range.
    for index in 0..=pages {
        space
            .map_region(context, address(index), &owner, Permissions::ReadExecute)
            .unwrap();
    }
    let probe = |context: &mut KernelContext<'_>, space: &SpaceOwner<'_, '_>, index| {
        let mut byte = [0];
        space
            .reference()
            .get()
            .copy_from_user(context, &mut byte, address(index))
    };
    if mvcos {
        for index in [2, 3, pages] {
            probe(context, &space, index).unwrap();
        }
    }
    let range = VirtRange::from_start_len(start, pages * PAGE_SIZE).unwrap();
    let mut cursor = space.begin_unmap(range).unwrap();
    assert_eq!(space.unmap_batch(context, &mut cursor, || true), Some(Ok(None)));
    assert!(space.translate(context, start).is_none());
    assert!(space.translate(context, address(1)).is_some());
    while space.translate(context, address(2)).is_some() {
        assert_eq!(
            space.unmap_batch(context, &mut cursor, || false),
            Some(Ok(None))
        );
    }
    assert!(space.translate(context, address(2)).is_none());
    assert!(space.translate(context, address(3)).is_some());
    let before_prune = frames.root_usage(context).charged_bytes;
    assert_eq!(space.unmap_batch(context, &mut cursor, || false), Some(Ok(None)));
    assert_eq!(
        frames.root_usage(context).charged_bytes,
        before_prune - PRIVATE_PAGE_TABLE_CHARGE,
    );
    assert!(space.translate(context, address(3)).is_some());
    let mut completed = None;
    for _ in 3..pages {
        completed = space
            .unmap_batch(context, &mut cursor, || false)
            .unwrap()
            .unwrap();
        if completed.is_some() {
            break;
        }
    }
    assert_eq!(completed, Some(pages));
    assert!(space.translate(context, address(pages - 1)).is_none());
    assert!(space.translate(context, address(pages)).is_some());
    if mvcos {
        assert!(probe(context, &space, 2).is_err());
        assert!(probe(context, &space, 3).is_err());
        probe(context, &space, pages).unwrap();
    }
    space.unmap(context, address(pages)).unwrap();

    let baseline = frames.root_usage(context);
    let range = VirtRange::from_start_len(first_va, PAGE_SIZE).unwrap();
    space.map_region(context, first_va, &owner, Permissions::ReadOnly).unwrap();
    let mut initial = space.begin_unmap(range).unwrap();
    assert_eq!(space.unmap_batch(context, &mut initial, || true), Some(Ok(None)));
    assert_eq!(
        frames.root_usage(context).charged_bytes,
        baseline.charged_bytes + PRIVATE_PAGE_TABLE_CHARGE,
    );

    // A new request can reclaim the table after the first one is abandoned.
    let mut retry = space.begin_unmap(range).unwrap();
    assert_eq!(space.unmap_batch(context, &mut retry, || false), Some(Ok(None)));
    assert_eq!(
        space.unmap_batch(context, &mut retry, || false),
        Some(Ok(Some(0)))
    );
    assert_eq!(frames.root_usage(context), baseline);

    space.map_region(context, first_va, &owner, Permissions::ReadOnly).unwrap();
    let mut remapped = space.begin_unmap(range).unwrap();
    assert_eq!(space.unmap_batch(context, &mut remapped, || true), Some(Ok(None)));
    space.map_region(context, first_va, &owner, Permissions::ReadOnly).unwrap();
    assert_eq!(
        space.unmap_batch(context, &mut remapped, || false),
        Some(Ok(Some(1)))
    );
    assert!(space.translate(context, first_va).is_some());
    space.unmap(context, first_va).unwrap();
    assert_eq!(frames.root_usage(context), baseline);

    let address = |index| VirtAddr::new(first_va.get() + index * PAGE_SIZE);
    let storage = frames.root_pool().allocate_page(context).unwrap();
    let mut root_lineage = Lineage::new();
    let mut revoked = root_lineage.derive(context, &storage, None).unwrap();
    let sibling = root_lineage.derive(context, &storage, None).unwrap();
    let binding = revoked.derive(context, &storage, None).unwrap();
    let usage = frames.root_usage(context);
    let direct = dat.boot_mapping(context, alias);
    let mut reached_commit = false;
    assert_eq!(
        space.map_fault_page(
            context,
            first_va,
            &owner,
            owner.get().physical(),
            &sibling,
            Permissions::ReadExecute,
            |held, leaf| {
                reached_commit = true;
                leaf.publish_if(held, || Err(StatusCode::FAULT_CLOSED))
            },
        ),
        Err(StatusCode::FAULT_CLOSED),
    );
    assert!(reached_commit);
    assert!(space.translate(context, first_va).is_none());
    assert_eq!(dat.boot_mapping(context, alias), direct);
    assert_eq!(frames.root_usage(context), usage);

    for (index, lineage) in [(0, &binding), (1, &sibling)] {
        space
            .map_authorized_region(
                context,
                address(index),
                &owner,
                lineage,
                Permissions::ReadExecute,
            )
            .unwrap();
    }
    let mut data = [0];
    if mvcos {
        space
            .reference()
            .get()
            .copy_from_user(context, &mut data, address(0))
            .unwrap();
    }
    let epoch = revoked.begin_revocation(context).unwrap();
    assert_eq!(
        space.map_authorized_region(
            context,
            address(2),
            &owner,
            &binding,
            Permissions::ReadExecute
        ),
        Err(DatError::Revoked),
    );
    binding.release(context);
    assert_eq!(
        revoked.complete_revocation(context, epoch),
        Err(affine_uf::status::StatusCode::BUSY)
    );
    assert_eq!(revoked.sweep(context, epoch), Ok(SweepStep::Continue));
    assert_eq!(revoked.sweep(context, epoch), Ok(SweepStep::Retained));
    assert!(revoked.detach_use(context, epoch));
    assert!(!revoked.detach_use(context, epoch));
    assert!(space.translate(context, address(1)).is_some());
    if mvcos {
        let space = space.reference().get();
        assert_eq!(
            space.copy_from_user(context, &mut data, address(0)),
            Err(UserCopyError::Fault {
                address: address(0),
                copied: 0,
                cause: AccessFault::Translation,
            })
        );
        space
            .copy_from_user(context, &mut data, address(1))
            .unwrap();
    }
    revoked.complete_revocation(context, epoch).unwrap();
    sibling.release(context);
    revoked.release(context);
    root_lineage.release(context);
    unsafe { storage.release(context) };

    let before_retirement = frames.root_usage(context);
    let mut retirement = space.retire().unwrap();
    assert_eq!(frames.root_usage(context), before_retirement);
    assert_eq!(retirement.step(context, false), SpaceRetirementStep::Invalidated);
    assert_eq!(frames.root_usage(context), before_retirement);
    assert!(!dat.boot_mapping(context, alias).unwrap().writable);
    while retirement.step(context, false) != SpaceRetirementStep::Complete {}
    retirement.finish(context);

    assert_eq!(dat.boot_mapping(context, alias), Some(initial_alias));
    let mut region = owner.try_unwrap(context).ok().unwrap();
    assert_eq!(frames.root_usage(context), initial_pool);
    dat.initialize_region_page(&mut region, &[0x3c]).unwrap();
    region
}

fn rodata_fetch_is_protected() -> bool {
    let protected: u32;
    // The read-only page contains a return instruction. Reaching the
    // instruction after BASR means the fetch was allowed. Warm the data
    // translation first. The PoP permits an ILC of 1, 2, or 3 on a fetch fault.
    unsafe {
        asm!(
            "lhi {protected},1",
            "larl {target},2f",
            "llgh {data},0({target})",
            "basr %r14,{target}",
            "lhi {protected},0",
            "3:",
            ".pushsection .rodata,\"a\"",
            ".balign 2",
            "2: br %r14",
            ".skip 6",
            ".popsection",
            fixup::entry!("2b+2", "3b", "4"),
            fixup::entry!("2b+4", "3b", "4"),
            fixup::entry!("2b+6", "3b", "4"),
            protected = out(reg) protected,
            target = out(reg_addr) _,
            data = out(reg) _,
            out("r14") _,
            options(nostack),
        );
    }
    protected != 0
}
