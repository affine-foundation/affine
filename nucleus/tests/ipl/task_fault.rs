// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

use super::{CloseQueue, CloseStep, ObjectSpace, SharedTask, Task, TaskState};
use crate::{
    hal::zarch::cpu::{clock::TimingFacilities, program_fault::ProgramFault},
    mm::{
        dat::{Dat, Permissions, Root},
        frames::FrameAllocator,
        lineage::Lineage,
        region::Region,
    },
    sync::KernelContext,
    sys::{
        fault::Notice,
        port::{Deadline, Delivery, Port, Request, Wait},
    },
};
use affine_abi::{
    address::VirtAddr,
    fault::{self, Actions, Class, Flags},
    status::StatusCode,
};
use core::num::NonZeroU64;

/// Close wins after the pager reads the fault and before it publishes a
/// mapping. Keep the wait linked until after the attempted commit.
#[inline(never)]
pub(crate) fn run(
    context: &mut KernelContext<'_>,
    frames: &FrameAllocator<'_>,
    dat: &Dat,
    mut region: Region,
) -> Region {
    let baseline = frames.root_usage(context);
    let pool = frames.root_pool();
    let mut space = dat.new_space_owner(&pool, context, Root::RegionFirst).unwrap();
    let asce = NonZeroU64::new(space.asce_bits()).unwrap();
    dat.initialize_region_page(&mut region, &[]).unwrap();
    let region = region.share(context, &pool).unwrap();
    let (objects, _) = ObjectSpace::bootstrap(context, frames.root_pool(), dat, 1, 1).unwrap();
    let mut task = SharedTask::allocate(context, &pool).unwrap();
    task.get_mut().unwrap().install(Task::new(space.reference().try_clone().unwrap(), objects));

    let page = VirtAddr::new(1 << 53);
    let fault = ProgramFault {
        interruption: 0x39,
        saved_address: 0x0010_0000,
        class: Class::Page,
        flags: Flags::ADDRESS_VALID | Flags::INSTRUCTION_VALID | Flags::RETRYABLE,
        instruction: 0x0010_0000,
        page: page.get(),
        syndrome: 0x39,
        primary_translation: Some(asce),
    };
    let port = Port::new(1, true, 0);
    let mut caller = Wait::new(None);
    let mut receiver = Wait::new(None);
    let timing = TimingFacilities::detect(&context.cpu().facilities);
    let request = Request::Fault {
        notice: Notice::new(fault, 1, 1, Actions::RETRY),
        task_phase: Some(&task.get().phase),
    };
    assert!(unsafe {
        port.submit(context, &raw mut caller, request, Deadline::Infinite, &timing)
    }.unwrap());
    let Some(Delivery::Fault { token, .. }) = (unsafe {
        port.receive(context, &raw mut receiver, Deadline::Infinite, &timing)
    }).unwrap() else {
        panic!("MISSING DELIVERED FAULT");
    };
    let notice = port.inspect_fault(context, token).unwrap();
    SharedTask::close(task.try_clone().unwrap(), context);
    assert_eq!(task.get().phase(), TaskState::Closing);
    assert_eq!(port.inspect_fault(context, token), Err(StatusCode::FAULT_CLOSED));
    assert_eq!(
        port.resolve_fault(context, frames, token, fault::RETRY, [0; 3]),
        Err(StatusCode::FAULT_CLOSED)
    );
    let usage = frames.root_usage(context);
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
        Err(StatusCode::FAULT_CLOSED)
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
