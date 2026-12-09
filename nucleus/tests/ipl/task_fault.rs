// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

use super::{CloseQueue, CloseStep, ObjectSpace, SharedTask, Task, TaskState};
use crate::{
    hal::zarch::cpu::{
        clock::{TimingFacilities, TodTicks, timer::DispatchTimer},
        program_fault::ProgramFault,
    },
    ipl_tests::budget_timing::{PeerUse, with_peer_edit},
    mm::{
        dat::{Dat, DatError, Permissions, Root},
        frames::FrameAllocator,
        lineage::Lineage,
        region::Region,
    },
    sync::KernelContext,
    sys::{
        fault::Notice,
        port::{Admission, Deadline, Delivery, Port, Request, Wait},
        syscall::CallError,
    },
};
use affine_uf::{
    address::VirtAddr,
    fault::{self, Actions, Class, Flags},
    status::StatusCode,
};

/// Close wins while a pager reply is waiting to retry a Space edit.
#[inline(never)]
pub(crate) fn run(
    context: &mut KernelContext<'_>,
    frames: &FrameAllocator<'_>,
    dat: &Dat,
    mut region: Region,
) -> Region {
    let baseline = frames.root_usage(context);
    let pool = frames.root_pool();
    let mut space = dat
        .new_space_owner(&pool, context, Root::RegionFirst)
        .unwrap();
    dat.initialize_region_page(&mut region, &[]).unwrap();
    let region = region.share(context, &pool).unwrap();
    let (objects, _) = ObjectSpace::bootstrap(context, frames.root_pool(), dat, 1, 1).unwrap();
    let mut task = SharedTask::allocate(context, &pool).unwrap();
    task.get_mut()
        .unwrap()
        .install(Task::new(space.reference().try_clone().unwrap(), objects));

    let page = VirtAddr::new(1 << 53);
    let fault = ProgramFault {
        interruption: 0x39,
        saved_address: 0x0010_0000,
        class: Class::Page,
        flags: Flags::ADDRESS_VALID | Flags::INSTRUCTION_VALID | Flags::RETRYABLE,
        instruction: 0x0010_0000,
        page: page.get(),
        syndrome: 0x39,
        space_incarnation: Some(space.incarnation()),
    };
    let retained = VirtAddr::new(fault.instruction);
    space
        .map_region(context, retained, &region, Permissions::ReadOnly)
        .unwrap();
    let port = Port::new(1, true, 0);
    let mut caller = Wait::new(None);
    let mut receiver = Wait::new(None);
    let timing = TimingFacilities::detect(&context.cpu().facilities);
    let request = Request::Fault {
        notice: Notice::new(fault, 1, 1, Actions::RETRY),
        task_phase: Some(&task.get().phase),
    };
    assert!(
        unsafe {
            port.submit(
                context,
                &raw mut caller,
                request,
                Deadline::Infinite,
                &timing,
                Admission::Synchronous,
            )
        }
        .unwrap()
    );
    let cpu = context.cpu();
    let (expired, _) = DispatchTimer::measure(cpu, TodTicks(1), |timer| {
        while !timer.expired() {
            core::hint::spin_loop();
        }
        unsafe {
            port.receive(
                context,
                &raw mut receiver,
                Deadline::Infinite,
                &timing,
                Admission::Scheduled,
            )
        }
    })
    .unwrap();
    assert!(matches!(expired, Err(CallError::SliceExpired)));
    let allowance = TodTicks::from_ns_ceil(1_000_000_000).unwrap();
    let (retry, _) = DispatchTimer::measure(cpu, allowance, |_| unsafe {
        port.receive(
            context,
            &raw mut receiver,
            Deadline::Infinite,
            &timing,
            Admission::Scheduled,
        )
    })
    .unwrap();
    let Some(Delivery::Fault { token, .. }) = retry.unwrap() else {
        panic!("MISSING DELIVERED FAULT");
    };
    let notice = port.inspect_fault(context, token).unwrap();
    let observed = space.reference().try_clone().unwrap();
    let usage = frames.root_usage(context);
    with_peer_edit(
        context,
        &observed,
        &[],
        retained,
        PeerUse::TemporaryCopy,
        |context, gate| {
            assert!(matches!(
                space.query(context, page),
                Err(DatError::EditContended)
            ));
            assert_eq!(
                space.map_fault_page(
                    context,
                    page,
                    &region,
                    region.get().physical(),
                    &Lineage::new(),
                    Permissions::ReadOnly,
                    |_, _| -> Result<_, CallError> { panic!("CONTENDED EDIT REACHED PUBLICATION") },
                ),
                Err(CallError::Contended),
            );
            assert_eq!(port.inspect_fault(context, token), Ok(notice));
            assert_eq!(frames.root_usage(context), usage);
            gate.unwrap().release(context);
        },
    );
    observed.close(context);
    assert!(space.translate(context, page).is_none());
    SharedTask::close(task.try_clone().unwrap(), context);
    assert_eq!(task.get().phase(), TaskState::Closing);
    let closed = Err(CallError::Rejected(StatusCode::FAULT_CLOSED));
    assert_eq!(port.inspect_fault(context, token), closed);
    assert_eq!(
        port.resolve_fault(context, frames, token, fault::RETRY, [0; 3]),
        Err(CallError::Rejected(StatusCode::FAULT_CLOSED))
    );
    assert_eq!(
        space.map_fault_page(
            context,
            page,
            &region,
            region.get().physical(),
            &Lineage::new(),
            Permissions::ReadOnly,
            |held, leaf| port.resolve_mapped_fault(held, token, notice, leaf, || Ok(())),
        ),
        Err(CallError::Rejected(StatusCode::FAULT_CLOSED))
    );
    assert!(space.translate(context, page).is_none());
    assert_eq!(frames.root_usage(context), usage);
    assert!(unsafe { port.cancel(context, &raw mut caller, frames) });

    let close = CloseQueue::pop(frames, context).unwrap();
    let CloseStep::Resources(resources) = close.get().next(context) else {
        panic!("TASK STILL HAS MEMBERS");
    };
    resources.destroy(context);
    SharedTask::complete(close, context);
    assert_eq!(task.get().phase(), TaskState::Closed);
    task.release(context, |_, _| {});
    space.close(context);
    let region = region.try_unwrap(context).ok().unwrap();
    assert_eq!(frames.root_usage(context), baseline);
    region
}
