// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

use super::{CSpace, Capability, MANAGE_QUERY, ObjectSpace};
use crate::{
    mm::{dat::Dat, frames::FrameAllocator},
    sync::KernelContext,
    sys::syscall::CallError,
};
use affine_uf::{
    object::{CSpaceSize, Handle, Rights},
    status::StatusCode,
};
use core::ptr::NonNull;

#[inline(never)]
pub(crate) fn run(context: &mut KernelContext<'_>, frames: &FrameAllocator<'_>, dat: &Dat) {
    let baseline = frames.root_usage(context);
    let (objects, funding) =
        ObjectSpace::bootstrap(context, frames.root_pool(), dat, 4, 4).unwrap();
    let mut access = objects.access();
    let slots = CSpace::<Capability<'_, '_>>::test_slots_per_page();
    let size = CSpaceSize {
        initial: 1,
        maximum: slots + 1,
    };
    let source = access
        .create_cspace(context, funding, 1, MANAGE_QUERY, size)
        .unwrap();
    let destination = access
        .create_cspace(context, funding, 2, MANAGE_QUERY, size)
        .unwrap();
    let port = access
        .create_port(context, funding, 3, Rights::READ, 0)
        .unwrap();
    let port = access
        .move_cap(context, port, None, Some(source), 0)
        .unwrap();

    // The outer access pins both descriptors. The only attempts here are
    // move and grow, which cannot remove a descriptor's administration handle.
    let destination_record = NonNull::from(
        access
            .slots
            .get(destination)
            .unwrap()
            .managed_cspace()
            .unwrap(),
    );
    let held = unsafe { destination_record.as_ref() }.access();
    let usage = frames.root_usage(context);
    assert_eq!(
        access.move_cap(context, port, Some(source), Some(destination), 0),
        Err(CallError::Contended),
    );
    assert_eq!(
        access.grow_cspace(context, destination, slots + 1),
        Err(CallError::Contended)
    );
    assert_eq!(frames.root_usage(context), usage);
    assert_eq!(held.slot_count(), 1);
    assert!(held.get(Handle::new(0, 1)).is_err());
    assert!(
        access
            .slots
            .get(source)
            .unwrap()
            .managed_cspace()
            .unwrap()
            .try_access()
            .unwrap()
            .get(port)
            .is_ok()
    );
    drop(held);

    access.grow_cspace(context, destination, slots + 1).unwrap();
    let moved = access
        .move_cap(context, port, Some(source), Some(destination), slots)
        .unwrap();
    assert_eq!(moved, Handle::new(slots, 1));
    assert_eq!(
        access.move_cap(context, port, Some(source), Some(destination), 0),
        Err(CallError::Rejected(StatusCode::INVALID_HANDLE)),
    );
    drop(access);
    objects.destroy(context);
    assert_eq!(frames.root_usage(context), baseline);
}
