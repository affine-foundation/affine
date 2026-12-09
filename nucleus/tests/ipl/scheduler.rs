// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

use crate::{
    hal::zarch::cpu::{
        clock::{MONOTONIC_CLOCK, TimingFacilities, TodTicks},
        dat::Granule,
        facility::Facility,
        user::{Context, Event, PortOperation},
    },
    mm::{
        boot::PAGE_SIZE,
        dat::{Dat, Permissions, Root, SpaceRef, UNMAP_BATCH_STEPS},
        frames::FrameAllocator,
        lineage::SweepStep,
        region::{RegionRef, RootRegions},
    },
    sync::KernelContext,
    sys::{
        budget::{BoundBudget, Budget, Error as BudgetError},
        logging::log,
        objects::{ObjectSpace, close_thread},
        scheduler::{Dispatch, Scheduler},
    },
};
use affine_uf::{
    address::VirtAddr,
    object::Rights,
    status::StatusCode,
    syscall::{
        CAP_DROP, CAP_REVOKE, FUTEX_WAIT, OBJ_CLOSE, OBJ_INFO, PORT_RECV, SIGNAL_RAISE,
        SIGNAL_WAIT, SPACE_UNMAP, THREAD_CONFIG, THREAD_EXIT, THREAD_RESUME, THREAD_SET_PRIORITY,
        THREAD_STOP, THREAD_YIELD,
    },
    thread::{InitialRegisters, ThreadExit, ThreadState},
};
use core::{arch::global_asm, slice};

use super::budget_timing::{self, Phase, Workload};

mod restart;
pub(super) use restart::run as run_restart;

unsafe extern "C" {
    static scheduler_first_start: u8;
    static scheduler_first_end: u8;
    static scheduler_second_start: u8;
    static scheduler_second_end: u8;
    static scheduler_busy_start: u8;
    static scheduler_busy_end: u8;
    static scheduler_svc_loop_start: u8;
    static scheduler_svc_loop_end: u8;
    static scheduler_unmap_start: u8;
    static scheduler_unmap_end: u8;
    static scheduler_fault_start: u8;
    static scheduler_fault_end: u8;
    static scheduler_revoked_wait_start: u8;
    static scheduler_revoked_wait_end: u8;
    static scheduler_stop_resume_start: u8;
    static scheduler_stop_resume_end: u8;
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
    space_unmap = const SPACE_UNMAP,
    signal_wait = const SIGNAL_WAIT,
    signal_bits = const SIGNAL_BITS,
    call_result = const CALL_RESULT,
    preempt = const CallTest::Preempt as u64,
    unused_entry = const CallTest::UnusedEntry as u64,
    invalid_asn = const CallTest::InvalidAsn as u64,
    primary_fault = const CallTest::PrimaryFault as u64,
    secondary_fault = const CallTest::SecondaryFault as u64,
    caller_entry = const ENTRY.get(),
    thread_config = const THREAD_CONFIG,
    thread_stop = const THREAD_STOP,
    thread_resume = const THREAD_RESUME,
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
    let pool = frames.root_pool();
    let mut space = dat.new_space_ref(&pool, context, Root::Segment).unwrap();
    map_program(context, frames, dat, space.get_mut().unwrap(), entry, program);
    space
}

fn map_program<'a, 'ipl>(
    context: &mut KernelContext<'_>,
    frames: &'a FrameAllocator<'ipl>,
    dat: &'a Dat,
    space: &mut crate::mm::dat::AddressSpace<'a, 'ipl>,
    entry: VirtAddr,
    [start, end]: [*const u8; 2],
) {
    let code = unsafe { slice::from_raw_parts(start, end.addr() - start.addr()) };
    let mut backing = dat.allocate(frames, context, Granule::Page).unwrap();
    backing.write(0, code).unwrap();
    assert!(space.map(context, entry, backing, Permissions::ReadExecute).is_ok());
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

#[inline(never)]
pub fn run<'a, 'ipl>(
    context: &mut KernelContext<'_>,
    frames: &'a FrameAllocator<'ipl>,
    dat: &'a Dat,
    roots: &mut RootRegions<'_>,
) {
    let baseline = frames.root_usage(context);
    let timing = TimingFacilities::detect(&context.cpu().facilities);
    let budget = |context: &mut KernelContext<'_>, quota, period| {
        bind_budget(context, frames, quota, period)
    };
    let revocation_charge = check_dispatch_and_accounting(context, frames, dat, roots);
    let bound = budget(context, UNMAP_QUOTA_NS, UNMAP_PERIOD_NS);
    let (unmap_charge, unmap_overshoot) =
        check_range_unmap_charge(context, frames, dat, roots, &timing, bound, None);
    log!(AFNSYTS013I, unmap_charge, unmap_overshoot, revocation_charge);
    for peer in budget_timing::PeerUse::CASES {
        let bound = budget(context, UNMAP_QUOTA_NS, UNMAP_PERIOD_NS);
        let (charge, overshoot) =
            check_range_unmap_charge(context, frames, dat, roots, &timing, bound, Some(peer));
        match peer {
            budget_timing::PeerUse::Dispatch => log!(AFNSYTS015I, charge, overshoot),
            budget_timing::PeerUse::ActiveDispatch => log!(AFNSYTS018I, charge, overshoot),
            _ => {}
        }
    }
    check_dispatch_contention(context, frames, dat, &timing);
    assert_eq!(frames.root_usage(context), baseline);
    check_local_wakeup(context, frames, dat, &timing, budget);
    check_priority_preemption(context, frames, dat, &timing, budget);
    if context.cpu().facilities.has(Facility::AsnLxReuse) {
        check_program_call(context, frames, dat, &timing, budget);
    }
}

#[inline(never)]
fn check_dispatch_contention<'a, 'ipl>(
    context: &mut KernelContext<'_>,
    frames: &'a FrameAllocator<'ipl>,
    dat: &'a Dat,
    timing: &TimingFacilities,
) {
    let mut scheduler = Scheduler::new(context.cpu().logical_id, frames);
    let mut launch = |context: &mut KernelContext<'_>, priority| {
        let code = program_space(context, frames, dat, [
            &raw const scheduler_first_start,
            &raw const scheduler_first_end,
        ]);
        let reference = code.try_clone().unwrap();
        let budget = bind_budget(context, frames, 1_000_000_000, 1_000_000_000);
        let thread = spawn(&mut scheduler, context, frames, dat, code, priority, budget);
        (thread, reference)
    };
    let (contended, code) = launch(context, 3);
    let (peer, peer_code) = launch(context, 2);
    budget_timing::with_peer_edit(
        context,
        &code,
        &[],
        ENTRY,
        budget_timing::PeerUse::TemporaryCopy,
        |context, gate| {
            let cpu = context.cpu().logical_id;
            let mut deferred = false;
            loop {
                let dispatch = scheduler.step(context, timing).unwrap().unwrap();
                if dispatch.thread == peer {
                    assert_eq!(dispatch.event, Event::Yield);
                    assert!(deferred);
                    break;
                }
                assert_eq!((dispatch.thread, dispatch.event), (contended, Event::RetryContended));
                assert!(!code.get().has_cpu_history(cpu));
                deferred = true;
            }
            gate.unwrap().release(context);
            loop {
                let dispatch = scheduler.step(context, timing).unwrap().unwrap();
                if dispatch.thread == contended {
                    assert_eq!(dispatch.event, Event::Yield);
                    break;
                }
                assert_eq!((dispatch.thread, dispatch.event), (peer, Event::Exit(1)));
            }
        },
    );
    scheduler.destroy(context);
    code.close(context);
    peer_code.close(context);
}

// The dispatch and range-unmap fixtures each allocate a Scheduler on the
// IPL stack. Return from the first fixture before entering the next one.
#[inline(never)]
fn check_dispatch_and_accounting<'a, 'ipl>(
    context: &mut KernelContext<'_>,
    frames: &'a FrameAllocator<'ipl>,
    dat: &'a Dat,
    roots: &mut RootRegions<'_>,
) -> u64 {
    let cpu = context.cpu().logical_id;
    let timing = TimingFacilities::detect(&context.cpu().facilities);
    let baseline = frames.root_usage(context).charged_bytes;
    let mut scheduler = Scheduler::new(cpu, frames);
    let budget = |context: &mut KernelContext<'_>, quota, period| {
        bind_budget(context, frames, quota, period)
    };
    let mut check_wait =
        |context: &mut KernelContext<'_>, selector, region: Option<&RegionRef<'a, 'ipl>>| {
            let before = frames.root_usage(context);
            let (objects, funding) =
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
            assert!(scheduler.step(context, &timing).unwrap().is_none());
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
        (owner.try_unwrap(context).ok().unwrap(), ())
    });

    let mut max_revocation_charge = None::<u64>;
    for selector in [CAP_REVOKE, CAP_DROP, OBJ_CLOSE] {
        let pool = frames.root_pool();
        let (objects, funding) =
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
            let exit = budget_timing::measure(
                cpu,
                Workload::PortRevocation,
                &[Phase::RevocationStep, Phase::LockWait],
                || {
                    core::iter::from_fn(|| revoker.step(context, &timing).unwrap())
                        .take(4)
                        .inspect(|dispatch| {
                            if let Some(charge) = dispatch.continuation_charge {
                                max_revocation_charge =
                                    Some(max_revocation_charge.unwrap_or(0).max(charge.0));
                            }
                        })
                        .find(|dispatch| matches!(dispatch.event, Event::Exit(_)))
                        .unwrap()
                },
            );
            assert_eq!(exit.thread, caller);
            assert_eq!(exit.event, Event::Exit(0));
            assert!(revoker.step(context, &timing).unwrap().is_none());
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

    const QUOTA_NS: u64 = 500_000;
    let mut workloads = [
        (
            [
                &raw const scheduler_busy_start,
                &raw const scheduler_busy_end,
            ],
            20_000_000,
        ),
        (
            [
                &raw const scheduler_svc_loop_start,
                &raw const scheduler_svc_loop_end,
            ],
            37_000_000,
        ),
    ]
    .map(|(program, period)| {
        let space = program_space(context, frames, dat, program);
        let mut bound = budget(context, QUOTA_NS, period);
        let mut replenishment = Replenishment::new(QUOTA_NS, period);
        let start = MONOTONIC_CLOCK.elapsed_ticks(&timing).unwrap();
        bound.replenish(start.0);
        // Start with enough debt to skip an entire subsequent window and
        // reduce the allowance in the first window that can run again.
        let overshoot = TodTicks(replenishment.quota + 3);
        bound.charge(replenishment.quota + overshoot.0);
        replenishment.exhausted = Some((start, overshoot));
        let thread = spawn(&mut scheduler, context, frames, dat, space, 0, bound);
        (thread, replenishment)
    });
    const SAMPLES: u32 = 16;
    let mut exhausted = [0; 2];
    let mut maxima = [0; 2];
    let mut resumed = [0u32; 2];
    for _ in 0..256 {
        let dispatch = scheduler.step(context, &timing).unwrap().unwrap();
        let index = workloads
            .iter()
            .position(|(thread, _)| *thread == dispatch.thread)
            .unwrap();
        assert!(matches!(
            dispatch.event,
            Event::SliceExpired | Event::Interrupted
        ));
        let replenishment = &mut workloads[index].1;
        // The seeded debt is checked on first dispatch. Count subsequent
        // resumptions separately, after real CPU timer charges.
        if replenishment.observe(dispatch) && exhausted[index] != 0 {
            resumed[index] += 1;
        }
        if dispatch.exhausted && exhausted[index] < SAMPLES {
            exhausted[index] += 1;
            maxima[index] = maxima[index].max(dispatch.budget.overshoot.0);
        }
        if resumed.iter().all(|&count| count >= SAMPLES) {
            break;
        }
    }
    assert!(resumed.iter().all(|&count| count >= SAMPLES));
    log!(AFNSYTS012I, SAMPLES, maxima[0], maxima[1]);
    log!(AFNSYTS016I, resumed[0], resumed[1]);
    scheduler.destroy(context);
    assert_eq!(frames.root_usage(context).charged_bytes, baseline);
    max_revocation_charge.expect("no revocation continuation measured")
}

fn bind_budget<'a, 'ipl>(
    context: &mut KernelContext<'_>,
    frames: &'a FrameAllocator<'ipl>,
    quota: u64,
    period: u64,
) -> BoundBudget<'a, 'ipl> {
    let owner = Budget::allocate(context, &frames.root_pool()).unwrap();
    let cpu = context.cpu().logical_id;
    owner
        .get()
        .configure(context, cpu, quota, period, u8::MAX)
        .unwrap();
    let bound = Budget::bind(&owner, context, u8::MAX).unwrap();
    owner.release(context, |_, _| {});
    bound
}

// Keep this fixture's Scheduler off the main scheduler suite's IPL stack frame.
#[inline(never)]
pub fn run_retirement<'a, 'ipl>(
    context: &mut KernelContext<'_>,
    frames: &'a FrameAllocator<'ipl>,
    dat: &'a Dat,
    roots: &mut RootRegions<'_>,
) {
    let timing = &TimingFacilities::detect(&context.cpu().facilities);
    let initial = frames.root_usage(context);
    roots.with_test_page(|mut region| {
        const BASE: u64 = 0x0020_0000;
        const PAGES: u64 = 80;
        const SLOTS: u32 = 128;
        let pool = frames.root_pool();
        dat.initialize_region_page(&mut region, &[]).unwrap();
        let owner = region.share(context, &pool).ok().unwrap();
        let mut space = program_space(
            context,
            frames,
            dat,
            [
                &raw const scheduler_first_start,
                &raw const scheduler_first_end,
            ],
        );
        for page in 0..PAGES {
            space
                .get_mut()
                .unwrap()
                .map_region(
                    context,
                    VirtAddr::new(BASE + page * PAGE_SIZE),
                    &owner,
                    Permissions::ReadOnly,
                )
                .unwrap();
        }
        let (observer, funding) =
            ObjectSpace::bootstrap(context, frames.root_pool(), dat, 2, 2).unwrap();
        let identity = {
            let mut access = observer.access();
            let handle = access
                .create_thread(context, funding, 1, Rights::MANAGE)
                .unwrap();
            access.take_scheduler_identity(context, handle).unwrap()
        };
        let retained = identity.try_clone().unwrap();
        let (objects, funding) =
            ObjectSpace::bootstrap(context, frames.root_pool(), dat, SLOTS, SLOTS).unwrap();
        for slot in (1..SLOTS).step_by(7) {
            objects
                .access()
                .create_port(context, funding, slot, Rights::READ, 0)
                .unwrap();
        }

        let mut scheduler = Scheduler::new(context.cpu().logical_id, frames);
        let victim_budget = bind_budget(context, frames, 1_000_000_000, 1_000_000_000);
        let victim = scheduler
            .spawn_with_identity(
                context,
                &pool,
                Context::new(ENTRY, VirtAddr::new(0), [funding.raw(), 0, 0, 0, 0]),
                space,
                objects,
                Some(identity),
                1,
                victim_budget,
                None,
            )
            .unwrap();
        loop {
            let dispatch = scheduler.step(context, timing).unwrap().unwrap();
            assert_eq!(dispatch.thread, victim);
            match dispatch.event {
                Event::Exit(1) => break,
                Event::Yield | Event::Interrupted | Event::SliceExpired => {}
                event => panic!("unexpected retirement fixture event: {event:?}"),
            }
        }
        assert_eq!(
            retained.get().read_snapshot(context).unwrap()[0],
            ThreadState::Closing as u64
        );
        assert_eq!(
            retained.get().exit_info(context),
            Err(StatusCode::WOULD_BLOCK)
        );

        let space = program_space(
            context,
            frames,
            dat,
            [
                &raw const scheduler_second_start,
                &raw const scheduler_second_end,
            ],
        );
        let peer_budget = bind_budget(context, frames, 1_000_000_000, 1_000_000_000);
        let peer = spawn(&mut scheduler, context, frames, dat, space, 2, peer_budget);
        let dispatch = scheduler.step(context, timing).unwrap().unwrap();
        assert_eq!(dispatch.thread, peer);
        assert_eq!(
            retained.get().exit_info(context),
            Err(StatusCode::WOULD_BLOCK)
        );
        while scheduler.step(context, timing).unwrap().is_some() {}
        assert_eq!(
            retained.get().exit_info(context),
            Ok(ThreadExit::Exited(1).words())
        );
        scheduler.destroy(context);
        close_thread(context, retained);
        observer.destroy(context);
        (owner.try_unwrap(context).ok().unwrap(), ())
    });
    assert_eq!(frames.root_usage(context), initial);
    log!(AFNSYTS017I);
}

struct Replenishment {
    quota: u64,
    period: u64,
    exhausted: Option<(TodTicks, TodTicks)>,
}

impl Replenishment {
    fn new(quota_ns: u64, period_ns: u64) -> Self {
        Self {
            quota: TodTicks::from_ns_ceil(quota_ns).unwrap().0,
            period: TodTicks::from_ns_ceil(period_ns).unwrap().0,
            exhausted: None,
        }
    }

    fn observe(&mut self, dispatch: Dispatch) -> bool {
        let sample = dispatch.budget;
        let previous = self.exhausted.take();
        self.exhausted = dispatch
            .exhausted
            .then_some((sample.start, sample.overshoot));
        let Some((start, overshoot)) = previous else {
            return false;
        };
        let earliest_window = start.0 / self.period + 1;
        let resumed_window = sample.start.0 / self.period;
        assert!(
            resumed_window >= earliest_window,
            "BUDGET RESUMED BEFORE REPLENISHMENT"
        );
        let later_quota = (resumed_window - earliest_window).saturating_mul(self.quota);
        let debt = overshoot.0.saturating_sub(later_quota);
        assert!(
            debt < self.quota,
            "BUDGET RESUMED WITH A FULL WINDOW OF DEBT"
        );
        assert_eq!(
            sample.remaining.0,
            self.quota - debt,
            "WRONG REPLENISHED ALLOWANCE"
        );
        true
    }
}

const UNMAP_QUOTA_NS: u64 = 100_000;
const UNMAP_PERIOD_NS: u64 = 1_000_000;

fn check_range_unmap_charge<'a, 'ipl>(
    context: &mut KernelContext<'_>,
    frames: &'a FrameAllocator<'ipl>,
    dat: &'a Dat,
    roots: &mut RootRegions<'_>,
    timing: &TimingFacilities,
    budget: BoundBudget<'a, 'ipl>,
    peer: Option<budget_timing::PeerUse>,
) -> (u64, u64) {
    const BASE: u64 = 0x0020_0000;
    const PAGES: u64 = UNMAP_BATCH_STEPS + 2;
    const RETAINED: VirtAddr = VirtAddr::new(1 << 53);
    let cross_cpu = matches!(
        peer,
        Some(budget_timing::PeerUse::Dispatch | budget_timing::PeerUse::ActiveDispatch)
    );
    let test_dispatch = matches!(
        peer,
        Some(
            budget_timing::PeerUse::Dispatch
                | budget_timing::PeerUse::ReturnedDispatch
                | budget_timing::PeerUse::ActiveDispatch
        )
    );
    roots.with_test_pages(|regions: [_; PAGES as usize]| {
        let pool = frames.root_pool();
        let owners = regions.map(|mut region| {
            dat.initialize_region_page(&mut region, &[]).unwrap();
            region.share(context, &pool).ok().unwrap()
        });
        let addresses = core::array::from_fn::<_, { PAGES as usize }, _>(|page| {
            VirtAddr::new(BASE + page as u64 * PAGE_SIZE)
        });
        let (objects, funding) =
            ObjectSpace::bootstrap(context, frames.root_pool(), dat, 2, 2).unwrap();
        let (target, shared) = {
            let mut access = objects.access();
            let target = access
                .create_space(context, funding, 1, Rights::MANAGE)
                .unwrap();
            let space = access.managed_space(target).unwrap();
            for (page, (&address, owner)) in addresses.iter().zip(&owners).enumerate() {
                // The final executable leaf exercises single-page IPTE.
                // The surviving executable alias below keeps the direct
                // map sealed, isolating the DAT invalidation costs.
                let permissions = if test_dispatch && page == owners.len() - 1 {
                    Permissions::ReadExecute
                } else {
                    Permissions::ReadOnly
                };
                space.map_region(context, address, owner, permissions).unwrap();
            }
            if peer.is_some() {
                let permissions = if test_dispatch {
                    Permissions::ReadExecute
                } else {
                    Permissions::ReadOnly
                };
                space
                    .map_region(context, RETAINED, owners.last().unwrap(), permissions)
                    .unwrap();
            }
            (target, space.reference().try_clone().unwrap())
        };
        let code = program_space(
            context,
            frames,
            dat,
            [
                &raw const scheduler_unmap_start,
                &raw const scheduler_unmap_end,
            ],
        );
        if matches!(peer, Some(budget_timing::PeerUse::ReturnedDispatch)) {
            // Establish the first dispatch CPU before the peer attaches.
            shared
                .get()
                .with_dispatch_primary(context, None, |_, _| {})
                .unwrap()
                .unwrap();
            assert!(shared.get().has_cpu_history(context.cpu().logical_id));
        }
        let registers = Context::new(
            ENTRY,
            VirtAddr::new(0),
            [target.raw(), BASE, PAGES * PAGE_SIZE, 0, 0],
        );
        let mut scheduler = Scheduler::new(context.cpu().logical_id, frames);
        let thread = scheduler
            .spawn(context, &pool, registers, code, objects, 0, budget)
            .unwrap();
        let mut max_charge = 0;
        let mut max_overshoot = 0;
        let mut slices = 0;
        let mut replenishment = Replenishment::new(UNMAP_QUOTA_NS, UNMAP_PERIOD_NS);
        let cpu = context.cpu().logical_id;
        let mut run = |context: &mut KernelContext<'_>, mut gate: Option<&budget_timing::EditGate>| {
            budget_timing::measure(
                cpu,
                match peer {
                    None => Workload::RangeUnmap,
                    Some(budget_timing::PeerUse::Dispatch) => Workload::ContendedRangeUnmap,
                    Some(budget_timing::PeerUse::TemporaryCopy) => Workload::TemporaryCopyRangeUnmap,
                    Some(budget_timing::PeerUse::ReturnedDispatch) => {
                        Workload::ReturnedDispatchRangeUnmap
                    }
                    Some(budget_timing::PeerUse::ActiveDispatch) => Workload::ActivePeerRangeUnmap,
                },
                &[
                    Phase::LeafInvalidation,
                    Phase::MappingRelease,
                    Phase::TableScan,
                    Phase::TableReclaim,
                    Phase::LockWait,
                    Phase::SubtreeInvalidation,
                ],
                || loop {
                    let (leaf_before, branch_before) = budget_timing::invalidation_counts();
                    let dispatch = scheduler.step(context, timing).unwrap().unwrap();
                    let (leaf_after, branch_after) = budget_timing::invalidation_counts();
                    if dispatch.event == Event::RetryContended
                        && let Some(gate) = gate.take()
                    {
                        assert!(dispatch.continuation_charge.is_some());
                        assert_eq!((leaf_after, branch_after), (leaf_before, branch_before));
                        gate.release(context);
                    }
                    assert!(leaf_after == leaf_before || branch_after == branch_before);
                    if cross_cpu {
                        assert!(leaf_after - leaf_before <= UNMAP_BATCH_STEPS);
                    }
                    assert_eq!(dispatch.thread, thread);
                    replenishment.observe(dispatch);
                    match dispatch.event {
                        Event::Exit(pages) => {
                            assert_eq!(pages, PAGES);
                            break;
                        }
                        Event::Interrupted | Event::SliceExpired | Event::RetryContended => {}
                        event => panic!("unexpected range unmap event: {event:?}"),
                    }
                    if let Some(charge) = dispatch.continuation_charge {
                        slices += 1;
                        max_charge = max_charge.max(charge.0);
                        max_overshoot = max_overshoot.max(dispatch.budget.overshoot.0);
                    }
                },
            )
        };
        if let Some(peer) = peer {
            let endpoints = [addresses[0], *addresses.last().unwrap()];
            let removed = match peer {
                budget_timing::PeerUse::ActiveDispatch => addresses.as_slice(),
                _ => endpoints.as_slice(),
            };
            budget_timing::with_peer_edit(context, &shared, removed, RETAINED, peer, run);
        } else {
            run(context, None);
        }
        if cross_cpu {
            let (leaf, branch) = budget_timing::invalidation_counts();
            assert_eq!(branch, 1);
            assert_eq!(budget_timing::invalidated_pages(), PAGES);
            assert!((1..=PAGES).contains(&leaf));
        }
        assert!(slices >= 2);
        shared.close(context);
        scheduler.destroy(context);
        (
            owners.map(|owner| owner.try_unwrap(context).ok().unwrap()),
            (max_charge, max_overshoot),
        )
    })
}

#[inline(never)]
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
    let (publisher_objects, funding) =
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
    let (waiter_objects, _) =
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

#[inline(never)]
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
    let (controller_objects, funding) =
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
    PrimaryFault,
    SecondaryFault,
}

#[inline(never)]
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
        CallTest::PrimaryFault,
        CallTest::SecondaryFault,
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
        let (objects, funding) =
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
        let callee_incarnation = callee.get().incarnation();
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
            CallTest::PrimaryFault | CallTest::SecondaryFault => {
                let rejected = next(&mut scheduler, context);
                let Event::Fault(fault) = rejected.event else {
                    panic!("UNMAPPED CALLEE LOAD DID NOT FAULT");
                };
                assert_eq!(rejected.thread, caller_id);
                assert_eq!(fault.class, affine_uf::fault::Class::Page);
                assert_eq!(fault.page, ENTRY.get());
                assert_eq!(fault.space_incarnation, Some(callee_incarnation));
            }
        }
        scheduler.destroy(context);
        signal.close(context);
        assert_eq!(pool.usage(context).unwrap(), baseline);
    }
    log!(AFNSYTS011I);
}
