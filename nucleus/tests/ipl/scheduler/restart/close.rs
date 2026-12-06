// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

use super::{CONTROL_PROGRAM, MANAGE_QUERY, exit, map_program, registers, start};
use crate::{
    hal::zarch::cpu::{clock::TimingFacilities, user::Event},
    mm::{dat::Dat, frames::FrameAllocator},
    sync::KernelContext,
    sys::{
        objects::{ObjectSpace, ThreadTarget, close_thread},
        scheduler::Scheduler,
    },
};
use affine_abi::{
    address::VirtAddr,
    object::{CSpaceSize, Handle, Rights},
    status::StatusCode,
    syscall::{CAP_DROP, OBJ_CLOSE, OBJ_INFO, THREAD_KILL},
    thread::{ThreadExit, ThreadState},
};

const ENTRY: VirtAddr = super::ENTRY;
const SLOTS: u32 = 128;

#[inline(never)]
pub(super) fn run<'a, 'ipl>(
    context: &mut KernelContext<'_>,
    frames: &'a FrameAllocator<'ipl>,
    dat: &'a Dat,
) {
    let baseline = frames.root_usage(context);
    for selector in [OBJ_CLOSE, CAP_DROP] {
        check(context, frames, dat, selector);
        assert_eq!(frames.root_usage(context), baseline);
    }
}

fn cspace(
    context: &mut KernelContext<'_>,
    objects: &ObjectSpace<'_, '_>,
    funding: Handle,
    index: u32,
    slots: u32,
) -> Handle {
    objects
        .access()
        .create_cspace(
            context,
            funding,
            index,
            MANAGE_QUERY,
            CSpaceSize {
                initial: slots,
                maximum: slots,
            },
        )
        .unwrap()
}

fn check<'a, 'ipl>(
    context: &mut KernelContext<'_>,
    frames: &'a FrameAllocator<'ipl>,
    dat: &'a Dat,
    selector: u64,
) {
    let cpu = context.cpu().logical_id;
    let timing = TimingFacilities::detect(&context.cpu().facilities);
    let (manager, funding) =
        ObjectSpace::bootstrap(context, frames.root_pool(), dat, 13, 13).unwrap();
    let table = cspace(context, &manager, funding, 1, 1);
    let work_pool = manager
        .access()
        .pool_split(context, funding, 1024 * 1024, 2, MANAGE_QUERY)
        .unwrap();
    let baseline = manager.access().pool_usage(context, work_pool).unwrap();
    let closing = cspace(context, &manager, work_pool, 3, SLOTS);
    let code = {
        let mut access = manager.access();
        for slot in (1..SLOTS).step_by(7) {
            let port = access
                .create_port(context, work_pool, 4, Rights::READ, 0)
                .unwrap();
            access
                .move_cap(context, port, None, Some(closing), slot)
                .unwrap();
        }
        let code = access
            .create_space(context, funding, 5, MANAGE_QUERY)
            .unwrap();
        map_program(
            context,
            frames,
            dat,
            access.managed_space(code).unwrap().exclusive().unwrap(),
            ENTRY,
            CONTROL_PROGRAM,
        );
        code
    };
    let charged = manager.access().pool_usage(context, work_pool).unwrap();
    let (target, task, closer_budget, peer_budget) = {
        let mut access = manager.access();
        let target = access
            .move_cap(context, closing, None, Some(table), 0)
            .unwrap();
        let task = access
            .create_task(context, funding, code, table, 6, MANAGE_QUERY)
            .unwrap();
        let closer = access
            .create_budget(context, funding, 7, MANAGE_QUERY)
            .unwrap();
        let peer = access
            .create_budget(context, funding, 8, MANAGE_QUERY)
            .unwrap();
        for (handle, priority) in [(closer, 3), (peer, 4)] {
            access
                .configure_budget(context, handle, cpu, 1_000_000_000, 1_000_000_000, priority)
                .unwrap();
        }
        (target, task, closer, peer)
    };
    let mut scheduler = Scheduler::new(cpu, frames);
    let closer = start(
        context,
        &manager,
        &mut scheduler,
        funding,
        9,
        ThreadTarget::Shared(task),
        closer_budget,
        registers(ENTRY, 3, [target.raw(), selector, 0, 0, 0]),
    );
    loop {
        let dispatch = scheduler.step(context, &timing).unwrap().unwrap();
        assert_eq!(dispatch.thread, closer.incarnation);
        assert!(dispatch.continuation_charge.is_none());
        if dispatch.event == Event::Yield {
            break;
        }
        assert!(matches!(
            dispatch.event,
            Event::SliceExpired | Event::Interrupted
        ));
    }
    assert_eq!(
        manager.access().pool_usage(context, work_pool).unwrap(),
        charged
    );

    let batch = scheduler.step(context, &timing).unwrap().unwrap();
    assert_eq!(batch.thread, closer.incarnation);
    assert!(batch.continuation_charge.is_some());
    let partial = manager.access().pool_usage(context, work_pool).unwrap();
    assert!(partial.charged_bytes > baseline.charged_bytes);

    let peer = start(
        context,
        &manager,
        &mut scheduler,
        funding,
        10,
        ThreadTarget::Shared(task),
        peer_budget,
        registers(ENTRY, 4, [target.raw(), OBJ_INFO, 0, 0, 0]),
    );
    assert_eq!(
        exit(context, &mut scheduler, &timing, peer.incarnation),
        u64::from(StatusCode::INVALID_HANDLE.raw()),
    );
    assert_eq!(
        manager.access().pool_usage(context, work_pool).unwrap(),
        partial
    );
    close_thread(context, peer.reference);

    if selector == OBJ_CLOSE {
        assert_eq!(
            exit(context, &mut scheduler, &timing, closer.incarnation),
            0
        );
        assert_eq!(
            manager.access().pool_usage(context, work_pool).unwrap(),
            baseline
        );
    } else {
        let table = cspace(context, &manager, funding, 11, 1);
        let victim = manager
            .access()
            .move_cap(context, closer.handle, None, Some(table), 0)
            .unwrap();
        let killer = start(
            context,
            &manager,
            &mut scheduler,
            funding,
            12,
            ThreadTarget::Private {
                space: code,
                cspace: table,
            },
            peer_budget,
            registers(ENTRY, 4, [victim.raw(), THREAD_KILL, 0, 0, 0]),
        );
        loop {
            let dispatch = scheduler.step(context, &timing).unwrap().unwrap();
            assert_eq!(dispatch.thread, killer.incarnation);
            if closer.reference.get().read_snapshot(context).unwrap()[0]
                == ThreadState::Closing as u64
            {
                break;
            }
            assert!(matches!(
                dispatch.event,
                Event::Interrupted | Event::SliceExpired
            ));
        }
        assert_eq!(
            manager.access().pool_usage(context, work_pool).unwrap(),
            partial
        );
        assert_eq!(
            exit(context, &mut scheduler, &timing, killer.incarnation),
            0
        );
        assert!(scheduler.step(context, &timing).unwrap().is_none());
        assert_eq!(
            manager.access().pool_usage(context, work_pool).unwrap(),
            baseline
        );
        assert_eq!(
            closer.reference.get().exit_info(context),
            Ok(ThreadExit::Killed.words())
        );
        close_thread(context, killer.reference);
    }
    assert!(scheduler.step(context, &timing).unwrap().is_none());
    close_thread(context, closer.reference);
    manager.destroy(context);
    assert!(scheduler.step(context, &timing).unwrap().is_none());
    scheduler.destroy(context);
}
