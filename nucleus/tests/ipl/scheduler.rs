// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

use crate::{
    hal::zarch::cpu::{
        clock::TimingFacilities,
        dat::Granule,
        facility::Facility,
        user::{Context, Event, PortOperation},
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
        logging::log,
        objects::ObjectSpace,
        scheduler::Scheduler,
    },
};
use affine_abi::{
    address::VirtAddr,
    object::Rights,
    status::StatusCode,
    syscall::{
        CAP_DROP, CAP_REVOKE, FUTEX_WAIT, OBJ_CLOSE, OBJ_INFO, PORT_RECV, SIGNAL_RAISE,
        SIGNAL_WAIT, THREAD_CONFIG, THREAD_EXIT, THREAD_SET_PRIORITY, THREAD_YIELD,
    },
    thread::InitialRegisters,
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
    static scheduler_syscall_start: u8;
    static scheduler_syscall_end: u8;
    static scheduler_call_start: u8;
    static scheduler_call_end: u8;
    static scheduler_callee_start: u8;
    static scheduler_callee_end: u8;
}

const CALL_RESULT: u64 = 0x5052;
const SIGNAL_BITS: u64 = 0x42;

global_asm!(
    include_str!("scheduler.S"),
    yield_selector = const THREAD_YIELD,
    exit_selector = const THREAD_EXIT,
    obj_info = const OBJ_INFO,
    signal_wait = const SIGNAL_WAIT,
    signal_bits = const SIGNAL_BITS,
    call_result = const CALL_RESULT,
    preempt = const CallTest::Preempt as u64,
    unused_entry = const CallTest::UnusedEntry as u64,
    invalid_asn = const CallTest::InvalidAsn as u64,
    thread_config = const THREAD_CONFIG,
    configuration_version = const InitialRegisters::VERSION,
    configuration_rest = const InitialRegisters::BYTES - size_of::<u64>(),
    invalid_handle = const StatusCode::INVALID_HANDLE.raw(),
);

const ENTRY: VirtAddr = VirtAddr::new(0x0010_0000);
const CALLEE_ENTRY: VirtAddr = VirtAddr::new(0x0020_0000);

fn program_space<'a, 'ipl>(
    context: &mut KernelContext<'_>,
    frames: &'a FrameAllocator<'ipl>,
    dat: &'a Dat,
    program: [*const u8; 2],
) -> SpaceRef<'a, 'ipl> {
    program_space_at(context, frames, dat, ENTRY, program)
}

fn program_space_at<'a, 'ipl>(
    context: &mut KernelContext<'_>,
    frames: &'a FrameAllocator<'ipl>,
    dat: &'a Dat,
    entry: VirtAddr,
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
            .map(context, entry, backing, Permissions::ReadExecute)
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
    check_local_wakeup(context, frames, dat, &timing, budget);
    check_priority_preemption(context, frames, dat, &timing, budget);
    if context.cpu().facilities.has(Facility::AsnLxReuse) {
        check_program_call(context, frames, dat, &timing, budget);
    }
}

fn check_local_wakeup<'a, 'ipl>(
    context: &mut KernelContext<'_>,
    frames: &'a FrameAllocator<'ipl>,
    dat: &'a Dat,
    timing: &TimingFacilities,
    budget: impl Fn(&mut KernelContext<'_>, u64, u64) -> BoundBudget<'a, 'ipl>,
) {
    let pool = frames.root_pool();
    let baseline = pool.usage(context).unwrap();
    let mut scheduler = Scheduler::new(context.cpu().logical_id, frames);
    let (mut publisher_objects, funding) =
        ObjectSpace::bootstrap(context, frames.root_pool(), dat, 2, 2).unwrap();
    let signal = publisher_objects
        .access()
        .create_signal(
            context,
            funding,
            1,
            Rights::READ | Rights::WRITE | Rights::DUP,
        )
        .unwrap();
    let read = publisher_objects
        .access()
        .prepare_ipc_capability(context, signal, Rights::READ)
        .unwrap();
    let (mut waiter_objects, _) =
        ObjectSpace::bootstrap(context, frames.root_pool(), dat, 2, 2).unwrap();
    let wait_handle = {
        let mut objects = waiter_objects.access();
        let mut slots = objects.reserve_ipc_slots([Some(1)]).unwrap();
        let location = slots.location(0).unwrap();
        read.lineage().set_slot(context, Some(location));
        slots.install(&mut [Some(read)]);
        location.handle
    };
    let code = syscall_space(context, frames, dat);
    let mut launch = |context: &mut KernelContext<'_>, objects, space, priority, args| {
        let bound = budget(context, 1_000_000_000, 1_000_000_000);
        scheduler
            .spawn(
                context,
                &pool,
                Context::new(ENTRY, VirtAddr::new(0), args),
                space,
                objects,
                priority,
                bound,
            )
            .unwrap()
    };
    let waiter = launch(
        context,
        waiter_objects,
        code.try_clone().unwrap(),
        4,
        [wait_handle.raw(), 0, SIGNAL_WAIT, 0, 0],
    );
    let publisher = launch(
        context,
        publisher_objects,
        code,
        3,
        [signal.raw(), SIGNAL_BITS, SIGNAL_RAISE, 0, 0],
    );
    let peer_code = program_space(
        context,
        frames,
        dat,
        [
            &raw const scheduler_second_start,
            &raw const scheduler_second_end,
        ],
    );
    let peer_budget = budget(context, 1_000_000_000, 1_000_000_000);
    let peer = spawn(
        &mut scheduler,
        context,
        frames,
        dat,
        peer_code,
        3,
        peer_budget,
    );

    // The raise must dispatch the higher-priority waiter at SVC return.
    // The publisher then finishes its turn ahead of its equal-priority peer.
    for expected in [
        (
            waiter,
            Event::Port {
                handle: wait_handle,
                operation: PortOperation::SignalWait { deadline: 0 },
            },
        ),
        (publisher, Event::Interrupted),
        (waiter, Event::Exit(SIGNAL_BITS)),
        (publisher, Event::Exit(0)),
        (peer, Event::Yield),
        (peer, Event::Exit(2)),
    ] {
        let dispatch = scheduler.step(context, timing).unwrap().unwrap();
        assert_eq!((dispatch.thread, dispatch.event), expected);
    }
    assert!(scheduler.step(context, timing).unwrap().is_none());
    scheduler.destroy(context);
    assert_eq!(pool.usage(context).unwrap(), baseline);
}

fn check_priority_preemption<'a, 'ipl>(
    context: &mut KernelContext<'_>,
    frames: &'a FrameAllocator<'ipl>,
    dat: &'a Dat,
    timing: &TimingFacilities,
    budget: impl Fn(&mut KernelContext<'_>, u64, u64) -> BoundBudget<'a, 'ipl>,
) {
    let pool = frames.root_pool();
    let baseline = pool.usage(context).unwrap();
    let mut scheduler = Scheduler::new(context.cpu().logical_id, frames);
    let (mut controller_objects, funding) =
        ObjectSpace::bootstrap(context, frames.root_pool(), dat, 2, 2).unwrap();
    let (handle, identity) = {
        let mut objects = controller_objects.access();
        let handle = objects
            .create_thread(context, funding, 1, Rights::MANAGE)
            .unwrap();
        (
            handle,
            objects.take_scheduler_identity(context, handle).unwrap(),
        )
    };
    let code = syscall_space(context, frames, dat);
    let peer_code = program_space(
        context,
        frames,
        dat,
        [
            &raw const scheduler_second_start,
            &raw const scheduler_second_end,
        ],
    );
    let controller_budget = budget(context, 1_000_000_000, 1_000_000_000);
    let controller = scheduler
        .spawn(
            context,
            &pool,
            Context::new(
                ENTRY,
                VirtAddr::new(0),
                [handle.raw(), 4, THREAD_SET_PRIORITY, 0, 0],
            ),
            code,
            controller_objects,
            3,
            controller_budget,
        )
        .unwrap();
    let peer_budget = budget(context, 1_000_000_000, 1_000_000_000);
    let peer = spawn(
        &mut scheduler,
        context,
        frames,
        dat,
        peer_code.try_clone().unwrap(),
        3,
        peer_budget,
    );
    let (target_objects, target_funding) =
        ObjectSpace::bootstrap(context, frames.root_pool(), dat, 1, 1).unwrap();
    let target_budget = budget(context, 1_000_000_000, 1_000_000_000);
    let target = scheduler
        .spawn_with_identity(
            context,
            &pool,
            Context::new(ENTRY, VirtAddr::new(0), [target_funding.raw(), 0, 0, 0, 0]),
            peer_code,
            target_objects,
            Some(identity),
            2,
            target_budget,
            None,
        )
        .unwrap();

    // The newly promoted Thread preempts the controller. The controller
    // still owns the rest of its turn ahead of the equal-priority peer.
    for expected in [
        (controller, Event::Interrupted),
        (target, Event::Yield),
        (target, Event::Exit(2)),
        (controller, Event::Exit(0)),
        (peer, Event::Yield),
        (peer, Event::Exit(2)),
    ] {
        let dispatch = scheduler.step(context, timing).unwrap().unwrap();
        assert_eq!((dispatch.thread, dispatch.event), expected);
    }
    assert!(scheduler.step(context, timing).unwrap().is_none());
    scheduler.destroy(context);
    assert_eq!(pool.usage(context).unwrap(), baseline);
}

fn syscall_space<'a, 'ipl>(
    context: &mut KernelContext<'_>,
    frames: &'a FrameAllocator<'ipl>,
    dat: &'a Dat,
) -> SpaceRef<'a, 'ipl> {
    program_space(
        context,
        frames,
        dat,
        [
            &raw const scheduler_syscall_start,
            &raw const scheduler_syscall_end,
        ],
    )
}

#[repr(u64)]
#[derive(Clone, Copy, Eq, PartialEq)]
enum CallTest {
    Wait,
    Preempt,
    UnusedEntry,
    InvalidAsn,
}

fn check_program_call<'a, 'ipl>(
    context: &mut KernelContext<'_>,
    frames: &'a FrameAllocator<'ipl>,
    dat: &'a Dat,
    timing: &TimingFacilities,
    budget: impl Fn(&mut KernelContext<'_>, u64, u64) -> BoundBudget<'a, 'ipl>,
) {
    let cpu = context.cpu().logical_id;
    let pool = frames.root_pool();
    let baseline = pool.usage(context).unwrap();
    for case in [
        CallTest::Wait,
        CallTest::Preempt,
        CallTest::UnusedEntry,
        CallTest::InvalidAsn,
    ] {
        let mut scheduler = Scheduler::new(cpu, frames);
        let caller = program_space(
            context,
            frames,
            dat,
            [
                &raw const scheduler_call_start,
                &raw const scheduler_call_end,
            ],
        );
        let callee = program_space_at(
            context,
            frames,
            dat,
            CALLEE_ENTRY,
            [
                &raw const scheduler_callee_start,
                &raw const scheduler_callee_end,
            ],
        );
        let (mut objects, funding) =
            ObjectSpace::bootstrap(context, frames.root_pool(), dat, 2, 2).unwrap();
        let handle = objects
            .access()
            .create_signal(context, funding, 1, Rights::READ)
            .unwrap();
        let signal = objects
            .access()
            .signal(handle, Rights::READ)
            .unwrap()
            .try_clone()
            .unwrap();
        let registers = Context::new(
            ENTRY,
            VirtAddr::new(0),
            [handle.raw(), 0, 0, 0, case as u64],
        );
        let caller_budget = budget(context, 1_000_000_000, 1_000_000_000);
        let caller_id = scheduler
            .spawn_with_identity(
                context,
                &pool,
                registers,
                caller,
                objects,
                None,
                u8::MAX,
                caller_budget,
                Some((&callee, CALLEE_ENTRY)),
            )
            .unwrap();
        callee.close(context);

        let next = |scheduler: &mut Scheduler<'a, 'ipl>, context: &mut KernelContext<'_>| {
            for _ in 0..64 {
                let dispatch = scheduler.step(context, timing).unwrap().unwrap();
                if !matches!(dispatch.event, Event::Interrupted | Event::SliceExpired) {
                    return dispatch;
                }
            }
            panic!("PROGRAM CALL THREAD MADE NO PROGRESS");
        };
        match case {
            CallTest::Wait => {
                let peer_space = program_space(
                    context,
                    frames,
                    dat,
                    [
                        &raw const scheduler_second_start,
                        &raw const scheduler_second_end,
                    ],
                );
                let peer_budget = budget(context, 1_000_000_000, 1_000_000_000);
                let peer = spawn(
                    &mut scheduler,
                    context,
                    frames,
                    dat,
                    peer_space,
                    3,
                    peer_budget,
                );
                let parked = next(&mut scheduler, context);
                assert_eq!(parked.thread, caller_id);
                assert_eq!(
                    parked.event,
                    Event::Port {
                        handle,
                        operation: PortOperation::SignalWait { deadline: 0 },
                    }
                );
                let ran = next(&mut scheduler, context);
                assert_eq!((ran.thread, ran.event), (peer, Event::Yield));
                signal.raise(context, SIGNAL_BITS, timing);
                let exited = next(&mut scheduler, context);
                assert_eq!(
                    (exited.thread, exited.event),
                    (caller_id, Event::Exit(CALL_RESULT))
                );
            }
            CallTest::Preempt => {
                let entered = next(&mut scheduler, context);
                assert_eq!((entered.thread, entered.event), (caller_id, Event::Yield));
                let mut preempted = false;
                for _ in 0..64 {
                    let dispatch = scheduler.step(context, timing).unwrap().unwrap();
                    assert_eq!(dispatch.thread, caller_id);
                    if dispatch.event == Event::SliceExpired {
                        preempted = true;
                        break;
                    }
                    assert_eq!(dispatch.event, Event::Interrupted);
                }
                assert!(preempted, "CPU TIMER DID NOT PREEMPT THE CALLEE");
            }
            CallTest::UnusedEntry | CallTest::InvalidAsn => {
                let rejected = next(&mut scheduler, context);
                let Event::Fault(fault) = rejected.event else {
                    panic!("INVALID LINKAGE DID NOT FAULT");
                };
                let expected = if case == CallTest::UnusedEntry {
                    0x0002
                } else {
                    0x0021
                };
                assert_eq!(rejected.thread, caller_id);
                assert_eq!(fault.interruption as u16, expected);
            }
        }
        scheduler.destroy(context);
        signal.close(context);
        assert_eq!(pool.usage(context).unwrap(), baseline);
    }
    log!(AFNSYTS011I);
}
