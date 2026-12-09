// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

use super::{CONTROL_PROGRAM, ENTRY, MANAGE_QUERY, exit, map_program, registers, start};
use crate::{
    hal::zarch::cpu::clock::TimingFacilities,
    mm::{boot::PAGE_SIZE, dat::Dat, frames::FrameAllocator},
    sync::KernelContext,
    sys::{
        objects::{ObjectSpace, ThreadTarget, close_thread},
        scheduler::Scheduler,
    },
};
use affine_uf::{
    object::{CSpaceSize, Rights},
    status::StatusCode,
    syscall::{CAP_MOVE, CSPACE_GROW, THREAD_KILL},
    thread::ThreadExit,
};

const TARGET: u32 = 4096;

#[derive(Clone, Copy, Eq, PartialEq)]
enum Interleave {
    Observe,
    Grow,
    Move,
    Kill,
}

#[inline(never)]
pub(super) fn run(context: &mut KernelContext<'_>, frames: &FrameAllocator<'_>, dat: &Dat) {
    let baseline = frames.root_usage(context);
    for (pages, interleave, expected) in [
        (256, Interleave::Observe, StatusCode::OK),
        (256, Interleave::Grow, StatusCode::OK),
        (256, Interleave::Move, StatusCode::INVALID_HANDLE),
        (48, Interleave::Observe, StatusCode::OUT_OF_POOL),
        (256, Interleave::Kill, StatusCode::INVALID_HANDLE),
    ] {
        check(context, frames, dat, pages, interleave, expected);
        assert_eq!(frames.root_usage(context), baseline);
    }
}

fn check<'a, 'ipl>(
    context: &mut KernelContext<'_>,
    frames: &'a FrameAllocator<'ipl>,
    dat: &'a Dat,
    pages: u64,
    interleave: Interleave,
    expected: StatusCode,
) {
    let cpu = context.cpu().logical_id;
    let timing = TimingFacilities::detect(&context.cpu().facilities);
    let (manager, funding) =
        ObjectSpace::bootstrap(context, frames.root_pool(), dat, 12, 12).unwrap();
    let mut access = manager.access();
    let pool = access
        .pool_split(context, funding, pages * PAGE_SIZE, 1, MANAGE_QUERY)
        .unwrap();
    let target = access
        .create_cspace(
            context,
            pool,
            2,
            MANAGE_QUERY,
            CSpaceSize {
                initial: 1,
                maximum: TARGET,
            },
        )
        .unwrap();
    let table = access
        .create_cspace(
            context,
            funding,
            3,
            MANAGE_QUERY,
            CSpaceSize {
                initial: 3,
                maximum: 3,
            },
        )
        .unwrap();
    let source = access
        .create_port(context, funding, 4, Rights::READ, 0)
        .unwrap();
    let source = access
        .move_cap(context, source, None, Some(table), 0)
        .unwrap();
    let target = access
        .move_cap(context, target, None, Some(table), 1)
        .unwrap();
    let code = access
        .create_space(context, funding, 4, MANAGE_QUERY)
        .unwrap();
    map_program(
        context,
        frames,
        dat,
        access.managed_space(code).unwrap().exclusive().unwrap(),
        ENTRY,
        CONTROL_PROGRAM,
    );
    let task = access
        .create_task(context, funding, code, table, 5, MANAGE_QUERY)
        .unwrap();
    let mut budget = |index, priority| {
        let budget = access
            .create_budget(context, funding, index, MANAGE_QUERY)
            .unwrap();
        access
            .configure_budget(context, budget, cpu, 1_000_000_000, 1_000_000_000, priority)
            .unwrap();
        budget
    };
    let grow_budget = budget(6, 3);
    let peer_budget = budget(7, 4);
    drop(access);
    let usage =
        |context: &mut KernelContext<'_>| manager.access().pool_usage(context, pool).unwrap();
    let before = usage(context);

    let mut scheduler = Scheduler::new(cpu, frames);
    let grower = start(
        context,
        &manager,
        &mut scheduler,
        funding,
        8,
        ThreadTarget::Shared(task),
        grow_budget,
        registers(
            ENTRY,
            3,
            [target.raw(), CSPACE_GROW, u64::from(TARGET), 0, 0],
        ),
    );
    while usage(context).charged_bytes <= before.charged_bytes + PAGE_SIZE {
        let dispatch = scheduler.step(context, &timing).unwrap().unwrap();
        assert_eq!(dispatch.thread, grower.incarnation);
        assert!(!matches!(
            dispatch.event,
            crate::hal::zarch::cpu::user::Event::Exit(_)
        ));
    }
    let staged = usage(context);
    let inspect = |target| [source.raw(), CAP_MOVE, 0, target, u64::from(TARGET - 1)];
    let peer = start(
        context,
        &manager,
        &mut scheduler,
        funding,
        9,
        ThreadTarget::Shared(task),
        peer_budget,
        registers(ENTRY, 4, inspect(target.raw())),
    );
    assert_eq!(
        exit(context, &mut scheduler, &timing, peer.incarnation),
        u64::from(StatusCode::INVALID_HANDLE.raw())
    );
    assert_eq!(usage(context), staged);
    close_thread(context, peer.reference);
    manager.access().close(context, peer.handle).unwrap();

    let inspect_target = match interleave {
        Interleave::Grow | Interleave::Move => {
            let args = if interleave == Interleave::Grow {
                [target.raw(), CSPACE_GROW, u64::from(TARGET), 0, 0]
            } else {
                [target.raw(), CAP_MOVE, 0, 0, 2]
            };
            let peer = start(
                context,
                &manager,
                &mut scheduler,
                funding,
                9,
                ThreadTarget::Shared(task),
                peer_budget,
                registers(ENTRY, 4, args),
            );
            assert_eq!(exit(context, &mut scheduler, &timing, peer.incarnation), 0);
            close_thread(context, peer.reference);
            if interleave == Interleave::Grow {
                assert!(usage(context).charged_bytes > staged.charged_bytes);
                target.raw()
            } else {
                // This was the first use of slot 2.
                affine_uf::object::Handle::new(2, 1).raw()
            }
        }
        _ => target.raw(),
    };

    if interleave == Interleave::Kill {
        let table = manager
            .access()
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
        let victim = manager
            .access()
            .move_cap(context, grower.handle, None, Some(table), 0)
            .unwrap();
        let killer = start(
            context,
            &manager,
            &mut scheduler,
            funding,
            11,
            ThreadTarget::Private {
                space: code,
                cspace: table,
            },
            peer_budget,
            registers(ENTRY, 4, [victim.raw(), THREAD_KILL, 0, 0, 0]),
        );
        assert_eq!(
            exit(context, &mut scheduler, &timing, killer.incarnation),
            0
        );
        close_thread(context, killer.reference);
        assert!(scheduler.step(context, &timing).unwrap().is_none());
        assert_eq!(
            grower.reference.get().exit_info(context),
            Ok(ThreadExit::Killed.words())
        );
    } else {
        assert_eq!(
            exit(context, &mut scheduler, &timing, grower.incarnation),
            u64::from(expected.raw())
        );
    }
    if expected != StatusCode::OK {
        assert_eq!(usage(context), before);
    } else {
        assert!(usage(context).charged_bytes > staged.charged_bytes);
    }
    close_thread(context, grower.reference);

    assert!(scheduler.step(context, &timing).unwrap().is_none());
    let peer = start(
        context,
        &manager,
        &mut scheduler,
        funding,
        10,
        ThreadTarget::Shared(task),
        peer_budget,
        registers(ENTRY, 4, inspect(inspect_target)),
    );
    let status = if expected == StatusCode::OK {
        StatusCode::OK
    } else {
        StatusCode::INVALID_HANDLE
    };
    assert_eq!(
        exit(context, &mut scheduler, &timing, peer.incarnation),
        u64::from(status.raw())
    );
    close_thread(context, peer.reference);
    manager.destroy(context);
    assert!(scheduler.step(context, &timing).unwrap().is_none());
    scheduler.destroy(context);
}
