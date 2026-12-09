// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

use super::*;

pub(super) fn object_create(
    objects: &mut ObjectAccess<'_, '_, '_>,
    context: &mut KernelContext<'_>,
    call: Call,
) -> Reply {
    let [kind, index, rights, params] = call.args;
    let (index, rights) = creation_arguments(index, rights)?;
    let handle = match ObjectType::from_raw(kind) {
        Some(ObjectType::Space) if params == 0 => {
            objects.create_space(context, call.handle, index, rights)?
        }
        Some(ObjectType::Budget) if params == 0 => {
            objects.create_budget(context, call.handle, index, rights)?
        }
        Some(ObjectType::Thread) if params == 0 => {
            objects.create_thread(context, call.handle, index, rights)?
        }
        Some(ObjectType::Space | ObjectType::Budget | ObjectType::Thread) => {
            return Err(StatusCode::INVALID_ARGUMENT);
        }
        Some(ObjectType::Port) => {
            let capacity = usize::try_from(params).map_err(|_| StatusCode::INVALID_ARGUMENT)?;
            objects.create_port(context, call.handle, index, rights, capacity)?
        }
        Some(ObjectType::Signal) if params == 0 => {
            objects.create_signal(context, call.handle, index, rights)?
        }
        Some(ObjectType::Signal) => return Err(StatusCode::INVALID_ARGUMENT),
        Some(ObjectType::CSpace) => {
            let size = CSpaceSize::from_raw(params);
            objects.create_cspace(context, call.handle, index, rights, size)?
        }
        _ => return Err(StatusCode::UNSUPPORTED),
    };
    Ok([handle.raw(), 0, 0])
}

pub(super) fn object_info(
    objects: &mut ObjectAccess<'_, '_, '_>,
    context: &mut KernelContext<'_>,
    call: Call,
) -> Reply {
    if call.args != [0; 4] {
        return Err(StatusCode::INVALID_ARGUMENT);
    }
    let (kind, rights, incarnation) = objects.info(context, call.handle)?;
    Ok([kind as u64, u64::from(rights.bits()), incarnation])
}

pub(super) fn device_query(
    objects: &mut ObjectAccess<'_, '_, '_>,
    _: &mut KernelContext<'_>,
    call: Call,
) -> Reply {
    if call.args != [0; 4] {
        return Err(StatusCode::INVALID_ARGUMENT);
    }
    let access = objects.device_authority(call.handle, Rights::QUERY)?;
    Ok(access.device.get().info().words())
}

pub(super) fn css_device_info(
    objects: &mut ObjectAccess<'_, '_, '_>,
    _: &mut KernelContext<'_>,
    call: Call,
) -> Reply {
    if call.args != [0; 4] {
        return Err(StatusCode::INVALID_ARGUMENT);
    }
    Ok(objects.css_device_info(call.handle)?.words())
}

pub(super) fn css_scan(
    objects: &mut ObjectAccess<'_, '_, '_>,
    _: &mut KernelContext<'_>,
    call: Call,
) -> Reply {
    let [cursor, 0, 0, 0] = call.args else {
        return Err(StatusCode::INVALID_ARGUMENT);
    };
    let cursor = u32::try_from(cursor).map_err(|_| StatusCode::INVALID_ARGUMENT)?;
    objects.require_device_inventory(call.handle, Rights::QUERY)?;
    Ok(crate::hal::zarch::css::scan(cursor)?.words())
}

pub(super) fn css_acquire(
    objects: &mut ObjectAccess<'_, '_, '_>,
    context: &mut KernelContext<'_>,
    call: Call,
) -> Reply {
    let [pool, slot, id, expected] = call.args;
    let slot = u32::try_from(slot).map_err(|_| StatusCode::INVALID_ARGUMENT)?;
    let id = u32::try_from(id).map_err(|_| StatusCode::INVALID_ARGUMENT)?;
    let expected = u16::try_from(expected).map_err(|_| StatusCode::INVALID_ARGUMENT)?;
    let handle = objects.acquire_css_device(
        context, call.handle, Handle::from_raw(pool), slot, id, expected,
    )?;
    Ok([handle.raw(), 0, 0])
}

pub(super) fn pool_split(
    objects: &mut ObjectAccess<'_, '_, '_>,
    context: &mut KernelContext<'_>,
    call: Call,
) -> Reply {
    let [quota, index, rights, reserved] = call.args;
    if reserved != 0 {
        return Err(StatusCode::INVALID_ARGUMENT);
    }
    let (index, rights) = creation_arguments(index, rights)?;
    let child = objects.pool_split(context, call.handle, quota, index, rights)?;
    Ok([child.raw(), 0, 0])
}

pub(super) fn creation_arguments(index: u64, rights: u64) -> Result<(u32, Rights), StatusCode> {
    let index = u32::try_from(index).map_err(|_| StatusCode::INVALID_ARGUMENT)?;
    Ok((index, decode_rights(rights)?))
}

pub(super) fn decode_rights(rights: u64) -> Result<Rights, StatusCode> {
    let rights = u32::try_from(rights).map_err(|_| StatusCode::INVALID_ARGUMENT)?;
    Rights::from_bits(rights).ok_or(StatusCode::INVALID_ARGUMENT)
}

pub(super) fn region_split(
    objects: &mut ObjectAccess<'_, '_, '_>,
    context: &mut KernelContext<'_>,
    call: Call,
) -> Reply {
    let [offset, index, pool, 0] = call.args else {
        return Err(StatusCode::INVALID_ARGUMENT);
    };
    let index = u32::try_from(index).map_err(|_| StatusCode::INVALID_ARGUMENT)?;
    let handle =
        objects.region_split(context, call.handle, offset, index, Handle::from_raw(pool))?;
    Ok([handle.raw(), 0, 0])
}

pub(super) fn region_merge(
    objects: &mut ObjectAccess<'_, '_, '_>,
    context: &mut KernelContext<'_>,
    call: Call,
) -> Reply {
    let [upper, 0, 0, 0] = call.args else {
        return Err(StatusCode::INVALID_ARGUMENT);
    };
    objects.region_merge(context, call.handle, Handle::from_raw(upper))?;
    Ok([0; 3])
}

pub(super) fn region_info(
    objects: &mut ObjectAccess<'_, '_, '_>,
    _: &mut KernelContext<'_>,
    call: Call,
) -> Reply {
    if call.args != [0; 4] {
        return Err(StatusCode::INVALID_ARGUMENT);
    }
    let (length, granule) = objects.region_info(call.handle)?;
    Ok([length, granule, 0])
}

pub(super) fn region_load(
    objects: &mut ObjectAccess<'_, '_, '_>,
    space: &AddressSpace<'_, '_>,
    context: &mut KernelContext<'_>,
    call: Call,
) -> Reply {
    let [source, length, 0, 0] = call.args else {
        return Err(StatusCode::INVALID_ARGUMENT);
    };
    let length = usize::try_from(length).map_err(|_| StatusCode::INVALID_ARGUMENT)?;
    objects.region_load(context, call.handle, space, VirtAddr::new(source), length)?;
    Ok([0; 3])
}

pub(super) fn region_zero(
    objects: &mut ObjectAccess<'_, '_, '_>,
    _: &mut KernelContext<'_>,
    call: Call,
) -> Reply {
    if call.args != [0; 4] {
        return Err(StatusCode::INVALID_ARGUMENT);
    }
    objects.region_zero(call.handle)?;
    Ok([0; 3])
}

pub(super) fn send_reply(
    objects: &mut ObjectAccess<'_, '_, '_>,
    context: &mut KernelContext<'_>,
    call: Call,
) -> ObjectReply {
    let [a, b, c, 0] = call.args else {
        return Err(StatusCode::INVALID_ARGUMENT.into());
    };
    objects.send_reply(context, call.handle, [a, b, c])?;
    Ok([0; 3])
}

pub(super) fn space_map(
    objects: &mut ObjectAccess<'_, '_, '_>,
    context: &mut KernelContext<'_>,
    call: Call,
) -> ObjectReply {
    let [address, region, offset, rights] = call.args;
    objects.space_map(
        context,
        call.handle,
        VirtAddr::new(address),
        Handle::from_raw(region),
        offset,
        decode_rights(rights)?,
    )?;
    Ok([0; 3])
}

pub(super) fn space_replace(
    objects: &mut ObjectAccess<'_, '_, '_>,
    context: &mut KernelContext<'_>,
    call: Call,
) -> ObjectReply {
    let [address, region, expected, rights] = call.args;
    objects.space_replace(
        context,
        call.handle,
        VirtAddr::new(address),
        Handle::from_raw(region),
        expected,
        decode_rights(rights)?,
    )?;
    Ok([0; 3])
}

pub(super) fn space_unmap(
    objects: &mut ObjectAccess<'_, '_, '_>,
    context: &mut KernelContext<'_>,
    call: Call,
) -> Reply {
    let [address, 0, 0, 0] = call.args else {
        return Err(StatusCode::INVALID_ARGUMENT);
    };
    objects.space_unmap(context, call.handle, VirtAddr::new(address))?;
    Ok([0; 3])
}

pub(super) fn scheduled_unmap(call: Call) -> Result<Event, StatusCode> {
    use crate::hal::zarch::cpu::user::UnmapTarget;

    let [address, bytes, 0, 0] = call.args else {
        return Err(StatusCode::INVALID_ARGUMENT);
    };
    let address = VirtAddr::new(address);
    let target = if bytes == 0 {
        UnmapTarget::Single(address)
    } else {
        let range = VirtRange::from_start_len(address, bytes)
            .map_err(|_| StatusCode::INVALID_ADDRESS)?;
        UnmapTarget::Range(range)
    };
    Ok(Event::SpaceUnmap {
        handle: call.handle,
        target,
    })
}

pub(super) fn scheduled_space_edit(call: Call) -> Result<SpaceEdit, StatusCode> {
    match (call.selector, call.args) {
        (SPACE_PROTECT, [address, region, rights, 0]) => {
            let rights = decode_rights(rights)?;
            crate::sys::objects::mapping_permissions(rights)?;
            Ok(SpaceEdit::Protect {
                address: VirtAddr::new(address),
                region: Handle::from_raw(region),
                rights,
            })
        }
        (SPACE_REPLACE, [address, region, expected, rights]) => {
            let rights = decode_rights(rights)?;
            crate::sys::objects::mapping_permissions(rights)?;
            Ok(SpaceEdit::Replace {
                address: VirtAddr::new(address),
                region: Handle::from_raw(region),
                expected,
                rights,
            })
        }
        _ => Err(StatusCode::INVALID_ARGUMENT),
    }
}

pub(super) fn space_query(
    objects: &mut ObjectAccess<'_, '_, '_>,
    context: &mut KernelContext<'_>,
    call: Call,
) -> ObjectReply {
    let [address, 0, 0, 0] = call.args else {
        return Err(StatusCode::INVALID_ARGUMENT.into());
    };
    let mapping = objects.space_query(context, call.handle, VirtAddr::new(address))?;
    let mut rights = Rights::READ;
    rights.set(Rights::WRITE, mapping.writable);
    rights.set(Rights::EXEC, mapping.executable);
    Ok([
        mapping.base.get(),
        mapping.granule.bytes(),
        u64::from(rights.bits()),
    ])
}

pub(super) fn space_protect(
    objects: &mut ObjectAccess<'_, '_, '_>,
    context: &mut KernelContext<'_>,
    call: Call,
) -> ObjectReply {
    let [address, region, rights, 0] = call.args else {
        return Err(StatusCode::INVALID_ARGUMENT.into());
    };
    objects.space_protect(
        context,
        call.handle,
        VirtAddr::new(address),
        Handle::from_raw(region),
        decode_rights(rights)?,
    )?;
    Ok([0; 3])
}

pub(super) fn futex_wake(
    objects: &mut ObjectAccess<'_, '_, '_>,
    context: &mut KernelContext<'_>,
    call: Call,
) -> Reply {
    let [offset, count, 0, 0] = call.args else {
        return Err(StatusCode::INVALID_ARGUMENT);
    };
    let (region, _, _) = objects.futex_region(call.handle, offset, Rights::WRITE)?;
    Ok([region.get().futexes.wake(context, offset, count), 0, 0])
}

pub(super) fn signal_raise(
    objects: &mut ObjectAccess<'_, '_, '_>,
    context: &mut KernelContext<'_>,
    call: Call,
) -> Reply {
    let [bits, 0, 0, 0] = call.args else {
        return Err(StatusCode::INVALID_ARGUMENT);
    };
    let signal = objects.signal(call.handle, Rights::WRITE)?;
    let timing = TimingFacilities::detect(&context.cpu().facilities);
    signal.raise(context, bits, &timing);
    Ok([0; 3])
}

pub(super) fn signal_clear(
    objects: &mut ObjectAccess<'_, '_, '_>,
    context: &mut KernelContext<'_>,
    call: Call,
) -> Reply {
    let [mask, 0, 0, 0] = call.args else {
        return Err(StatusCode::INVALID_ARGUMENT);
    };
    let signal = objects.signal(call.handle, Rights::WRITE)?;
    Ok([signal.clear(context, mask), 0, 0])
}

pub(super) fn signal_source(
    objects: &mut ObjectAccess<'_, '_, '_>,
    context: &mut KernelContext<'_>,
    call: Call,
) -> Reply {
    let [pool, threshold, 0, 0] = call.args else {
        return Err(StatusCode::INVALID_ARGUMENT);
    };
    if pool == 0 && threshold != 0 {
        return Err(StatusCode::INVALID_ARGUMENT);
    }
    let pool = (pool != 0).then(|| Handle::from_raw(pool));
    objects.signal_source(context, call.handle, pool, threshold)?;
    Ok([0; 3])
}

pub(super) fn signal_bind(
    objects: &mut ObjectAccess<'_, '_, '_>,
    context: &mut KernelContext<'_>,
    call: Call,
) -> Reply {
    let [port, badge, 0, 0] = call.args else {
        return Err(StatusCode::INVALID_ARGUMENT);
    };
    let timing = TimingFacilities::detect(&context.cpu().facilities);
    objects.bind_signal(context, call.handle, Handle::from_raw(port), badge, &timing)?;
    Ok([0; 3])
}

pub(super) fn signal_arm(
    objects: &mut ObjectAccess<'_, '_, '_>,
    context: &mut KernelContext<'_>,
    call: Call,
) -> Reply {
    let [deadline, 0, 0, 0] = call.args else {
        return Err(StatusCode::INVALID_ARGUMENT);
    };
    let (signal, lineage) = objects.signal_authority(call.handle, Rights::MANAGE)?;
    let timing = TimingFacilities::detect(&context.cpu().facilities);
    signal.arm(context, deadline, lineage, &timing)?;
    Ok([0; 3])
}

pub(super) fn thread_set_fault(
    objects: &mut ObjectAccess<'_, '_, '_>,
    context: &mut KernelContext<'_>,
    call: Call,
) -> Reply {
    let [port, actions, 0, 0] = call.args else {
        return Err(StatusCode::INVALID_ARGUMENT);
    };
    let actions =
        Actions::from_bits(u8::try_from(actions).map_err(|_| StatusCode::INVALID_ARGUMENT)?)
            .ok_or(StatusCode::INVALID_ARGUMENT)?;
    if port == 0 && !actions.is_empty() {
        return Err(StatusCode::INVALID_ARGUMENT);
    }
    let port = (port != 0).then(|| Handle::from_raw(port));
    objects.bind_fault(context, call.handle, port, actions)?;
    Ok([0; 3])
}

pub(super) fn thread_fault_status(
    objects: &mut ObjectAccess<'_, '_, '_>,
    context: &mut KernelContext<'_>,
    call: Call,
) -> Reply {
    if call.args != [0; 4] {
        return Err(StatusCode::INVALID_ARGUMENT);
    }
    objects
        .thread_authority(call.handle, Rights::QUERY)?
        .get()
        .fault_status(context)
}

pub(super) fn thread_exit_info(
    objects: &mut ObjectAccess<'_, '_, '_>,
    context: &mut KernelContext<'_>,
    call: Call,
) -> Reply {
    if call.args != [0; 4] {
        return Err(StatusCode::INVALID_ARGUMENT);
    }
    objects
        .thread_authority(call.handle, Rights::QUERY)?
        .get()
        .exit_info(context)
}

pub(super) fn thread_config(
    objects: &mut ObjectAccess<'_, '_, '_>,
    space: &AddressSpace<'_, '_>,
    context: &mut KernelContext<'_>,
    call: Call,
) -> Reply {
    let (target, budget, registers) = match (call.selector, call.args) {
        (THREAD_CONFIG, [space, cspace, budget, registers]) => (
            ThreadTarget::Private {
                space: Handle::from_raw(space),
                cspace: Handle::from_raw(cspace),
            },
            budget,
            registers,
        ),
        (THREAD_CONFIG_TASK, [task, budget, registers, 0]) => (
            ThreadTarget::Shared(Handle::from_raw(task)),
            budget,
            registers,
        ),
        _ => return Err(StatusCode::INVALID_ARGUMENT),
    };
    let mut bytes = [0; InitialRegisters::BYTES];
    space
        .copy_from_user(context, &mut bytes, VirtAddr::new(registers))
        .map_err(|error| match error {
            crate::mm::dat::UserCopyError::FacilityUnavailable => StatusCode::UNSUPPORTED,
            crate::mm::dat::UserCopyError::Activation(error) => error.into(),
            _ => StatusCode::FAULT,
        })?;
    let (initial, lend_slots) =
        InitialRegisters::decode_configuration(&bytes).ok_or(StatusCode::INVALID_ARGUMENT)?;
    objects.configure_thread(
        context,
        call.handle,
        target,
        Handle::from_raw(budget),
        initial,
        lend_slots,
    )?;
    Ok([0; 3])
}

pub(super) fn budget_config(
    objects: &mut ObjectAccess<'_, '_, '_>,
    context: &mut KernelContext<'_>,
    call: Call,
) -> Reply {
    let [cpu, quota, period, ceiling] = call.args;
    let cpu = u16::try_from(cpu).map_err(|_| StatusCode::INVALID_ARGUMENT)?;
    let ceiling = u8::try_from(ceiling).map_err(|_| StatusCode::INVALID_ARGUMENT)?;
    let cpu = CPUS.online_index(cpu).ok_or(StatusCode::INVALID_ARGUMENT)?;
    objects.configure_budget(context, call.handle, cpu.logical_id, quota, period, ceiling)?;
    Ok([0; 3])
}

pub(super) fn cspace_grow(
    objects: &mut ObjectAccess<'_, '_, '_>,
    context: &mut KernelContext<'_>,
    call: Call,
) -> ObjectReply {
    objects.grow_cspace(context, call.handle, cspace_growth_count(call)?)?;
    Ok([0; 3])
}

pub(super) fn cspace_growth_count(call: Call) -> Result<u32, StatusCode> {
    let [count, 0, 0, 0] = call.args else {
        return Err(StatusCode::INVALID_ARGUMENT);
    };
    u32::try_from(count).map_err(|_| StatusCode::INVALID_ARGUMENT)
}

pub(super) fn cap_derive(
    objects: &mut ObjectAccess<'_, '_, '_>,
    context: &mut KernelContext<'_>,
    call: Call,
) -> Reply {
    let [index, rights, badge, 0] = call.args else {
        return Err(StatusCode::INVALID_ARGUMENT);
    };
    let badge = match call.selector {
        CAP_MINT => Some(badge),
        CAP_DUP if badge == 0 => None,
        _ => return Err(StatusCode::INVALID_ARGUMENT),
    };
    let (index, rights) = creation_arguments(index, rights)?;
    let handle = objects.derive_cap(context, call.handle, index, rights, badge)?;
    Ok([handle.raw(), 0, 0])
}

pub(super) fn device_derive_extent(
    objects: &mut ObjectAccess<'_, '_, '_>,
    context: &mut KernelContext<'_>,
    call: Call,
) -> Reply {
    let [index, rights, first, tracks] = call.args;
    let (index, rights) = creation_arguments(index, rights)?;
    let first = u32::try_from(first).map_err(|_| StatusCode::INVALID_ARGUMENT)?;
    let tracks = u32::try_from(tracks).map_err(|_| StatusCode::INVALID_ARGUMENT)?;
    let extent =
        affine_uf::device::EckdExtent::new(first, tracks).ok_or(StatusCode::INVALID_ARGUMENT)?;
    let handle = objects.derive_device_extent(context, call.handle, index, rights, extent)?;
    Ok([handle.raw(), 0, 0])
}

pub(super) fn cap_move(
    objects: &mut ObjectAccess<'_, '_, '_>,
    context: &mut KernelContext<'_>,
    call: Call,
) -> ObjectReply {
    let [from, to, index, 0] = call.args else {
        return Err(StatusCode::INVALID_ARGUMENT.into());
    };
    let index = u32::try_from(index).map_err(|_| StatusCode::INVALID_ARGUMENT)?;
    let from = (from != 0).then(|| Handle::from_raw(from));
    let to = (to != 0).then(|| Handle::from_raw(to));
    let handle = objects.move_cap(context, call.handle, from, to, index)?;
    Ok([handle.raw(), 0, 0])
}

pub(super) fn pool_merge(
    objects: &mut ObjectAccess<'_, '_, '_>,
    context: &mut KernelContext<'_>,
    call: Call,
) -> Reply {
    match call.args {
        [child, 0, 0, 0] => {
            objects.pool_merge(context, call.handle, Handle::from_raw(child))?;
            Ok([0; 3])
        }
        _ => Err(StatusCode::INVALID_ARGUMENT),
    }
}

pub(super) fn pool_usage(
    objects: &mut ObjectAccess<'_, '_, '_>,
    context: &mut KernelContext<'_>,
    call: Call,
) -> Reply {
    if call.args != [0; 4] {
        return Err(StatusCode::INVALID_ARGUMENT);
    }
    let usage = objects.pool_usage(context, call.handle)?;
    Ok([
        usage.total_bytes,
        usage.charged_bytes,
        usage.delegated_bytes,
    ])
}

pub(super) fn close(
    objects: &mut ObjectAccess<'_, '_, '_>,
    context: &mut KernelContext<'_>,
    call: Call,
) -> Reply {
    if call.args != [0; 4] {
        return Err(StatusCode::INVALID_ARGUMENT);
    }
    objects.close(context, call.handle)?;
    Ok([0; 3])
}

pub(super) fn time_now(context: &KernelContext<'_>) -> Result<u64, StatusCode> {
    let timing = TimingFacilities::detect(&context.cpu().facilities);
    MONOTONIC_CLOCK
        .elapsed_ns(&timing)
        .map_err(|error| match error {
            ClockError::PtffUnavailable | ClockError::PhysicalClockUnavailable => {
                StatusCode::UNSUPPORTED
            }
            ClockError::Damaged
            | ClockError::StoppedOrUnavailable
            | ClockError::PhysicalClockOutsideEpoch { .. } => StatusCode::INTERNAL_FAILURE,
        })
}

pub(super) fn task_create(
    objects: &mut ObjectAccess<'_, '_, '_>,
    context: &mut KernelContext<'_>,
    call: Call,
) -> Reply {
    let [space, cspace, index, rights] = call.args;
    let (index, rights) = creation_arguments(index, rights)?;
    let task = objects.create_task(
        context, call.handle, Handle::from_raw(space), Handle::from_raw(cspace), index, rights,
    )?;
    Ok([task.raw(), 0, 0])
}

pub(super) fn task_close(
    objects: &mut ObjectAccess<'_, '_, '_>,
    context: &mut KernelContext<'_>,
    call: Call,
) -> Reply {
    if call.args != [0; 4] {
        return Err(StatusCode::INVALID_ARGUMENT);
    }
    objects.close_task(context, call.handle)?;
    Ok([0; 3])
}

pub(super) fn task_info(
    objects: &mut ObjectAccess<'_, '_, '_>,
    context: &mut KernelContext<'_>,
    call: Call,
) -> Reply {
    if call.args != [0; 4] {
        return Err(StatusCode::INVALID_ARGUMENT);
    }
    objects.task_info(context, call.handle)
}
