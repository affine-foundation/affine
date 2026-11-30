// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

//! Problem-state PC-ss measurements on the IPL CPU.

#[path = "../../../tools/ipc-benchmark/workload.rs"]
mod workload;

use super::interrupt::ipl_user;
use crate::{
    hal::zarch::cpu::{
        clock::{TimingFacilities, TodTicks},
        dat::Granule,
        facility::Facility,
        program_call::{CALLER_INSTANCE, ProgramCall},
        user::{Context, Event},
    },
    mm::{
        dat::{AddressSpace, Dat, Permissions, Root},
        frames::FrameAllocator,
    },
    sync::KernelContext,
    sys::{budget::Budget, logging::log, objects::ObjectSpace, scheduler::Scheduler},
};
use affine_abi::{address::VirtAddr, syscall::THREAD_EXIT};
use core::{arch::global_asm, slice};
use workload::*;

const CALLER_CODE: VirtAddr = VirtAddr::new(0x100000);
const CALLEE_CODE: VirtAddr = VirtAddr::new(0x200000);
const SAMPLES: VirtAddr = VirtAddr::new(0x300000);

#[repr(u8)]
#[derive(Clone, Copy)]
enum Gate {
    Stacking,
    Basic,
    Scheduled,
}

global_asm!(
    include_str!("ipc_benchmark.S"),
    request_first = const CHILD_REQUEST[0],
    request_second = const CHILD_REQUEST[1],
    request_third = const CHILD_REQUEST[2],
    reply_first = const CHILD_REPLY[0],
    reply_second = const CHILD_REPLY[1],
    reply_third = const CHILD_REPLY[2],
    caller_instance = const CALLER_INSTANCE,
    thread_exit = const THREAD_EXIT,
);

unsafe extern "C" {
    static ipc_benchmark_caller: u8;
    static ipc_benchmark_scheduled: u8;
    static ipc_benchmark_caller_done: u8;
    static ipc_benchmark_caller_end: u8;
    static ipc_benchmark_callee: u8;
    static ipc_benchmark_callee_basic: u8;
    static ipc_benchmark_callee_end: u8;
}

pub(super) fn run(context: &mut KernelContext<'_>, frames: &FrameAllocator<'_>, dat: &Dat) {
    let facilities = &context.cpu().facilities;
    if !facilities.has(Facility::AsnLxReuse) || !dat.has_execute_protection() {
        log!(AFNSYTS010I);
        return;
    }

    let before = frames.root_usage(context);
    let pool = frames.root_pool();
    let mut caller = dat.new_space_ref(&pool, context, Root::Segment).unwrap();
    let mut callee = dat.new_space_ref(&pool, context, Root::Segment).unwrap();
    for (space, address, start, end) in [
        (
            &mut caller,
            CALLER_CODE,
            &raw const ipc_benchmark_caller,
            &raw const ipc_benchmark_caller_end,
        ),
        (
            &mut callee,
            CALLEE_CODE,
            &raw const ipc_benchmark_callee,
            &raw const ipc_benchmark_callee_end,
        ),
    ] {
        let mut code = dat.allocate(frames, context, Granule::Page).unwrap();
        code.write(0, unsafe {
            slice::from_raw_parts(start, end.addr() - start.addr())
        })
        .unwrap();
        let space = space.get_mut().unwrap();
        assert!(
            space
                .map(context, address, code, Permissions::ReadExecute)
                .is_ok()
        );
    }
    let samples = dat.allocate(frames, context, Granule::Page).unwrap();
    let caller_space = caller.get_mut().unwrap();
    assert!(
        caller_space
            .map(context, SAMPLES, samples, Permissions::ReadWrite)
            .is_ok()
    );
    assert!(caller_space.translate(CALLEE_CODE).is_none());
    assert!(callee.get_mut().unwrap().translate(CALLER_CODE).is_none());
    callee.get().record_execution(context).unwrap();

    let basic =
        (&raw const ipc_benchmark_callee_basic).addr() - (&raw const ipc_benchmark_callee).addr();
    let basic = VirtAddr::new(CALLEE_CODE.get() + basic as u64);
    for gate in [Gate::Stacking, Gate::Basic] {
        let linkage = match gate {
            Gate::Stacking => {
                ProgramCall::allocate(context, &pool, caller.get(), &callee, CALLEE_CODE)
            }
            Gate::Basic => {
                ProgramCall::allocate_basic(context, &pool, caller.get(), &callee, basic)
            }
            Gate::Scheduled => unreachable!(),
        }
        .unwrap();
        measure(context, caller.get(), gate, |context, rounds| {
            caller
                .get()
                .with_primary(context, || {
                    let mut gprs = [0; 16];
                    gprs[6] = SAMPLES.get();
                    gprs[7] = rounds;
                    let done = (&raw const ipc_benchmark_caller_done).addr()
                        - (&raw const ipc_benchmark_caller).addr();
                    let mut result = 0;
                    // The harness owns both Spaces and masks asynchronous interrupts.
                    unsafe {
                        linkage.run(|| {
                            result = ipl_user::run_program(
                                CALLER_CODE.get(),
                                gprs,
                                CALLER_CODE.get() + done as u64,
                            )[0];
                        });
                    }
                    assert_eq!(result, 1, "PC-SS REPLY OR TOD CHECK FAILED");
                    assert!(linkage.returned_to(caller.get()));
                })
                .unwrap();
        });
        linkage.release(context);
    }

    let cpu = context.cpu().logical_id;
    let timing = TimingFacilities::detect(&context.cpu().facilities);
    let scheduled =
        (&raw const ipc_benchmark_scheduled).addr() - (&raw const ipc_benchmark_caller).addr();
    let scheduled = VirtAddr::new(CALLER_CODE.get() + scheduled as u64);
    measure(context, caller.get(), Gate::Scheduled, |context, rounds| {
        let mut scheduler = Scheduler::new(cpu, frames);
        let (objects, _) = ObjectSpace::bootstrap(context, frames.root_pool(), dat, 1, 1).unwrap();
        let budget = Budget::allocate(context, &pool).unwrap();
        budget
            .get()
            .configure(context, cpu, 1_000_000_000, 1_000_000_000, u8::MAX)
            .unwrap();
        let bound = Budget::bind(&budget, context, u8::MAX).unwrap();
        budget.release(context, |_, _| {});
        let registers = Context::new(
            scheduled,
            VirtAddr::new(0),
            [SAMPLES.get(), rounds, 0, 0, 0],
        );
        let thread = scheduler
            .spawn_with_identity(
                context,
                &pool,
                registers,
                caller.try_clone().unwrap(),
                objects,
                None,
                u8::MAX,
                bound,
                Some((&callee, CALLEE_CODE)),
            )
            .unwrap();
        for _ in 0..64 {
            let dispatch = scheduler.step(context, &timing).unwrap().unwrap();
            assert_eq!(dispatch.thread, thread);
            match dispatch.event {
                Event::Exit(1) => {
                    scheduler.destroy(context);
                    return;
                }
                Event::Interrupted | Event::SliceExpired => {}
                event => panic!("SCHEDULED PC-SS BENCHMARK FAILED: {event:?}"),
            }
        }
        panic!("SCHEDULED PC-SS BENCHMARK MADE NO PROGRESS");
    });
    callee.close(context);
    caller.close(context);
    assert_eq!(frames.root_usage(context), before);
}

fn measure(
    context: &mut KernelContext<'_>,
    space: &AddressSpace<'_, '_>,
    gate: Gate,
    mut run: impl FnMut(&mut KernelContext<'_>, u64),
) {
    run(context, BENCH_WARMUP);
    let mut timings = core::array::from_fn::<_, BENCH_BATCHES, _>(|_| {
        run(context, BENCH_ROUNDS);
        let mut bytes = [0; 16];
        space.copy_from_user(context, &mut bytes, SAMPLES).unwrap();
        let start = TodTicks(u64::from_be_bytes(bytes[..8].try_into().unwrap()));
        let end = TodTicks(u64::from_be_bytes(bytes[8..].try_into().unwrap()));
        end.since(start).unwrap().elapsed_ns() / BENCH_ROUNDS
    });
    timings.sort_unstable();
    log!(
        AFNSYTS009I,
        gate as u8,
        timings[BENCH_BATCHES / 2],
        timings[BENCH_BATCHES - 1]
    );
}
