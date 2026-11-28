// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

use crate::{
    hal::zarch::cpu::{
        clock::TimingFacilities,
        dat::Granule,
        user::{Context, Event},
    },
    mm::{
        dat::{Dat, Permissions, Root, SpaceRef},
        frames::FrameAllocator,
        lineage::SweepStep,
        region::{RegionRef, RootRegions},
    },
    sync::KernelContext,
    sys::{
        budget::{BoundBudget, Budget, Error as BudgetError},
        objects::ObjectSpace,
        scheduler::Scheduler,
    },
};
use affine_abi::{
    address::VirtAddr,
    object::Rights,
    status::StatusCode,
    syscall::{
        CAP_DROP, CAP_REVOKE, FUTEX_WAIT, OBJ_CLOSE, OBJ_INFO, PORT_RECV, SIGNAL_WAIT, THREAD_EXIT,
        THREAD_YIELD,
    },
};
use core::{arch::global_asm, slice};

unsafe extern "C" {
    static scheduler_first_start: u8;
    static scheduler_first_end: u8;
    static scheduler_second_start: u8;
    static scheduler_second_end: u8;
    static scheduler_busy_start: u8;
    static scheduler_busy_end: u8;
    static scheduler_fault_start: u8;
    static scheduler_fault_end: u8;
    static scheduler_revoked_wait_start: u8;
    static scheduler_revoked_wait_end: u8;
}

global_asm!(
    include_str!("scheduler.S"),
    yield_selector = const THREAD_YIELD,
    exit_selector = const THREAD_EXIT,
    obj_info = const OBJ_INFO,
);

const ENTRY: VirtAddr = VirtAddr::new(0x0010_0000);

fn program_space<'a, 'ipl>(
    context: &mut KernelContext<'_>,
    frames: &'a FrameAllocator<'ipl>,
    dat: &'a Dat,
    program: [*const u8; 2],
) -> SpaceRef<'a, 'ipl> {
    let [start, end] = program;
    let code = unsafe { slice::from_raw_parts(start, end.addr() - start.addr()) };
    let pool = frames.root_pool();
    let mut space = dat.new_space_ref(&pool, context, Root::Segment).unwrap();
    let mut backing = dat.allocate(frames, context, Granule::Page).unwrap();
    backing.write(0, code).unwrap();
    assert!(
        space
            .get_mut()
            .unwrap()
            .map(context, ENTRY, backing, Permissions::ReadExecute)
            .is_ok()
    );
    space
}

fn spawn<'a, 'ipl>(
    scheduler: &mut Scheduler<'a, 'ipl>,
    context: &mut KernelContext<'_>,
    frames: &'a FrameAllocator<'ipl>,
    dat: &'a Dat,
    space: SpaceRef<'a, 'ipl>,
    priority: u8,
    budget: BoundBudget<'a, 'ipl>,
) -> u64 {
    let (objects, funding) =
        ObjectSpace::bootstrap(context, frames.root_pool(), dat, 1, 16).unwrap();
    let registers = Context::new(ENTRY, VirtAddr::new(0), [funding.raw(), 0, 0, 0, 0]);
    scheduler
        .spawn(
            context,
            &frames.root_pool(),
            registers,
            space,
            objects,
            priority,
            budget,
        )
        .unwrap()
}

pub fn run<'a, 'ipl>(
    context: &mut KernelContext<'_>,
    frames: &'a FrameAllocator<'ipl>,
    dat: &'a Dat,
    roots: &mut RootRegions<'_>,
) {
    let cpu = context.cpu().logical_id;
    let timing = TimingFacilities::detect(&context.cpu().facilities);
    let baseline = frames.root_usage(context).charged_bytes;
    let mut scheduler = Scheduler::new(cpu, frames);
    let budget = |context: &mut KernelContext<'_>, quota_ns, period_ns| {
        let owner = Budget::allocate(context, &frames.root_pool()).unwrap();
        owner
            .get()
            .configure(context, cpu, quota_ns, period_ns, u8::MAX)
            .unwrap();
        let bound = Budget::bind(&owner, context, u8::MAX).unwrap();
        owner.release(context, |_, _| {});
        bound
    };
    let mut check_wait =
        |context: &mut KernelContext<'_>, selector, region: Option<&RegionRef<'a, 'ipl>>| {
            let before = frames.root_usage(context);
            let (mut objects, funding) =
                ObjectSpace::bootstrap(context, frames.root_pool(), dat, 3, 3).unwrap();
            let rights = Rights::READ | Rights::DUP;
            let root = match selector {
                PORT_RECV => objects
                    .access()
                    .create_port(context, funding, 1, rights, 0)
                    .unwrap(),
                SIGNAL_WAIT => objects
                    .access()
                    .create_signal(context, funding, 1, rights)
                    .unwrap(),
                FUTEX_WAIT => {
                    let owned = region.unwrap().try_clone().unwrap();
                    objects
                        .access()
                        .install_region(1, owned, rights)
                        .ok()
                        .unwrap()
                }
                _ => unreachable!(),
            };
            let child = objects
                .access()
                .derive_cap(context, root, 2, Rights::READ, None)
                .unwrap();
            let branch = objects
                .access()
                .test_lineage(root)
                .unwrap()
                .admit()
                .unwrap();
            let space = program_space(
                context,
                frames,
                dat,
                [
                    &raw const scheduler_revoked_wait_start,
                    &raw const scheduler_revoked_wait_end,
                ],
            );
            let registers = Context::new(ENTRY, VirtAddr::new(0), [child.raw(), selector, 0, 0, 0]);
            let bound = budget(context, 1_000_000_000, 1_000_000_000);
            let thread = scheduler
                .spawn(
                    context,
                    &frames.root_pool(),
                    registers,
                    space,
                    objects,
                    3,
                    bound,
                )
                .unwrap();
            let parked = scheduler
                .step(context, &timing)
                .unwrap_or_else(|error| {
                    crate::sys::logging::log!(error);
                    panic!("SCHEDULER STEP FAILED")
                })
                .unwrap_or_else(|| panic!("SCHEDULER STEP RETURNED NO DISPATCH"));
            assert_eq!(parked.thread, thread);
            assert!(matches!(
                parked.event,
                Event::Port { .. } | Event::FutexWait { .. }
            ));
            let epoch = branch.begin_revocation(context).unwrap();
            assert!(matches!(
                branch.sweep(context, epoch),
                Ok(SweepStep::Installed(_))
            ));
            assert!(branch.detach_use(context, epoch));
            let exited = scheduler.step(context, &timing).unwrap().unwrap();
            assert_eq!(exited.thread, thread);
            assert_eq!(
                exited.event,
                Event::Exit(u64::from(StatusCode::CAP_REVOKED.raw()))
            );
            branch.complete_revocation(context, epoch).unwrap();
            branch.release(context);
            assert_eq!(frames.root_usage(context), before);
        };
    check_wait(context, PORT_RECV, None);
    check_wait(context, SIGNAL_WAIT, None);
    roots.with_test_page(|mut region| {
        dat.initialize_region_page(&mut region, &[]).unwrap();
        let owner = region.share(context, &frames.root_pool()).ok().unwrap();
        check_wait(context, FUTEX_WAIT, Some(&owner));
        owner.try_unwrap(context).ok().unwrap()
    });

    for selector in [CAP_REVOKE, CAP_DROP, OBJ_CLOSE] {
        let pool = frames.root_pool();
        let (mut objects, funding) =
            ObjectSpace::bootstrap(context, frames.root_pool(), dat, 4, 4).unwrap();
        let rights = Rights::READ | Rights::DUP | Rights::REVOKE;
        let port = objects
            .access()
            .create_port(context, funding, 1, rights, 0)
            .unwrap();
        let descendant = objects
            .access()
            .derive_cap(context, port, 2, Rights::READ, None)
            .unwrap();
        let signal = objects
            .access()
            .create_signal(context, funding, 3, Rights::MANAGE)
            .unwrap();
        let (outside, branch) = {
            let access = objects.access();
            let outside = access
                .signal(signal, Rights::MANAGE)
                .unwrap()
                .try_clone()
                .unwrap();
            let branch = access.test_lineage(port).unwrap().admit().unwrap();
            (outside, branch)
        };
        let code = program_space(
            context,
            frames,
            dat,
            [
                &raw const scheduler_revoked_wait_start,
                &raw const scheduler_revoked_wait_end,
            ],
        );
        // Bind through a descendant, then let the Signal outlive the revoker.
        objects
            .access()
            .bind_signal(context, signal, descendant, 0, &timing)
            .unwrap();
        objects.access().close(context, descendant).unwrap();
        if selector != CAP_REVOKE {
            branch.begin_revocation(context).unwrap();
        }
        let registers = Context::new(ENTRY, VirtAddr::new(0), [port.raw(), selector, 0, 0, 0]);
        let bound = budget(context, 1_000_000_000, 1_000_000_000);
        let mut revoker = Scheduler::new(cpu, frames);
        let caller = revoker
            .spawn(context, &pool, registers, code, objects, 3, bound)
            .unwrap();
        let entry = revoker.step(context, &timing).unwrap().unwrap();
        assert_eq!(entry.thread, caller);
        assert!(matches!(entry.event, Event::Yield));
        assert!(branch.active_revocation().is_some());
        if selector == CAP_REVOKE {
            revoker.destroy(context);
            for _ in 0..4 {
                if !frames.service_revocation(context) {
                    break;
                }
            }
        } else {
            let exit = (0..4)
                .map(|_| revoker.step(context, &timing).unwrap().unwrap())
                .find(|dispatch| matches!(dispatch.event, Event::Exit(_)))
                .unwrap();
            assert_eq!(exit.thread, caller);
            assert_eq!(exit.event, Event::Exit(0));
        }
        assert_eq!(branch.active_revocation(), None);
        outside.close(context);
        branch.release(context);
        assert_eq!(frames.root_usage(context).charged_bytes, baseline);
    }

    let owner = Budget::allocate(context, &frames.root_pool()).unwrap();
    assert!(matches!(
        Budget::bind(&owner, context, 0),
        Err(BudgetError::Unconfigured)
    ));
    for (quota, period) in [(0, 1), (2, 1)] {
        assert_eq!(
            owner.get().configure(context, cpu, quota, period, 3),
            Err(BudgetError::Invalid)
        );
    }
    owner.get().configure(context, cpu, 50, 100, 3).unwrap();
    assert!(matches!(
        Budget::bind(&owner, context, 4),
        Err(BudgetError::Priority)
    ));
    let mut bound = Budget::bind(&owner, context, 3).unwrap();
    assert!(matches!(
        Budget::bind(&owner, context, 3),
        Err(BudgetError::Busy)
    ));
    let quota = bound.available();
    bound.charge(quota + 3);
    bound.release(context);
    let mut rebound = Budget::bind(&owner, context, 3).unwrap();
    let eligible_at = rebound.eligible_at();
    rebound.replenish(eligible_at);
    assert_eq!(rebound.available(), quota - 3);
    rebound.release(context);
    owner.release(context, |_, _| {});

    let first_space = program_space(
        context,
        frames,
        dat,
        [
            &raw const scheduler_first_start,
            &raw const scheduler_first_end,
        ],
    );
    let first_budget = budget(context, 1_000_000_000, 1_000_000_000);
    let first = spawn(
        &mut scheduler,
        context,
        frames,
        dat,
        first_space,
        3,
        first_budget,
    );
    let second_space = program_space(
        context,
        frames,
        dat,
        [
            &raw const scheduler_second_start,
            &raw const scheduler_second_end,
        ],
    );
    let second_budget = budget(context, 1_000_000_000, 1_000_000_000);
    let second = spawn(
        &mut scheduler,
        context,
        frames,
        dat,
        second_space,
        3,
        second_budget,
    );
    let fault_space = program_space(
        context,
        frames,
        dat,
        [
            &raw const scheduler_fault_start,
            &raw const scheduler_fault_end,
        ],
    );
    let fault_budget = budget(context, 1_000_000_000, 1_000_000_000);
    let fault = spawn(
        &mut scheduler,
        context,
        frames,
        dat,
        fault_space,
        u8::MAX,
        fault_budget,
    );

    let mut observed = [(0, Event::Interrupted); 5];
    for slot in &mut observed {
        let dispatch = loop {
            let dispatch = scheduler.step(context, &timing).unwrap().unwrap();
            if !matches!(dispatch.event, Event::SliceExpired | Event::Interrupted) {
                break dispatch;
            }
        };
        *slot = (dispatch.thread, dispatch.event);
    }
    assert_eq!(observed[0].0, fault);
    assert!(matches!(observed[0].1, Event::Fault(fault) if fault.interruption as u16 == 1));
    assert_eq!(
        observed[1..],
        [
            (first, Event::Yield),
            (second, Event::Yield),
            (first, Event::Exit(1)),
            (second, Event::Exit(2)),
        ]
    );
    assert!(scheduler.step(context, &timing).unwrap().is_none());
    assert!(matches!(scheduler.fault(fault), Some((code, 0x0010_0002)) if code as u16 == 1));

    let creator = program_space(
        context,
        frames,
        dat,
        [
            &raw const scheduler_first_start,
            &raw const scheduler_first_end,
        ],
    );
    let first_budget = budget(context, 1_000_000_000, 1_000_000_000);
    let first = spawn(
        &mut scheduler,
        context,
        frames,
        dat,
        creator.try_clone().unwrap(),
        3,
        first_budget,
    );
    let second_budget = budget(context, 1_000_000_000, 1_000_000_000);
    let second = spawn(
        &mut scheduler,
        context,
        frames,
        dat,
        creator.try_clone().unwrap(),
        3,
        second_budget,
    );
    creator.close(context);
    let expected = [
        (first, Event::Yield),
        (second, Event::Yield),
        (first, Event::Exit(1)),
        (second, Event::Exit(1)),
    ];
    for (thread, event) in expected {
        loop {
            let dispatch = scheduler.step(context, &timing).unwrap().unwrap();
            if !matches!(dispatch.event, Event::SliceExpired | Event::Interrupted) {
                assert_eq!((dispatch.thread, dispatch.event), (thread, event));
                break;
            }
        }
    }

    let busy = [20_000_000, 37_000_000].map(|period| {
        let space = program_space(
            context,
            frames,
            dat,
            [
                &raw const scheduler_busy_start,
                &raw const scheduler_busy_end,
            ],
        );
        let budget = budget(context, 500_000, period);
        spawn(&mut scheduler, context, frames, dat, space, 0, budget)
    });
    let mut exhausted = [0; 2];
    for _ in 0..64 {
        let dispatch = scheduler.step(context, &timing).unwrap().unwrap();
        let index = busy
            .iter()
            .position(|&thread| thread == dispatch.thread)
            .unwrap();
        assert_eq!(dispatch.event, Event::SliceExpired);
        exhausted[index] += usize::from(dispatch.exhausted);
        if exhausted.iter().all(|&count| count >= 2) {
            break;
        }
    }
    assert!(
        exhausted.iter().all(|&count| count >= 2),
        "EACH BUDGET MUST EXHAUST AND REPLENISH"
    );
    scheduler.destroy(context);
    assert_eq!(frames.root_usage(context).charged_bytes, baseline);
}
