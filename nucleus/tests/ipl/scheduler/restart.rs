// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

use super::{
    ENTRY, budget_timing, map_program, scheduler_revoked_wait_end, scheduler_revoked_wait_start,
    scheduler_stop_resume_end, scheduler_stop_resume_start, scheduler_unmap_end,
    scheduler_unmap_start,
};
use crate::{
    hal::zarch::cpu::{clock::TimingFacilities, user::Event},
    mm::{
        boot::PAGE_SIZE,
        dat::{Dat, PRIVATE_PAGE_TABLE_CHARGE, Permissions, SpaceRef, UNMAP_BATCH_STEPS},
        frames::FrameAllocator,
        lineage::{REVOCATION_BATCH, Revocation, RevocationStep},
        region::{RegionRef, RootRegions},
    },
    sync::KernelContext,
    sys::{
        objects::{ObjectSpace, ThreadRef, ThreadTarget, close_thread},
        scheduler::{Dispatch, Scheduler},
    },
};
use affine_uf::{
    address::VirtAddr,
    object::{CSpaceSize, Handle, Rights},
    status::StatusCode,
    syscall::{CAP_REVOKE, OBJ_CLOSE, OBJ_INFO, SPACE_UNMAP, THREAD_KILL, THREAD_YIELD},
    thread::{InitialRegisters, ThreadExit, ThreadState},
};

const CONTROL_ENTRY: VirtAddr = VirtAddr::new(ENTRY.get() + PAGE_SIZE);
const BASE: u64 = 0x0020_0000;
const PAGES: u64 = UNMAP_BATCH_STEPS + REVOCATION_BATCH + 2;
const MANAGE_QUERY: Rights = Rights::MANAGE.union(Rights::QUERY);
const EXECUTE: Rights = Rights::READ.union(Rights::EXEC);
const CONTROL_PROGRAM: [*const u8; 2] = [
    &raw const scheduler_revoked_wait_start,
    &raw const scheduler_revoked_wait_end,
];

mod close;
mod growth;

use budget_timing::RemotePurge;

#[inline(never)]
pub(in crate::ipl_tests) fn run<'a, 'ipl>(
    context: &mut KernelContext<'_>,
    frames: &'a FrameAllocator<'ipl>,
    dat: &'a Dat,
    roots: &mut RootRegions<'_>,
) {
    let baseline = frames.root_usage(context);
    for revoke in [false, true] {
        roots.with_test_page(|mut region| {
            dat.initialize_region_page(&mut region, &[]).unwrap();
            let backing = region.share(context, &frames.root_pool()).ok().unwrap();
            check_interrupted_operation(context, frames, dat, &backing, revoke);
            (backing.try_unwrap(context).ok().unwrap(), ())
        });
        assert_eq!(frames.root_usage(context), baseline);
    }
    check_orphaned_epoch(context, frames, dat);
    assert_eq!(frames.root_usage(context), baseline);
    for operation in RemotePurge::CASES {
        roots.with_test_page(|mut region| {
            dat.initialize_region_page(&mut region, &[]).unwrap();
            let backing = region.share(context, &frames.root_pool()).ok().unwrap();
            check_remote_space_edit(context, frames, dat, &backing, operation);
            (backing.try_unwrap(context).ok().unwrap(), ())
        });
        assert_eq!(frames.root_usage(context), baseline);
    }
    close::run(context, frames, dat);
    growth::run(context, frames, dat);
}

#[inline(never)]
fn check_remote_space_edit<'a, 'ipl>(
    context: &mut KernelContext<'_>,
    frames: &'a FrameAllocator<'ipl>,
    dat: &'a Dat,
    backing: &RegionRef<'a, 'ipl>,
    operation: RemotePurge,
) {
    let cpu = context.cpu().logical_id;
    let timing = TimingFacilities::detect(&context.cpu().facilities);
    let (manager, funding) =
        ObjectSpace::bootstrap(context, frames.root_pool(), dat, 14, 14).unwrap();
    let mut access = manager.access();
    let successor = matches!(
        operation,
        RemotePurge::Revoke {
            successor: true,
            ..
        }
    );
    let target_pool = if matches!(
        operation,
        RemotePurge::Revoke {
            successor: false,
            ..
        }
    ) {
        // Space object, four upper tables, one private page table and
        // the mapping-use slab consume the entire Pool.
        let quota = (1 + 4 * 4 + 1) * PAGE_SIZE + PRIVATE_PAGE_TABLE_CHARGE;
        access
            .pool_split(context, funding, quota, 1, MANAGE_QUERY)
            .unwrap()
    } else {
        funding
    };
    let target_slot = if target_pool == funding { 1 } else { 10 };
    let target = access
        .create_space(context, target_pool, target_slot, MANAGE_QUERY)
        .unwrap();
    let code = access
        .create_space(context, funding, 2, MANAGE_QUERY)
        .unwrap();
    map_program(
        context,
        frames,
        dat,
        access.managed_space(code).unwrap().exclusive().unwrap(),
        ENTRY,
        CONTROL_PROGRAM,
    );
    let stop_unmap = matches!(operation, RemotePurge::Unmap { active: true });
    let kill_revoker = matches!(
        operation,
        RemotePurge::Revoke {
            active: true,
            successor: true
        }
    );
    let adjacent = VirtAddr::new(BASE + PAGE_SIZE);
    if stop_unmap {
        map_program(
            context,
            frames,
            dat,
            access.managed_space(code).unwrap().exclusive().unwrap(),
            CONTROL_ENTRY,
            [
                &raw const scheduler_stop_resume_start,
                &raw const scheduler_stop_resume_end,
            ],
        );
    }
    let edit_address = VirtAddr::new(BASE);
    let mut write_probe = None;
    let (selector, argument, authority, address) = match operation {
        RemotePurge::Close => {
            let space = access.managed_space(target).unwrap().exclusive().unwrap();
            map_program(context, frames, dat, space, ENTRY, CONTROL_PROGRAM);
            (OBJ_CLOSE, 0, target, ENTRY)
        }
        RemotePurge::Unmap { .. } => {
            access
                .managed_space(target)
                .unwrap()
                .map_region(context, edit_address, backing, Permissions::ReadOnly)
                .unwrap();
            (SPACE_UNMAP, BASE, target, edit_address)
        }
        RemotePurge::Revoke { .. } => {
            if successor {
                let space = access.managed_space(target).unwrap().exclusive().unwrap();
                map_program(context, frames, dat, space, ENTRY, CONTROL_PROGRAM);
            }
            let region = access
                .install_region(
                    12,
                    backing.try_clone().unwrap(),
                    EXECUTE | Rights::DUP | Rights::REVOKE,
                )
                .ok()
                .unwrap();
            let derived = access
                .derive_cap(context, region, 13, EXECUTE, None)
                .unwrap();
            access
                .space_map(context, target, edit_address, derived, 0, EXECUTE)
                .unwrap();
            access.close(context, derived).unwrap();
            if kill_revoker {
                access
                    .managed_space(target)
                    .unwrap()
                    .map_region(context, adjacent, backing, Permissions::ReadOnly)
                    .unwrap();
            }
            write_probe = Some(
                dat.new_space_owner(&frames.root_pool(), context, crate::mm::dat::Root::Segment)
                    .unwrap(),
            );
            (CAP_REVOKE, 0, region, edit_address)
        }
    };
    let peer = access
        .managed_space(target)
        .unwrap()
        .reference()
        .try_clone()
        .unwrap();
    let old_asce = peer.get().asce();
    let observed = (!matches!(operation, RemotePurge::Close)).then(|| peer.try_clone().unwrap());
    let table = access
        .create_cspace(
            context,
            funding,
            3,
            MANAGE_QUERY,
            CSpaceSize {
                initial: 1,
                maximum: 1,
            },
        )
        .unwrap();
    let authority = access
        .move_cap(context, authority, None, Some(table), 0)
        .unwrap();
    let task = access
        .create_task(context, funding, code, table, 4, MANAGE_QUERY)
        .unwrap();
    let runner_target = if successor {
        let cspace = access
            .create_cspace(
                context,
                funding,
                13,
                MANAGE_QUERY,
                CSpaceSize {
                    initial: 1,
                    maximum: 1,
                },
            )
            .unwrap();
        ThreadTarget::Private {
            space: target,
            cspace,
        }
    } else {
        ThreadTarget::Shared(task)
    };
    let mut budget = |slot, priority| {
        let budget = access
            .create_budget(context, funding, slot, MANAGE_QUERY)
            .unwrap();
        access
            .configure_budget(context, budget, cpu, 1_000_000_000, 1_000_000_000, priority)
            .unwrap();
        budget
    };
    let closer_budget = budget(5, 3);
    let runner_budget = budget(6, 2);
    let controller_budget = (stop_unmap || kill_revoker).then(|| budget(9, 4));
    drop(access);
    let mut scheduler = Scheduler::new(cpu, frames);
    let closer = start(
        context,
        &manager,
        &mut scheduler,
        funding,
        7,
        ThreadTarget::Shared(task),
        closer_budget,
        registers(ENTRY, 3, [authority.raw(), selector, argument, 0, 0]),
    );
    let runner = start(
        context,
        &manager,
        &mut scheduler,
        funding,
        8,
        runner_target,
        runner_budget,
        registers(ENTRY, 2, [0, THREAD_YIELD, 0, 0, 0]),
    );
    budget_timing::with_delayed_purge(context, peer, address, operation, |context, gate| {
        let charged = frames.root_usage(context);
        let mut waiting = false;
        loop {
            let dispatch = scheduler.step(context, &timing).unwrap().unwrap();
            if dispatch.thread == runner.incarnation {
                assert!(waiting);
                if dispatch.event == Event::Yield {
                    break;
                }
                assert!(matches!(
                    dispatch.event,
                    Event::Interrupted | Event::SliceExpired
                ));
            } else {
                assert_eq!(dispatch.thread, closer.incarnation);
                assert!(matches!(
                    dispatch.event,
                    Event::Interrupted | Event::Yield | Event::SliceExpired | Event::RetryContended
                ));
                waiting |= dispatch.event == Event::RetryContended;
            }
        }
        let pending_charge = frames.root_usage(context);
        let copied_bytes = if successor {
            4 * 4 * PAGE_SIZE
                + if kill_revoker {
                    PRIVATE_PAGE_TABLE_CHARGE
                } else {
                    0
                }
        } else {
            0
        };
        assert_eq!(
            pending_charge.charged_bytes,
            charged.charged_bytes + copied_bytes
        );
        assert_eq!(
            closer.reference.get().exit_info(context),
            Err(StatusCode::WOULD_BLOCK)
        );
        if let Some(space) = &observed {
            assert_eq!(space.get().mapping(context, address).is_none(), successor);
            let attached = space
                .get()
                .with_dispatch_primary(context, None, |asce, _| asce)
                .unwrap();
            if successor {
                assert_ne!(attached.unwrap(), old_asce);
                assert!(space.get().copy_from_user(context, &mut [0], ENTRY).is_ok());
            } else {
                assert_eq!(attached, None);
                assert_eq!(space.get().asce(), old_asce);
            }
            assert_eq!(
                space
                    .get()
                    .copy_from_user(context, &mut [0], address)
                    .is_err(),
                successor
            );
            if kill_revoker {
                assert!(
                    space
                        .get()
                        .copy_from_user(context, &mut [0], adjacent)
                        .is_ok()
                );
            }
        }
        if let Some(probe) = &mut write_probe {
            assert_eq!(
                probe.map_region(context, address, backing, Permissions::ReadWrite),
                Err(crate::mm::dat::DatError::MappingPermissions),
            );
            assert_eq!(frames.root_usage(context), pending_charge);
        }
        let controller = controller_budget.map(|budget| {
            let mut access = manager.access();
            let table = access
                .create_cspace(
                    context,
                    funding,
                    10,
                    MANAGE_QUERY,
                    CSpaceSize {
                        initial: 1,
                        maximum: 1,
                    },
                )
                .unwrap();
            let thread = access
                .move_cap(context, closer.handle, None, Some(table), 0)
                .unwrap();
            drop(access);
            let (entry, arguments) = if kill_revoker {
                (ENTRY, [thread.raw(), THREAD_KILL, 0, 0, 0])
            } else {
                (CONTROL_ENTRY, [thread.raw(), 0, 0, 0, 0])
            };
            start(
                context,
                &manager,
                &mut scheduler,
                funding,
                11,
                ThreadTarget::Private {
                    space: code,
                    cspace: table,
                },
                budget,
                registers(entry, 4, arguments),
            )
        });
        if let Some(controller) = &controller {
            loop {
                let dispatch = scheduler.step(context, &timing).unwrap().unwrap();
                assert_eq!(dispatch.thread, controller.incarnation);
                let state = closer.reference.get().read_snapshot(context);
                let stopped =
                    matches!(state, Ok([state, ..]) if state == ThreadState::Stopped as u64);
                let closing =
                    matches!(state, Ok([state, ..]) if state == ThreadState::Closing as u64);
                if (stop_unmap && stopped && dispatch.event == Event::Yield)
                    || (kill_revoker
                        && (closing
                            || closer.reference.get().exit_info(context)
                                == Ok(ThreadExit::Killed.words())))
                {
                    break;
                }
                assert!(
                    matches!(
                        dispatch.event,
                        Event::Interrupted | Event::SliceExpired | Event::RetryContended
                    ),
                    "controller returned {:?}",
                    dispatch.event
                );
            }
            let space = observed.as_ref().unwrap();
            assert_eq!(
                space
                    .get()
                    .with_dispatch_primary(context, None, |_, _| ())
                    .unwrap()
                    .is_some(),
                stop_unmap || successor,
            );
            assert_eq!(
                space
                    .get()
                    .copy_from_user(context, &mut [0], address)
                    .is_err(),
                successor
            );
        }
        gate.release(context);
        let mut completed = 0;
        while completed != 2 + usize::from(stop_unmap) {
            let dispatch = scheduler.step(context, &timing).unwrap().unwrap();
            if let Event::Exit(value) = dispatch.event {
                assert_eq!(value, 0);
                completed += 1;
            }
        }
        if let Some(controller) = controller {
            close_thread(context, controller.reference);
        }
        if kill_revoker {
            assert!(scheduler.step(context, &timing).unwrap().is_none());
            assert_eq!(
                closer.reference.get().exit_info(context),
                Ok(ThreadExit::Killed.words()),
            );
        }
    });
    if let Some(space) = observed {
        assert!(space.get().mapping(context, address).is_none());
        assert!(
            space
                .get()
                .copy_from_user(context, &mut [0], address)
                .is_err()
        );
        if kill_revoker {
            assert!(
                space
                    .get()
                    .copy_from_user(context, &mut [0], adjacent)
                    .is_ok()
            );
        }
        space.close(context);
    }
    if let Some(mut probe) = write_probe {
        probe
            .map_region(context, address, backing, Permissions::ReadWrite)
            .unwrap();
        probe.close(context);
    }
    close_thread(context, closer.reference);
    close_thread(context, runner.reference);
    manager.destroy(context);
    assert!(scheduler.step(context, &timing).unwrap().is_none());
    scheduler.destroy(context);
}

fn check_orphaned_epoch(context: &mut KernelContext<'_>, frames: &FrameAllocator<'_>, dat: &Dat) {
    let (objects, funding) =
        ObjectSpace::bootstrap(context, frames.root_pool(), dat, 3, 3).unwrap();
    let rights = Rights::WRITE | Rights::QUERY | Rights::DUP | Rights::REVOKE;
    let port = objects
        .access()
        .create_port(context, funding, 1, rights, 0)
        .unwrap();
    let derive = |context: &mut KernelContext<'_>| {
        objects
            .access()
            .derive_cap(context, port, 2, Rights::QUERY, None)
            .unwrap()
    };
    let old_child = derive(context);
    let branch = objects
        .access()
        .test_lineage(port)
        .unwrap()
        .admit()
        .unwrap();
    let old = Revocation::begin(context, &branch).unwrap().unwrap();
    old.orphan(context);

    // A live caller can finish an epoch while its queued work still waits.
    for _ in 0..REVOCATION_BATCH {
        if matches!(old.step(context), RevocationStep::Complete) {
            break;
        }
    }
    assert_eq!(branch.active_revocation(), None);
    assert_eq!(
        objects.access().info(context, old_child),
        Err(StatusCode::INVALID_HANDLE)
    );

    // Only one intrusive link exists per branch. The new orphan still
    // needs that queue even though the finished epoch left its node there.
    let child = derive(context);
    let next = Revocation::begin(context, &branch).unwrap().unwrap();
    next.orphan(context);
    for _ in 0..REVOCATION_BATCH {
        if !frames.service_revocation(context) {
            break;
        }
    }
    assert_eq!(branch.active_revocation(), None);
    assert_eq!(
        objects.access().info(context, child),
        Err(StatusCode::INVALID_HANDLE)
    );
    branch.release(context);
    objects.destroy(context);
}

// Keep this fixture's Scheduler off the parent frame used by close and growth.
#[inline(never)]
fn check_interrupted_operation<'a, 'ipl>(
    context: &mut KernelContext<'_>,
    frames: &'a FrameAllocator<'ipl>,
    dat: &'a Dat,
    backing: &RegionRef<'a, 'ipl>,
    revoke: bool,
) {
    let cpu = context.cpu().logical_id;
    let timing = TimingFacilities::detect(&context.cpu().facilities);
    let pool = frames.root_pool();
    let (manager, funding) =
        ObjectSpace::bootstrap(context, frames.root_pool(), dat, 12, 12).unwrap();
    let mut access = manager.access();
    let code = access
        .create_space(context, funding, 1, MANAGE_QUERY)
        .unwrap();
    let target = access
        .create_space(context, funding, 2, MANAGE_QUERY)
        .unwrap();
    let table = access
        .create_cspace(
            context,
            funding,
            3,
            MANAGE_QUERY,
            CSpaceSize {
                initial: 4,
                maximum: 4,
            },
        )
        .unwrap();
    let execution = access.managed_space(code).unwrap().exclusive().unwrap();
    map_program(
        context,
        frames,
        dat,
        execution,
        ENTRY,
        [
            &raw const scheduler_unmap_start,
            &raw const scheduler_unmap_end,
        ],
    );
    map_program(
        context,
        frames,
        dat,
        execution,
        CONTROL_ENTRY,
        CONTROL_PROGRAM,
    );

    let region = access
        .install_region(
            5,
            backing.try_clone().unwrap(),
            EXECUTE | Rights::QUERY | Rights::DUP | Rights::REVOKE,
        )
        .ok()
        .unwrap();
    let (authority, branch, descendant) = if revoke {
        let child = access
            .derive_cap(context, region, 6, EXECUTE | Rights::QUERY, None)
            .unwrap();
        (
            child,
            Some(access.test_lineage(region).unwrap().admit().unwrap()),
            Some(access.test_lineage(child).unwrap().admit().unwrap()),
        )
    } else {
        (region, None, None)
    };
    for index in 0..PAGES {
        access
            .space_map(
                context,
                target,
                VirtAddr::new(BASE + index * PAGE_SIZE),
                authority,
                0,
                EXECUTE,
            )
            .unwrap();
    }
    let observed = access
        .managed_space(target)
        .unwrap()
        .reference()
        .try_clone()
        .unwrap();
    let target = access
        .move_cap(context, target, None, Some(table), 0)
        .unwrap();
    let child = revoke.then(|| {
        access
            .move_cap(context, authority, None, Some(table), 1)
            .unwrap()
    });
    let region = access
        .move_cap(context, region, None, Some(table), 2)
        .unwrap();
    let task = access
        .create_task(context, funding, code, table, 4, MANAGE_QUERY)
        .unwrap();

    let budget = access
        .create_budget(context, funding, 7, MANAGE_QUERY)
        .unwrap();
    access
        .configure_budget(context, budget, cpu, 1_000_000_000, 1_000_000_000, 3)
        .unwrap();
    drop(access);

    let mut scheduler = Scheduler::new(cpu, frames);
    let args = [target.raw(), BASE, PAGES * PAGE_SIZE, 0, 0];
    let (entry, arguments) = if revoke {
        (CONTROL_ENTRY, [region.raw(), CAP_REVOKE, 0, 0, 0])
    } else {
        (ENTRY, args)
    };
    let member = start(
        context,
        &manager,
        &mut scheduler,
        funding,
        8,
        ThreadTarget::Shared(task),
        budget,
        registers(entry, 3, arguments),
    );
    let started = scheduler.step(context, &timing).unwrap().unwrap();
    assert_eq!(started.thread, member.incarnation);
    assert!(started.continuation_charge.is_none());
    assert_eq!(mapped(context, &observed), PAGES);
    if let (Some(branch), Some(descendant)) = (&branch, &descendant) {
        assert!(branch.active_revocation().is_some());
        assert_eq!(descendant.check_live(), Err(StatusCode::CAP_REVOKED));
        budget_timing::with_peer_edit(
            context,
            &observed,
            &[],
            VirtAddr::new(BASE),
            budget_timing::PeerUse::TemporaryCopy,
            |context, gate| {
                loop {
                    let dispatch = scheduler.step(context, &timing).unwrap().unwrap();
                    assert_eq!(dispatch.thread, member.incarnation);
                    if dispatch.event == Event::RetryContended {
                        assert!(dispatch.continuation_charge.is_some());
                        break;
                    }
                    assert!(matches!(dispatch.event, Event::Yield | Event::SliceExpired));
                }
                assert!(branch.active_revocation().is_some());
                gate.unwrap().release(context);
            },
        );
        assert_eq!(mapped(context, &observed), PAGES);
    }
    let first_batch = scheduler.step(context, &timing).unwrap().unwrap();
    assert_eq!(first_batch.thread, started.thread);
    assert!(first_batch.continuation_charge.is_some());
    let suffix = mapped(context, &observed);
    assert!((1..PAGES).contains(&suffix));

    let (controller_table, victim, controller_budget) = {
        let mut access = manager.access();
        let table = access
            .create_cspace(
                context,
                funding,
                9,
                MANAGE_QUERY,
                CSpaceSize {
                    initial: 1,
                    maximum: 1,
                },
            )
            .unwrap();
        let victim = access
            .move_cap(context, member.handle, None, Some(table), 0)
            .unwrap();
        let budget = access
            .create_budget(context, funding, 10, MANAGE_QUERY)
            .unwrap();
        access
            .configure_budget(context, budget, cpu, 1_000_000_000, 1_000_000_000, 4)
            .unwrap();
        (table, victim, budget)
    };
    let killer = start(
        context,
        &manager,
        &mut scheduler,
        funding,
        11,
        ThreadTarget::Private {
            space: code,
            cspace: controller_table,
        },
        controller_budget,
        registers(CONTROL_ENTRY, 4, [victim.raw(), THREAD_KILL, 0, 0, 0]),
    );
    let killed = scheduler.step(context, &timing).unwrap().unwrap();
    assert_eq!(killed.thread, killer.incarnation);
    assert_eq!(mapped(context, &observed), suffix);
    if let Some(descendant) = descendant {
        assert_eq!(descendant.check_live(), Err(StatusCode::CAP_REVOKED));
        descendant.release(context);
    }
    assert_eq!(
        exit(context, &mut scheduler, &timing, killer.incarnation),
        0
    );
    assert!(scheduler.step(context, &timing).unwrap().is_none());
    assert_eq!(
        member.reference.get().exit_info(context),
        Ok(ThreadExit::Killed.words())
    );
    close_thread(context, member.reference);
    close_thread(context, killer.reference);

    let mut probe = dat
        .new_space_owner(&pool, context, crate::mm::dat::Root::Segment)
        .unwrap();
    if let Some(branch) = branch {
        assert_eq!(branch.active_revocation(), None);
        assert_eq!(mapped(context, &observed), 0);
        branch.release(context);
        for (handle, status) in [
            (child.unwrap(), StatusCode::INVALID_HANDLE),
            (region, StatusCode::OK),
        ] {
            let observer = start(
                context,
                &manager,
                &mut scheduler,
                funding,
                8,
                ThreadTarget::Shared(task),
                budget,
                registers(CONTROL_ENTRY, 3, [handle.raw(), OBJ_INFO, 0, 0, 0]),
            );
            assert_eq!(
                exit(context, &mut scheduler, &timing, observer.incarnation),
                u64::from(status.raw())
            );
            assert!(scheduler.step(context, &timing).unwrap().is_none());
            close_thread(context, observer.reference);
            manager.access().close(context, observer.handle).unwrap();
        }
    } else {
        assert_eq!(mapped(context, &observed), suffix);
        for index in 0..PAGES {
            let address = VirtAddr::new(BASE + index * PAGE_SIZE);
            assert_eq!(
                observed.get().mapping(context, address).is_some(),
                index >= PAGES - suffix,
            );
        }
        assert!(matches!(
            probe.map_region(
                context,
                VirtAddr::new(BASE),
                backing,
                Permissions::ReadWrite
            ),
            Err(crate::mm::dat::DatError::MappingPermissions),
        ));
        let retry = start(
            context,
            &manager,
            &mut scheduler,
            funding,
            8,
            ThreadTarget::Shared(task),
            budget,
            registers(ENTRY, 3, args),
        );
        assert_eq!(
            exit(context, &mut scheduler, &timing, retry.incarnation),
            suffix
        );
        assert!(scheduler.step(context, &timing).unwrap().is_none());
        close_thread(context, retry.reference);
        assert_eq!(mapped(context, &observed), 0);
    }
    probe
        .map_region(
            context,
            VirtAddr::new(BASE),
            backing,
            Permissions::ReadWrite,
        )
        .unwrap();
    probe.close(context);
    observed.close(context);
    manager.destroy(context);
    assert!(scheduler.step(context, &timing).unwrap().is_none());
    scheduler.destroy(context);
}

struct Started<'a, 'ipl> {
    handle: Handle,
    incarnation: u64,
    reference: ThreadRef<'a, 'ipl>,
}

fn start<'a, 'ipl>(
    context: &mut KernelContext<'_>,
    manager: &ObjectSpace<'a, 'ipl>,
    scheduler: &mut Scheduler<'a, 'ipl>,
    funding: Handle,
    slot: u32,
    target: ThreadTarget,
    budget: Handle,
    initial: InitialRegisters,
) -> Started<'a, 'ipl> {
    let mut access = manager.access();
    let handle = access
        .create_thread(context, funding, slot, MANAGE_QUERY)
        .unwrap();
    access
        .configure_thread(context, handle, target, budget, initial, 0)
        .unwrap();
    let reference = access
        .thread_authority(handle, Rights::QUERY)
        .unwrap()
        .try_clone()
        .unwrap();
    let prepared = access.prepare_start(context, handle, || Ok(())).unwrap();
    drop(access);
    let incarnation = scheduler.accept_prepared(context, prepared);
    Started {
        handle,
        incarnation,
        reference,
    }
}

fn registers(entry: VirtAddr, priority: u8, arguments: [u64; 5]) -> InitialRegisters {
    InitialRegisters {
        entry: entry.get(),
        stack: 0,
        priority,
        arguments,
    }
}

fn mapped(context: &mut KernelContext<'_>, space: &SpaceRef<'_, '_>) -> u64 {
    (0..PAGES)
        .filter(|index| {
            space
                .get()
                .mapping(context, VirtAddr::new(BASE + index * PAGE_SIZE))
                .is_some()
        })
        .count() as u64
}

fn exit(
    context: &mut KernelContext<'_>,
    scheduler: &mut Scheduler<'_, '_>,
    timing: &TimingFacilities,
    thread: u64,
) -> u64 {
    loop {
        let Dispatch {
            thread: running,
            event,
            ..
        } = scheduler.step(context, timing).unwrap().unwrap();
        assert_eq!(running, thread);
        match event {
            Event::Exit(value) => return value,
            Event::Interrupted | Event::Yield | Event::SliceExpired => {}
            event => panic!("unexpected event: {event:?}"),
        }
    }
}
