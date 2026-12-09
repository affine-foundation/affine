// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

#![no_std]
#![no_main]

mod art;
mod benchmark;
mod detached;
mod devices;
mod faults;
mod futex;
mod image;
mod messages;
mod record_ipc;
mod signal;
mod shared_task;
mod workload;

use workload::*;

use affine_uf::{
    bootstrap::{MANIFEST_BYTES, Manifest},
    machine::{CpuSummary, CpuTopology, ExecutionFlags, INTERFACE_VERSION, MachineInfo},
    object::{CSpaceSize, Handle, ObjectType, Rights},
    status::StatusCode,
    syscall::{
        self,         BUDGET_CONFIG, CAP_DUP, CAP_MINT, CAP_MOVE, CAP_REVOKE, CPU_SUMMARY, CPU_TOPOLOGY,
        MACHINE_INFO, MACHINE_INFO_RESTART_LIMITS, MACHINE_INFO_WINDOW_LIMITS, OBJ_CLOSE, OBJ_CREATE, OBJ_INFO, POOL_USAGE,
        PORT_CALL, PORT_CALL_INFO, PORT_RECV, PORT_REPLY, PORT_REPLY_RECV, REGION_INFO,
        REGION_MERGE, REGION_SPLIT, REGION_ZERO, SIGNAL_ARM, SIGNAL_BIND, SIGNAL_CLEAR,
        SIGNAL_LABEL, SIGNAL_RAISE, SIGNAL_TIMER_BIT, SPACE_MAP, SPACE_QUERY, SPACE_UNMAP,
        THREAD_CANCEL_WAIT, THREAD_CONFIG, THREAD_EXIT_INFO, THREAD_KILL, THREAD_REGS,
        THREAD_RESUME, THREAD_SET_PRIORITY, THREAD_START, THREAD_STOP, THREAD_WAIT_INFO,
        THREAD_YIELD, TIME_NOW,
    },
    thread::{InitialRegisters, ThreadExit, ThreadState},
};
use core::panic::PanicInfo;

const CHILD_ENTRY: u64 = 0x0040_0000;
const CHILD_STACK: u64 = 0x0080_0000;
const CHILD_PRIORITY: u8 = 200;
const REGISTER_SAVE_AREA: u64 = 160;
const CALL_UNTIL_KILLED: u64 = 5;

const NULL: Handle = Handle::from_raw(0);

#[unsafe(no_mangle)]
extern "C" fn _start(
    funding: u64,
    region_count: u64,
    cpu: u64,
    root_space: u64,
    manifest: u64,
) -> ! {
    let result = start_child(
        Handle::from_raw(funding),
        region_count,
        cpu,
        Handle::from_raw(root_space),
        manifest,
    );
    syscall::exit(result.unwrap_or_else(|error| u64::from(error.raw())))
}

fn start_child(
    funding: Handle,
    region_count: u64,
    cpu: u64,
    root_space: Handle,
    manifest_address: u64,
) -> Result<u64, StatusCode> {
    let info = MachineInfo::from_words(syscall::call(MACHINE_INFO, NULL, [0; 4])?);
    let development = info.execution.contains(ExecutionFlags::DEVELOPMENT_ALLOWED);
    let verified = info
        .execution
        .contains(ExecutionFlags::ROOT_SIGNATURE_VERIFIED);
    if info.version != INTERFACE_VERSION
        || development == verified
        || !info.execution.contains(
            ExecutionFlags::ROOT_LAYOUT_VALIDATED
                | ExecutionFlags::ROOT_BACKING_INITIALIZED,
        )
    {
        return Err(StatusCode::UNSUPPORTED);
    }
    if manifest_address == 0
        || syscall::call(SPACE_QUERY, root_space, [manifest_address, 0, 0, 0])?
            != [
                manifest_address,
                MANIFEST_BYTES as u64,
                u64::from(Rights::READ.bits()),
            ]
    {
        return Err(StatusCode::INVALID_ADDRESS);
    }
    // The boot ABI pins one complete read-only page in this Space.
    let bytes = unsafe { &*(manifest_address as *const [u8; MANIFEST_BYTES]) };
    let manifest = Manifest::parse(bytes).ok_or(StatusCode::UNSUPPORTED)?;
    let grant = |kind| {
        manifest
            .grants()
            .find(|entry| entry.kind() == Some(kind))
            .map(|entry| entry.handle)
    };
    let regions = manifest
        .grants()
        .filter(|entry| entry.kind() == Some(ObjectType::Region));
    if u64::from(manifest.header.cpu) != cpu
        || regions.count() as u64 != region_count
        || grant(ObjectType::Pool) != Some(funding)
        || grant(ObjectType::Space) != Some(root_space)
    {
        return Err(StatusCode::INTERNAL_FAILURE);
    }
    let summary = CpuSummary::from_words(syscall::call(CPU_SUMMARY, NULL, [0; 4])?)
        .ok_or(StatusCode::INTERNAL_FAILURE)?;
    if u64::from(summary.bsp) != cpu
        || cpu_topology(summary.discovered) != Err(StatusCode::INVALID_ARGUMENT)
    {
        return Err(StatusCode::INTERNAL_FAILURE);
    }
    let mut online = 0;
    let mut secondary = None;
    for index in 0..summary.discovered {
        if cpu_topology(index)?.online {
            online += 1;
            if index != summary.bsp {
                secondary.get_or_insert(u64::from(index));
            }
        }
    }
    if online != summary.online || !cpu_topology(summary.bsp)?.online {
        return Err(StatusCode::INTERNAL_FAILURE);
    }

    if !cfg!(feature = "ipc-benchmark") {
        devices::check(
            &manifest,
            funding,
            root_space,
            info.base_page_bytes,
            secondary.unwrap_or(cpu),
        )?;
    }
    if cfg!(feature = "css-stress") {
        return Ok(0);
    }
    let page = info.base_page_bytes;
    let child = image::Child::parse(page)?;
    let total = page.checked_mul(6).ok_or(StatusCode::UNSUPPORTED)?;
    let mut vacant = manifest.header.first_vacant;
    if !cfg!(feature = "ipc-benchmark") {
        check_cspace_creation(funding, page, vacant)?;
        check_lineage_reclaim(funding, page, vacant)?;
        check_revocation(funding, page, vacant)?;
    }
    let baseline = syscall::call(POOL_USAGE, funding, [0; 4])?;
    let (code, length) = find_region(&manifest, total)?;
    let tail = if length > total {
        Some(split_region(code, total, funding, &mut vacant)?)
    } else {
        None
    };
    let code_second = split_region(code, page, funding, &mut vacant)?;
    let constants = split_region(code_second, page, funding, &mut vacant)?;
    let stack = split_region(constants, page, funding, &mut vacant)?;
    let fault_page = split_region(stack, page, funding, &mut vacant)?;
    let replacement = split_region(fault_page, page, funding, &mut vacant)?;
    let pages = [code, code_second, constants, stack];
    child.load(pages, page)?;
    syscall::call(REGION_ZERO, fault_page, [0; 4])?;
    let [window_slots, ..] = syscall::call(
        MACHINE_INFO, NULL, [MACHINE_INFO_WINDOW_LIMITS, 0, 0, 0],
    )?;
    let art_windows = window_slots != 0;
    if art_windows && !cfg!(feature = "ipc-benchmark") {
        art::verify(root_space, fault_page, page)?;
    }

    let space = create_object(funding, ObjectType::Space, &mut vacant, 0)?;
    image::Child::map(space, pages, page)?;
    if !cfg!(feature = "ipc-benchmark") {
        let [raw, ..] = syscall::call(
            CAP_DUP,
            constants,
            [u64::from(vacant), u64::from(Rights::READ.bits()), 0, 0],
        )?;
        let descendant = Handle::from_raw(raw);
        let before = syscall::call(POOL_USAGE, funding, [0; 4])?;
        // Cross a mapping registration slab boundary within one leaf table.
        let aliases = (3..55).map(|index| CHILD_ENTRY + index * page);
        for alias in aliases.clone() {
            map(space, descendant, alias, Rights::READ)?;
        }
        if syscall::call(POOL_USAGE, funding, [0; 4])?[1] != before[1] + 2 * page {
            return Err(StatusCode::INTERNAL_FAILURE);
        }
        syscall::call(OBJ_CLOSE, descendant, [0; 4])?;
        syscall::call(CAP_REVOKE, constants, [0; 4])?;
        for alias in aliases {
            if syscall::call(SPACE_QUERY, space, [alias, 0, 0, 0])
                != Err(StatusCode::INVALID_ADDRESS)
            {
                return Err(StatusCode::INTERNAL_FAILURE);
            }
        }
        // The invoker's lineage root remains live after the revoke.
        if syscall::call(POOL_USAGE, funding, [0; 4])? != before {
            return Err(StatusCode::INTERNAL_FAILURE);
        }
        syscall::call(SPACE_QUERY, space, [CHILD_ENTRY + 2 * page, 0, 0, 0])?;
    }

    let [moved_space, ..] = syscall::call(CAP_MOVE, space, [0, 0, take_slot(&mut vacant)?, 0])?;
    if syscall::call(OBJ_INFO, space, [0; 4]) != Err(StatusCode::INVALID_HANDLE) {
        return Err(StatusCode::INTERNAL_FAILURE);
    }
    let space = Handle::from_raw(moved_space);
    let code_rights = (Rights::READ | Rights::EXEC).bits();
    if syscall::call(SPACE_QUERY, space, [CHILD_ENTRY, 0, 0, 0])?
        != [CHILD_ENTRY, page, u64::from(code_rights)]
    {
        return Err(StatusCode::INTERNAL_FAILURE);
    }

    let budget = create_object(funding, ObjectType::Budget, &mut vacant, 0)?;
    let configure_budget = |budget, target| {
        syscall::call(
            BUDGET_CONFIG,
            budget,
            [target, 8_000_000, 10_000_000, u64::from(CHILD_PRIORITY)],
        )
    };
    let child_stack = CHILD_STACK + page - REGISTER_SAVE_AREA;
    if cfg!(feature = "ipc-benchmark") {
        configure_budget(budget, cpu)?;
        let dispatch = benchmark::dispatch()?;
        let art = art_windows
            .then(|| benchmark::art(root_space, fault_page, page))
            .transpose()?;
        let mut ports = [benchmark::Samples { median: 0, maximum: 0 }; 2];
        for (sample, mode) in ports.iter_mut().zip([ECHO, ECHO_REPLY_RECEIVE]) {
            *sample = benchmark::ports(funding, &mut vacant, space, budget, child_stack, mode)?;
        }
        let remote = if let Some(peer) = secondary {
            let remote_budget = create_object(funding, ObjectType::Budget, &mut vacant, 0)?;
            configure_budget(remote_budget, peer)?;
            let result = benchmark::ports(
                funding, &mut vacant, space, remote_budget, child_stack, ECHO_REPLY_RECEIVE,
            )?;
            syscall::call(OBJ_CLOSE, remote_budget, [0; 4])?;
            Some(result)
        } else {
            None
        };
        devices::report_benchmark(
            &manifest, funding, vacant, benchmark::Results { dispatch, ports, remote, art },
        )?;
    } else {
        configure_budget(budget, secondary.unwrap_or(cpu))?;
        check_unstarted_exit_info(funding, vacant)?;
        check_configured_retirement(funding, vacant, space, budget, child_stack)?;
        const EXIT_CODE: u64 = 0x0123_4567_89AB_CDEF;
        for mode in [SPIN, EXIT] {
            let thread = launch_child(
                funding,
                &mut vacant,
                space,
                budget,
                CHILD_STACK + page - REGISTER_SAVE_AREA,
                mode,
                None,
                EXIT_CODE,
            )?;
            let result = if mode == SPIN {
                manage_child(thread)
            } else {
                check_thread_exit(thread, ThreadExit::Exited(EXIT_CODE)).and_then(|()| {
                    if syscall::call(THREAD_START, thread, [0; 4]) == Err(StatusCode::PEER_CLOSED) {
                        Ok(())
                    } else {
                        Err(StatusCode::INTERNAL_FAILURE)
                    }
                })
            };
            if result.is_err() {
                match syscall::call(THREAD_KILL, thread, [0; 4]) {
                    Ok(_) | Err(StatusCode::PEER_CLOSED) => {}
                    Err(error) => return Err(error),
                }
            }
            syscall::call(OBJ_CLOSE, thread, [0; 4])?;
            result?;
        }
        let scratch = vacant;
        check_port_revocation(funding, &mut vacant, space, budget, child_stack)?;
        vacant = scratch;
        check_ports(
            funding,
            &mut vacant,
            space,
            budget,
            CHILD_STACK + page - REGISTER_SAVE_AREA,
        )?;
        let port_scratch = vacant;
        record_ipc::run(
            funding, &mut vacant, space, budget, child_stack, fault_page, root_space, page,
        )?;
        if art_windows {
            vacant = port_scratch;
            record_ipc::lend(
                funding,
                &mut vacant,
                space,
                budget,
                child_stack,
                fault_page,
                page,
            )?;
        }
        vacant = port_scratch;
        check_signals(funding, &mut vacant, space, budget, child_stack)?;
        // The Port and Signal workloads closed their scratch capabilities.
        vacant = scratch;
        faults::run(
            funding,
            &mut vacant,
            space,
            budget,
            child_stack,
            root_space,
            [fault_page, replacement],
            page,
            cpu,
        )?;
        vacant = scratch;
        if art_windows {
            record_ipc::end_lend(
                funding,
                &mut vacant,
                space,
                budget,
                child_stack,
                replacement,
                page,
                cpu,
                fault_page,
            )?;
            vacant = scratch;
        }
        futex::run(
            funding,
            &mut vacant,
            space,
            budget,
            child_stack,
            root_space,
            [fault_page, replacement],
            page,
            cpu,
        )?;
        vacant = scratch;
        detached::run(
            funding,
            &mut vacant,
            space,
            budget,
            child_stack,
            replacement,
            page,
            cpu,
        )?;
        vacant = scratch;
        messages::run(funding, &mut vacant, space, budget, child_stack)?;
        vacant = scratch;
        signal::run(funding, &mut vacant, space, budget, child_stack, page)?;
        check_range_unmap(
            funding,
            space,
            constants,
            root_space,
            manifest_address,
            page,
        )?;
        if let Some(peer) = secondary {
            shared_task::run(funding, vacant, space, [cpu, peer], [fault_page, replacement], page)?;
        }
    }
    syscall::call(SPACE_UNMAP, space, [CHILD_ENTRY, 0, 0, 0])?;
    syscall::call(SPACE_UNMAP, space, [CHILD_ENTRY + page, 0, 0, 0])?;
    syscall::call(SPACE_UNMAP, space, [CHILD_ENTRY + 2 * page, 0, 0, 0])?;
    syscall::call(SPACE_UNMAP, space, [CHILD_STACK, 0, 0, 0])?;
    if syscall::call(SPACE_QUERY, space, [CHILD_ENTRY, 0, 0, 0]) != Err(StatusCode::INVALID_ADDRESS)
    {
        return Err(StatusCode::INTERNAL_FAILURE);
    }
    syscall::call(REGION_MERGE, fault_page, [replacement.raw(), 0, 0, 0])?;
    syscall::call(REGION_MERGE, stack, [fault_page.raw(), 0, 0, 0])?;
    syscall::call(REGION_MERGE, constants, [stack.raw(), 0, 0, 0])?;
    syscall::call(REGION_MERGE, code_second, [constants.raw(), 0, 0, 0])?;
    syscall::call(REGION_MERGE, code, [code_second.raw(), 0, 0, 0])?;
    if let Some(tail) = tail {
        syscall::call(REGION_MERGE, code, [tail.raw(), 0, 0, 0])?;
    }
    for handle in [budget, space] {
        syscall::call(OBJ_CLOSE, handle, [0; 4])?;
    }
    if syscall::call(POOL_USAGE, funding, [0; 4])? != baseline {
        return Err(StatusCode::INTERNAL_FAILURE);
    }
    Ok(0)
}

fn check_cspace_creation(funding: Handle, page: u64, first: u32) -> Result<(), StatusCode> {
    let rights = u64::from((Rights::MANAGE | Rights::QUERY).bits());
    let usage = |pool| syscall::call(POOL_USAGE, pool, [0; 4]);
    let baseline = usage(funding)?;
    let [pool, ..] = syscall::call(
        affine_uf::syscall::POOL_SPLIT, funding, [32 * page, u64::from(first), rights, 0],
    )?;
    let pool = Handle::from_raw(pool);
    let before = usage(pool)?;
    let size = CSpaceSize { initial: 4096, maximum: 4096 }.raw();
    let args = [ObjectType::CSpace as u64, u64::from(first + 1), rights, size];
    if syscall::call(OBJ_CREATE, pool, args) != Err(StatusCode::OUT_OF_POOL)
        || usage(pool)? != before
    {
        return Err(StatusCode::INTERNAL_FAILURE);
    }
    let [table, ..] = syscall::call(OBJ_CREATE, funding, args)?;
    let table = Handle::from_raw(table);
    if syscall::call(OBJ_INFO, table, [0; 4])?[0] != ObjectType::CSpace as u64 {
        return Err(StatusCode::INTERNAL_FAILURE);
    }
    syscall::call(OBJ_CLOSE, table, [0; 4])?;
    syscall::call(affine_uf::syscall::POOL_MERGE, funding, [pool.raw(), 0, 0, 0])?;
    syscall::call(OBJ_CLOSE, pool, [0; 4])?;
    if usage(funding)? != baseline {
        return Err(StatusCode::INTERNAL_FAILURE);
    }
    Ok(())
}

fn check_lineage_reclaim(funding: Handle, page: u64, first: u32) -> Result<(), StatusCode> {
    // A separate Pool capability gets its own lineage. The funding
    // capability can still query the account after that lineage closes.
    let [raw, ..] = syscall::call(
        affine_uf::syscall::POOL_SPLIT,
        funding,
        [
            page,
            u64::from(first),
            u64::from((Rights::QUERY | Rights::DUP).bits()),
            0,
        ],
    )?;
    let root = Handle::from_raw(raw);
    let before = syscall::call(POOL_USAGE, funding, [0; 4])?;
    let rights = u64::from((Rights::QUERY | Rights::DUP).bits());
    let mut source = root;
    for depth in 0..129 {
        let [raw, ..] = syscall::call(
            CAP_DUP,
            source,
            [u64::from(first) + 1 + depth % 2, rights, 0, 0],
        )?;
        syscall::call(OBJ_CLOSE, source, [0; 4])?;
        source = Handle::from_raw(raw);
    }
    let peak = syscall::call(POOL_USAGE, funding, [0; 4])?;
    if peak[1] <= before[1] + page {
        return Err(StatusCode::INTERNAL_FAILURE);
    }
    syscall::call(OBJ_CLOSE, source, [0; 4])?;
    for _ in 0..129 {
        let usage = syscall::call(POOL_USAGE, funding, [0; 4])?;
        if usage == [before[0], before[1] - page, before[2] - page] {
            return Ok(());
        }
        syscall::call(THREAD_YIELD, NULL, [0; 4])?;
    }
    Err(StatusCode::INTERNAL_FAILURE)
}

fn check_revocation(funding: Handle, page: u64, first: u32) -> Result<(), StatusCode> {
    let before = syscall::call(POOL_USAGE, funding, [0; 4])?;
    let rights = Rights::QUERY | Rights::DUP | Rights::REVOKE;
    let derive = |source, index, rights: Rights| {
        syscall::call(
            CAP_DUP,
            source,
            [u64::from(index), u64::from(rights.bits()), 0, 0],
        )
        .map(|[raw, ..]| Handle::from_raw(raw))
    };
    let [raw, ..] = syscall::call(
        affine_uf::syscall::POOL_SPLIT,
        funding,
        [page, u64::from(first), u64::from(rights.bits()), 0],
    )?;
    let root = Handle::from_raw(raw);
    let branch = derive(root, first + 1, rights)?;
    let sibling = derive(root, first + 5, Rights::QUERY)?;
    let mut child = branch;
    for depth in 0..129 {
        let next = derive(child, first + 2 + depth % 2, rights)?;
        if child != branch {
            syscall::call(OBJ_CLOSE, child, [0; 4])?;
        }
        child = next;
    }
    let [table, ..] = syscall::call(
        OBJ_CREATE,
        funding,
        [
            ObjectType::CSpace as u64,
            u64::from(first + 4),
            u64::from(Rights::MANAGE.bits()),
            CSpaceSize {
                initial: 1,
                maximum: 1,
            }
            .raw(),
        ],
    )?;
    let [moved, ..] = syscall::call(CAP_MOVE, child, [0, table, 0, 0])?;
    if syscall::call(CAP_REVOKE, sibling, [0; 4]) != Err(StatusCode::MISSING_RIGHT) {
        return Err(StatusCode::INTERNAL_FAILURE);
    }
    syscall::call(CAP_REVOKE, branch, [0; 4])?;
    if syscall::call(
        CAP_MOVE,
        Handle::from_raw(moved),
        [table, 0, u64::from(first + 2), 0],
    ) != Err(StatusCode::INVALID_HANDLE)
    {
        return Err(StatusCode::INTERNAL_FAILURE);
    }
    syscall::call(OBJ_INFO, sibling, [0; 4])?;
    let replacement = derive(branch, first + 2, Rights::QUERY)?;
    for cap in [replacement, sibling, branch, root, Handle::from_raw(table)] {
        syscall::call(OBJ_CLOSE, cap, [0; 4])?;
    }
    if syscall::call(POOL_USAGE, funding, [0; 4])? != before {
        return Err(StatusCode::INTERNAL_FAILURE);
    }
    Ok(())
}

fn check_range_unmap(
    funding: Handle,
    space: Handle,
    region: Handle,
    root_space: Handle,
    manifest: u64,
    page: u64,
) -> Result<(), StatusCode> {
    let [steps @ 1..=64, 1..=64, 0] =
        syscall::call(MACHINE_INFO, NULL, [MACHINE_INFO_RESTART_LIMITS, 0, 0, 0])?
    else {
        return Err(StatusCode::INTERNAL_FAILURE);
    };
    let baseline = syscall::call(POOL_USAGE, funding, [0; 4])?;
    let start = (1 << 31) - (steps + 2) * page;
    let pages = 2 * steps + 5;
    let end = start + pages * page;
    let length = end - start;
    for address in [start - page, end] {
        map(space, region, address, Rights::READ)?;
    }
    for index in (0..pages).step_by(2) {
        map(space, region, start + index * page, Rights::READ)?;
    }
    for (args, status) in [
        ([start + 1, length, 0, 0], StatusCode::INVALID_ADDRESS),
        ([start, length - 1, 0, 0], StatusCode::INVALID_ADDRESS),
        (
            [u64::MAX - page + 1, page, 0, 0],
            StatusCode::INVALID_ADDRESS,
        ),
        ([start, length, 1, 0], StatusCode::INVALID_ARGUMENT),
    ] {
        if syscall::call(SPACE_UNMAP, space, args) != Err(status) {
            return Err(StatusCode::INTERNAL_FAILURE);
        }
    }

    let unmap = |base, bytes| syscall::call(SPACE_UNMAP, space, [base, bytes, 0, 0]);
    if unmap(start, length)? != [pages.div_ceil(2), 0, 0] || unmap(start, length)? != [0; 3] {
        return Err(StatusCode::INTERNAL_FAILURE);
    }
    for index in 0..pages {
        if syscall::call(SPACE_QUERY, space, [start + index * page, 0, 0, 0])
            != Err(StatusCode::INVALID_ADDRESS)
        {
            return Err(StatusCode::INTERNAL_FAILURE);
        }
    }
    for address in [start - page, end] {
        if syscall::call(SPACE_QUERY, space, [address, 0, 0, 0])?
            != [address, page, u64::from(Rights::READ.bits())]
        {
            return Err(StatusCode::INTERNAL_FAILURE);
        }
        syscall::call(SPACE_UNMAP, space, [address, 0, 0, 0])?;
    }

    // Skip an absent region-second entry before reaching the populated page.
    const REGION_SECOND_SPAN: u64 = 1 << 42;
    map(space, region, 2 * REGION_SECOND_SPAN, Rights::READ)?;
    if unmap(REGION_SECOND_SPAN, REGION_SECOND_SPAN + page)? != [1, 0, 0]
        || unmap(u64::MAX - 2 * page + 1, page)? != [0; 3]
        || syscall::call(SPACE_UNMAP, root_space, [manifest, page, 0, 0])? != [0; 3]
        || syscall::call(SPACE_QUERY, root_space, [manifest, 0, 0, 0])?
            != [manifest, page, u64::from(Rights::READ.bits())]
        || syscall::call(POOL_USAGE, funding, [0; 4])? != baseline
    {
        return Err(StatusCode::INTERNAL_FAILURE);
    }
    Ok(())
}

fn cpu_topology(index: u16) -> Result<CpuTopology, StatusCode> {
    CpuTopology::from_words(syscall::call(
        CPU_TOPOLOGY,
        NULL,
        [u64::from(index), 0, 0, 0],
    )?)
    .ok_or(StatusCode::INTERNAL_FAILURE)
}

pub(crate) fn launch_child(
    funding: Handle,
    vacant: &mut u32,
    space: Handle,
    budget: Handle,
    stack: u64,
    mode: u64,
    grant: Option<(Handle, Rights)>,
    deadline: u64,
) -> Result<Handle, StatusCode> {
    let thread = configure_child(funding, vacant, space, budget, stack, mode, grant, deadline)?;
    syscall::call(THREAD_START, thread, [0; 4])?;
    Ok(thread)
}

fn configure_child(
    funding: Handle,
    vacant: &mut u32,
    space: Handle,
    budget: Handle,
    stack: u64,
    mode: u64,
    grant: Option<(Handle, Rights)>,
    deadline: u64,
) -> Result<Handle, StatusCode> {
    let (cspace, child_handle) = create_child_cspace(funding, vacant, grant)?;
    configure_child_in(
        funding,
        vacant,
        space,
        budget,
        stack,
        cspace,
        [mode, child_handle, deadline, 0, 0],
        0,
    )
}

fn create_child_cspace(
    funding: Handle,
    vacant: &mut u32,
    grant: Option<(Handle, Rights)>,
) -> Result<(Handle, u64), StatusCode> {
    let cspace_size = CSpaceSize {
        initial: 8,
        maximum: 64,
    };
    let cspace = create_object(funding, ObjectType::CSpace, vacant, cspace_size.raw())?;
    let child_handle = if let Some((source, rights)) = grant {
        let [grant, ..] = syscall::call(
            CAP_DUP,
            source,
            [take_slot(vacant)?, u64::from(rights.bits()), 0, 0],
        )?;
        let [handle, ..] =
            syscall::call(CAP_MOVE, Handle::from_raw(grant), [0, cspace.raw(), 0, 0])?;
        handle
    } else {
        0
    };
    Ok((cspace, child_handle))
}

fn configure_child_in(
    funding: Handle,
    vacant: &mut u32,
    space: Handle,
    budget: Handle,
    stack: u64,
    cspace: Handle,
    arguments: [u64; 5],
    lend_slots: u8,
) -> Result<Handle, StatusCode> {
    let thread = create_object(funding, ObjectType::Thread, vacant, 0)?;
    let registers = InitialRegisters {
        entry: CHILD_ENTRY,
        stack,
        priority: CHILD_PRIORITY,
        arguments,
    };
    let configure = |registers: InitialRegisters| {
        let frame = if lend_slots == 0 {
            registers.encode()
        } else {
            registers.encode_with_lend_slots(lend_slots)
        };
        syscall::call(
            THREAD_CONFIG,
            thread,
            [
                space.raw(),
                cspace.raw(),
                budget.raw(),
                frame.as_ptr().addr() as u64,
            ],
        )
    };
    if arguments[0] == SPIN {
        if syscall::call(THREAD_START, thread, [0; 4]) != Err(StatusCode::NOT_QUIESCENT)
            || syscall::call(THREAD_EXIT_INFO, thread, [0; 4]) != Err(StatusCode::WOULD_BLOCK)
            || syscall::call(THREAD_EXIT_INFO, thread, [0, 0, 0, 1])
                != Err(StatusCode::INVALID_ARGUMENT)
            || configure(InitialRegisters {
                entry: CHILD_ENTRY + 1,
                ..registers
            }) != Err(StatusCode::INVALID_ADDRESS)
        {
            return Err(StatusCode::INTERNAL_FAILURE);
        }
    }
    configure(registers)?;
    if syscall::call(OBJ_INFO, cspace, [0; 4]) != Err(StatusCode::INVALID_HANDLE) {
        return Err(StatusCode::INTERNAL_FAILURE);
    }
    Ok(thread)
}

pub(crate) fn create_port(funding: Handle, vacant: &mut u32) -> Result<Handle, StatusCode> {
    let rights = Rights::READ | Rights::WRITE | Rights::DUP | Rights::SET_BADGE | Rights::REVOKE;
    let [port, ..] = syscall::call(
        OBJ_CREATE,
        funding,
        [
            ObjectType::Port as u64,
            take_slot(vacant)?,
            u64::from(rights.bits()),
            0,
        ],
    )?;
    Ok(Handle::from_raw(port))
}

fn check_ports(
    funding: Handle,
    vacant: &mut u32,
    space: Handle,
    budget: Handle,
    stack: u64,
) -> Result<(), StatusCode> {
    let port = create_port(funding, vacant)?;
    let [read_only, ..] = syscall::call(
        CAP_DUP,
        port,
        [take_slot(vacant)?, u64::from(Rights::READ.bits()), 0, 0],
    )?;
    const BADGE: u64 = 0xaff1_0000_0000_beef;
    let [badged, ..] = syscall::call(
        CAP_MINT,
        port,
        [
            take_slot(vacant)?,
            u64::from((Rights::WRITE | Rights::DUP).bits()),
            BADGE,
            0,
        ],
    )?;
    let badged = Handle::from_raw(badged);
    if syscall::call(
        CAP_MINT,
        badged,
        [take_slot(vacant)?, u64::from(Rights::WRITE.bits()), 0, 0],
    ) != Err(StatusCode::MISSING_RIGHT)
    {
        return Err(StatusCode::INTERNAL_FAILURE);
    }
    let read_only = Handle::from_raw(read_only);
    if syscall::call(PORT_CALL, read_only, [0; 4]) != Err(StatusCode::MISSING_RIGHT)
        || syscall::call(
            CAP_DUP,
            read_only,
            [take_slot(vacant)?, u64::from(Rights::WRITE.bits()), 0, 0],
        ) != Err(StatusCode::MISSING_RIGHT)
    {
        return Err(StatusCode::INTERNAL_FAILURE);
    }
    syscall::call(OBJ_CLOSE, read_only, [0; 4])?;

    for mode in [REPLY, EXIT_WITHOUT_REPLY, CALL, CALL_UNTIL_KILLED] {
        let receiver = mode == REPLY || mode == EXIT_WITHOUT_REPLY;
        let rights = if receiver {
            Rights::READ
        } else {
            Rights::WRITE
        };
        let thread = launch_child(
            funding,
            vacant,
            space,
            budget,
            stack,
            mode,
            Some((if receiver { port } else { badged }, rights)),
            if receiver { BADGE } else { 0 },
        )?;
        wait_for_state(thread, ThreadState::WaitingForPort)?;
        if receiver {
            let [a, b, c] = CHILD_REQUEST;
            let expected = if mode == REPLY {
                Ok(CHILD_REPLY)
            } else {
                Err(StatusCode::SERVER_GONE)
            };
            if syscall::call(PORT_CALL, badged, [a, b, c, 0]) != expected {
                return Err(StatusCode::INTERNAL_FAILURE);
            }
        } else {
            let [a, b, c, token] = syscall::call_registers(PORT_RECV, port.raw(), [0; 4])?;
            if [a, b, c] != CHILD_REQUEST
                || token == 0
                || syscall::call_registers(PORT_CALL_INFO, token, [0; 4])? != [BADGE, 0, 0, 0]
            {
                return Err(StatusCode::INTERNAL_FAILURE);
            }
            if syscall::call(PORT_RECV, port, [0; 4]) != Err(StatusCode::BUSY) {
                return Err(StatusCode::INTERNAL_FAILURE);
            }
            if mode == CALL_UNTIL_KILLED {
                syscall::call(THREAD_KILL, thread, [0; 4])?;
                if syscall::call_registers(PORT_CALL_INFO, token, [0; 4])
                    != Err(StatusCode::CALL_CANCELLED)
                    || syscall::call_registers(PORT_REPLY, token, [c, b, a, 0])
                        != Err(StatusCode::CALL_CANCELLED)
                {
                    return Err(StatusCode::INTERNAL_FAILURE);
                }
            } else {
                syscall::call_registers(PORT_REPLY, token, [c, b, a, 0])?;
                if syscall::call_registers(PORT_CALL_INFO, token, [0; 4])
                    != Err(StatusCode::REPLY_CLOSED)
                {
                    return Err(StatusCode::INTERNAL_FAILURE);
                }
            }
        }
        let outcome = if mode == CALL_UNTIL_KILLED {
            ThreadExit::Killed
        } else {
            ThreadExit::Exited(CHILD_SUCCESS)
        };
        check_thread_exit(thread, outcome)?;
        syscall::call(OBJ_CLOSE, thread, [0; 4])?;
    }
    let [now, ..] = syscall::call(TIME_NOW, NULL, [0; 4])?;
    if syscall::call(PORT_CALL, port, [0, 0, 0, now + 3_000_000]) != Err(StatusCode::TIMED_OUT) {
        return Err(StatusCode::INTERNAL_FAILURE);
    }
    let [now, ..] = syscall::call(TIME_NOW, NULL, [0; 4])?;
    if syscall::call(PORT_RECV, port, [0, 0, 0, now + 3_000_000]) != Err(StatusCode::TIMED_OUT) {
        return Err(StatusCode::INTERNAL_FAILURE);
    }

    for mode in [CALL_CANCEL_THEN_RETRY, CALL_TIMEOUT_THEN_RETRY] {
        let [now, ..] = syscall::call(TIME_NOW, NULL, [0; 4])?;
        let deadline = if mode == CALL_TIMEOUT_THEN_RETRY {
            now + 50_000_000
        } else {
            0
        };
        let thread = launch_child(
            funding,
            vacant,
            space,
            budget,
            stack,
            mode,
            Some((port, Rights::WRITE)),
            deadline,
        )?;
        let first = wait_generation(thread, 0)?;
        let [a, b, c, token] = syscall::call_registers(PORT_RECV, port.raw(), [0; 4])?;
        if [a, b, c] != CHILD_REQUEST || token == 0 {
            return Err(StatusCode::INTERNAL_FAILURE);
        }
        if mode == CALL_CANCEL_THEN_RETRY {
            syscall::call(THREAD_CANCEL_WAIT, thread, [first, 0, 0, 0])?;
        }
        let second = wait_generation(thread, first)?;
        if second <= first
            || syscall::call(THREAD_CANCEL_WAIT, thread, [first, 0, 0, 0])
                != Err(StatusCode::NOT_QUIESCENT)
            || syscall::call_registers(PORT_REPLY, token, [c, b, a, 0])
                != Err(StatusCode::CALL_CANCELLED)
        {
            return Err(StatusCode::INTERNAL_FAILURE);
        }
        let [a, b, c, token] = syscall::call_registers(PORT_RECV, port.raw(), [0; 4])?;
        if [a, b, c] != CHILD_REQUEST {
            return Err(StatusCode::INTERNAL_FAILURE);
        }
        syscall::call_registers(PORT_REPLY, token, [c, b, a, 0])?;
        wait_for_child(thread)?;
        syscall::call(OBJ_CLOSE, thread, [0; 4])?;
    }
    syscall::call(OBJ_CLOSE, badged, [0; 4])?;
    syscall::call(OBJ_CLOSE, port, [0; 4])?;
    Ok(())
}

fn check_port_revocation(
    funding: Handle,
    vacant: &mut u32,
    space: Handle,
    budget: Handle,
    stack: u64,
) -> Result<(), StatusCode> {
    let port = create_port(funding, vacant)?;
    let caller = launch_child(
        funding,
        vacant,
        space,
        budget,
        stack,
        CALL_REVOKED,
        Some((port, Rights::WRITE)),
        0,
    )?;
    wait_for_state(caller, ThreadState::WaitingForPort)?;
    syscall::call(CAP_REVOKE, port, [0; 4])?;
    wait_for_child(caller)?;
    syscall::call(OBJ_CLOSE, caller, [0; 4])?;

    let caller = launch_child(
        funding,
        vacant,
        space,
        budget,
        stack,
        CALL_REVOKED,
        Some((port, Rights::WRITE)),
        0,
    )?;
    let [authority, ..] = syscall::call(
        CAP_DUP,
        port,
        [
            take_slot(vacant)?,
            u64::from((Rights::READ | Rights::REVOKE | Rights::DUP).bits()),
            0,
            0,
        ],
    )?;
    let branch = Handle::from_raw(authority);
    let [read, ..] = syscall::call(
        CAP_DUP,
        branch,
        [take_slot(vacant)?, u64::from(Rights::READ.bits()), 0, 0],
    )?;
    let [a, b, c, token] = syscall::call_registers(PORT_RECV, read, [0; 4])?;
    if [a, b, c] != CHILD_REQUEST {
        return Err(StatusCode::INTERNAL_FAILURE);
    }
    let [reply, ..] = syscall::call_registers(
        affine_uf::syscall::REPLY_DETACH,
        token,
        [take_slot(vacant)?, 0, 0, 0],
    )?;
    syscall::call(OBJ_CLOSE, Handle::from_raw(read), [0; 4])?;
    syscall::call(CAP_REVOKE, branch, [0; 4])?;
    if syscall::call(
        affine_uf::syscall::REPLY_SEND,
        Handle::from_raw(reply),
        [0; 4],
    ) != Err(StatusCode::CALL_CANCELLED)
    {
        return Err(StatusCode::INTERNAL_FAILURE);
    }
    wait_for_child(caller)?;
    for cap in [caller, branch, port] {
        syscall::call(OBJ_CLOSE, cap, [0; 4])?;
    }
    Ok(())
}

fn check_signals(
    funding: Handle,
    vacant: &mut u32,
    space: Handle,
    budget: Handle,
    stack: u64,
) -> Result<(), StatusCode> {
    let port = create_port(funding, vacant)?;
    let create_signal = |vacant: &mut u32| {
        let rights = Rights::WRITE | Rights::MANAGE | Rights::QUERY | Rights::DUP;
        let [handle, ..] = syscall::call(
            OBJ_CREATE,
            funding,
            [
                ObjectType::Signal as u64,
                take_slot(vacant)?,
                u64::from(rights.bits()),
                0,
            ],
        )?;
        Ok::<_, StatusCode>(Handle::from_raw(handle))
    };
    let signal = create_signal(vacant)?;
    let other = create_signal(vacant)?;
    let raise = |signal, bits| syscall::call(SIGNAL_RAISE, signal, [bits, 0, 0, 0]);
    let bind = |signal, badge| syscall::call(SIGNAL_BIND, signal, [port.raw(), badge, 0, 0]);
    let receive = || syscall::call_registers(PORT_RECV, port.raw(), [0; 4]);
    let [query, ..] = syscall::call(
        CAP_DUP,
        signal,
        [take_slot(vacant)?, u64::from(Rights::QUERY.bits()), 0, 0],
    )?;
    let query = Handle::from_raw(query);
    if raise(query, 1) != Err(StatusCode::MISSING_RIGHT)
        || bind(query, SIGNAL_BADGE) != Err(StatusCode::MISSING_RIGHT)
    {
        return Err(StatusCode::INTERNAL_FAILURE);
    }
    syscall::call(OBJ_CLOSE, query, [0; 4])?;

    raise(signal, 0b011)?;
    bind(signal, SIGNAL_BADGE)?;
    if bind(signal, 0) != Err(StatusCode::BUSY) {
        return Err(StatusCode::INTERNAL_FAILURE);
    }
    bind(other, SIGNAL_BADGE + 1)?;
    raise(signal, 0b110)?;
    if syscall::call(SIGNAL_CLEAR, signal, [0b010, 0, 0, 0])? != [0b010, 0, 0]
        || receive()? != [SIGNAL_LABEL, SIGNAL_BADGE, 0b101, 0]
    {
        return Err(StatusCode::INTERNAL_FAILURE);
    }

    let caller = launch_child(
        funding,
        vacant,
        space,
        budget,
        stack,
        TWO_CALLS,
        Some((port, Rights::WRITE)),
        0,
    )?;
    let first_generation = wait_generation(caller, 0)?;
    raise(signal, 4)?;
    raise(other, 8)?;
    // The previous receive was a Signal, so the queued caller goes first.
    let [a, b, c, token] = receive()?;
    if [a, b, c] != CHILD_REQUEST || token == 0 {
        return Err(StatusCode::INTERNAL_FAILURE);
    }
    if syscall::call_registers(PORT_REPLY_RECV, token, [c, b, a, port.raw()])?
        != [SIGNAL_LABEL, SIGNAL_BADGE, 4, 0]
    {
        return Err(StatusCode::INTERNAL_FAILURE);
    }
    wait_generation(caller, first_generation)?;
    let [a, b, c, token] = receive()?;
    if [a, b, c] != CHILD_REQUEST || token == 0 {
        return Err(StatusCode::INTERNAL_FAILURE);
    }
    syscall::call_registers(PORT_REPLY, token, [c, b, a, 0])?;
    if receive()? != [SIGNAL_LABEL, SIGNAL_BADGE + 1, 8, 0] {
        return Err(StatusCode::INTERNAL_FAILURE);
    }
    wait_for_child(caller)?;
    syscall::call(OBJ_CLOSE, caller, [0; 4])?;

    let receiver = launch_child(
        funding,
        vacant,
        space,
        budget,
        stack,
        RECEIVE_SIGNAL,
        Some((port, Rights::READ)),
        0,
    )?;
    wait_generation(receiver, 1)?;
    raise(signal, SIGNAL_BITS)?;
    wait_for_child(receiver)?;
    syscall::call(OBJ_CLOSE, receiver, [0; 4])?;

    let arm = |deadline| syscall::call(SIGNAL_ARM, signal, [deadline, 0, 0, 0]);
    let [now, ..] = syscall::call(TIME_NOW, NULL, [0; 4])?;
    arm(now + 15_000_000)?;
    arm(0)?;
    if receive()? != [SIGNAL_LABEL, SIGNAL_BADGE, SIGNAL_TIMER_BIT, 0] {
        return Err(StatusCode::INTERNAL_FAILURE);
    }
    let [now, ..] = syscall::call(TIME_NOW, NULL, [0; 4])?;
    arm(now + 5_000_000)?;
    arm(u64::MAX)?;
    if syscall::call(PORT_RECV, port, [0, 0, 0, now + 25_000_000]) != Err(StatusCode::TIMED_OUT) {
        return Err(StatusCode::INTERNAL_FAILURE);
    }

    let [now, ..] = syscall::call(TIME_NOW, NULL, [0; 4])?;
    let armer = launch_child(
        funding,
        vacant,
        space,
        budget,
        stack,
        ARM_SIGNAL,
        Some((signal, Rights::MANAGE)),
        0,
    )?;
    let timer = syscall::call_registers(PORT_RECV, port.raw(), [0, 0, 0, now + 200_000_000])?;
    let [delivered, ..] = syscall::call(TIME_NOW, NULL, [0; 4])?;
    if timer != [SIGNAL_LABEL, SIGNAL_BADGE, SIGNAL_TIMER_BIT, 0]
        || delivered.saturating_sub(now) < 10_000_000
    {
        return Err(StatusCode::INTERNAL_FAILURE);
    }
    wait_for_child(armer)?;
    syscall::call(OBJ_CLOSE, armer, [0; 4])?;

    let [now, ..] = syscall::call(TIME_NOW, NULL, [0; 4])?;
    arm(now + 5_000_000)?;
    raise(signal, 32)?;
    syscall::call(OBJ_CLOSE, signal, [0; 4])?;
    raise(other, 64)?;
    if syscall::call(SIGNAL_CLEAR, other, [64, 0, 0, 0])? != [64, 0, 0] {
        return Err(StatusCode::INTERNAL_FAILURE);
    }
    let [now, ..] = syscall::call(TIME_NOW, NULL, [0; 4])?;
    if syscall::call(PORT_RECV, port, [0, 0, 0, now + 15_000_000]) != Err(StatusCode::TIMED_OUT) {
        return Err(StatusCode::INTERNAL_FAILURE);
    }
    // A binding retains the Port even after its last capability closes.
    syscall::call(OBJ_CLOSE, port, [0; 4])?;
    raise(other, 128)?;
    syscall::call(OBJ_CLOSE, other, [0; 4])?;
    Ok(())
}

fn wait_generation(thread: Handle, previous: u64) -> Result<u64, StatusCode> {
    let [start, ..] = syscall::call(TIME_NOW, NULL, [0; 4])?;
    loop {
        let [generation, ..] = syscall::call(THREAD_WAIT_INFO, thread, [0; 4])?;
        if generation > previous {
            return Ok(generation);
        }
        let [now, ..] = syscall::call(TIME_NOW, NULL, [0; 4])?;
        if now.saturating_sub(start) >= 1_000_000_000 {
            return Err(StatusCode::TIMED_OUT);
        }
        syscall::call(THREAD_YIELD, NULL, [0; 4])?;
    }
}

pub(crate) fn wait_for_state(thread: Handle, wanted: ThreadState) -> Result<(), StatusCode> {
    let [start, ..] = syscall::call(TIME_NOW, NULL, [0; 4])?;
    loop {
        match syscall::call(THREAD_REGS, thread, [0; 4]) {
            Ok([state, ..]) if state == wanted as u64 => return Ok(()),
            Ok([state, ..]) if state == ThreadState::Faulted as u64 => {
                return Err(StatusCode::FAULT);
            }
            Ok(_) | Err(StatusCode::BUSY) => {}
            Err(error) => return Err(error),
        }
        let [now, ..] = syscall::call(TIME_NOW, NULL, [0; 4])?;
        if now.saturating_sub(start) >= 1_000_000_000 {
            return Err(StatusCode::TIMED_OUT);
        }
        syscall::call(THREAD_YIELD, NULL, [0; 4])?;
    }
}

fn manage_child(thread: Handle) -> Result<(), StatusCode> {
    syscall::call(THREAD_STOP, thread, [0; 4])?;
    let saved = syscall::call(THREAD_REGS, thread, [0; 4])?;
    if saved[0] != ThreadState::Stopped as u64 {
        return Err(StatusCode::INTERNAL_FAILURE);
    }
    syscall::call(THREAD_STOP, thread, [0; 4])?;
    if syscall::call(THREAD_REGS, thread, [0; 4])? != saved {
        return Err(StatusCode::INTERNAL_FAILURE);
    }
    if syscall::call(
        THREAD_SET_PRIORITY,
        thread,
        [u64::from(CHILD_PRIORITY) + 1, 0, 0, 0],
    ) != Err(StatusCode::MISSING_RIGHT)
    {
        return Err(StatusCode::INTERNAL_FAILURE);
    }
    syscall::call(
        THREAD_SET_PRIORITY,
        thread,
        [u64::from(CHILD_PRIORITY) - 1, 0, 0, 0],
    )?;
    syscall::call(THREAD_RESUME, thread, [0; 4])?;
    let [state, ..] = syscall::call(THREAD_REGS, thread, [0; 4])?;
    if state != ThreadState::Runnable as u64 && state != ThreadState::BudgetDeferred as u64 {
        return Err(StatusCode::INTERNAL_FAILURE);
    }
    if syscall::call(THREAD_RESUME, thread, [0; 4]) != Err(StatusCode::NOT_QUIESCENT) {
        return Err(StatusCode::INTERNAL_FAILURE);
    }
    syscall::call(THREAD_KILL, thread, [0; 4])?;
    if syscall::call(THREAD_REGS, thread, [0; 4]) != Err(StatusCode::PEER_CLOSED) {
        return Err(StatusCode::INTERNAL_FAILURE);
    }
    check_thread_exit(thread, ThreadExit::Killed)
}

fn wait_for_child(thread: Handle) -> Result<(), StatusCode> {
    check_thread_exit(thread, ThreadExit::Exited(CHILD_SUCCESS))
}

fn check_unstarted_exit_info(funding: Handle, slot: u32) -> Result<(), StatusCode> {
    let create = |rights: Rights| {
        syscall::call(
            OBJ_CREATE,
            funding,
            [
                ObjectType::Thread as u64,
                u64::from(slot),
                u64::from(rights.bits()),
                0,
            ],
        )
        .map(|[raw, ..]| Handle::from_raw(raw))
    };
    let thread = create(Rights::MANAGE)?;
    if syscall::call(THREAD_EXIT_INFO, thread, [0; 4]) != Err(StatusCode::MISSING_RIGHT) {
        return Err(StatusCode::INTERNAL_FAILURE);
    }
    syscall::call(OBJ_CLOSE, thread, [0; 4])?;
    let thread = create(Rights::MANAGE | Rights::QUERY)?;
    if syscall::call(THREAD_EXIT_INFO, thread, [0; 4]) != Err(StatusCode::WOULD_BLOCK) {
        return Err(StatusCode::INTERNAL_FAILURE);
    }
    syscall::call(THREAD_KILL, thread, [0; 4])?;
    for _ in 0..2 {
        if syscall::call(THREAD_EXIT_INFO, thread, [0; 4])? != ThreadExit::Killed.words() {
            return Err(StatusCode::INTERNAL_FAILURE);
        }
    }
    syscall::call(OBJ_CLOSE, thread, [0; 4])?;
    if syscall::call(THREAD_EXIT_INFO, thread, [0; 4]) != Err(StatusCode::INVALID_HANDLE) {
        return Err(StatusCode::INTERNAL_FAILURE);
    }
    Ok(())
}

pub(crate) fn check_thread_exit(thread: Handle, expected: ThreadExit) -> Result<(), StatusCode> {
    const WAIT_NS: u64 = 1_000_000_000;
    let [started, ..] = syscall::call(TIME_NOW, NULL, [0; 4])?;
    loop {
        match syscall::call(THREAD_EXIT_INFO, thread, [0; 4]) {
            Ok(words) if ThreadExit::from_words(words) == Some(expected) => return Ok(()),
            Ok(_) => return Err(StatusCode::INTERNAL_FAILURE),
            Err(StatusCode::WOULD_BLOCK) => {
                let [now, ..] = syscall::call(TIME_NOW, NULL, [0; 4])?;
                if now.saturating_sub(started) >= WAIT_NS {
                    return Err(StatusCode::TIMED_OUT);
                }
                syscall::call(THREAD_YIELD, NULL, [0; 4])?;
            }
            Err(error) => return Err(error),
        }
    }
}

fn check_configured_retirement(
    funding: Handle,
    vacant: u32,
    space: Handle,
    budget: Handle,
    stack: u64,
) -> Result<(), StatusCode> {
    let before = syscall::call(POOL_USAGE, funding, [0; 4])?;
    for kill in [true, false] {
        let mut slots = vacant;
        let thread = configure_child(funding, &mut slots, space, budget, stack, EXIT, None, 0)?;
        if syscall::call(THREAD_REGS, thread, [0; 4])?
            != [ThreadState::Configured as u64, CHILD_ENTRY, stack]
        {
            return Err(StatusCode::INTERNAL_FAILURE);
        }
        if kill {
            syscall::call(THREAD_KILL, thread, [0; 4])?;
            check_thread_exit(thread, ThreadExit::Killed)?;
            if syscall::call(THREAD_START, thread, [0; 4]) != Err(StatusCode::PEER_CLOSED) {
                return Err(StatusCode::INTERNAL_FAILURE);
            }
        }
        syscall::call(OBJ_CLOSE, thread, [0; 4])?;
        if syscall::call(POOL_USAGE, funding, [0; 4])? != before {
            return Err(StatusCode::INTERNAL_FAILURE);
        }
    }
    Ok(())
}

fn find_region(manifest: &Manifest<'_>, required: u64) -> Result<(Handle, u64), StatusCode> {
    for grant in manifest
        .grants()
        .filter(|entry| entry.kind() == Some(ObjectType::Region))
    {
        let region = grant.handle;
        let [length, _, _] = syscall::call(REGION_INFO, region, [0; 4])?;
        if length >= required {
            return Ok((region, length));
        }
    }
    Err(StatusCode::OUT_OF_FRAMES)
}

pub(crate) fn take_slot(vacant: &mut u32) -> Result<u64, StatusCode> {
    let slot = *vacant;
    *vacant = slot.checked_add(1).ok_or(StatusCode::LIMIT_EXCEEDED)?;
    Ok(u64::from(slot))
}

fn split_region(
    region: Handle,
    offset: u64,
    funding: Handle,
    vacant: &mut u32,
) -> Result<Handle, StatusCode> {
    let [handle, ..] = syscall::call(
        REGION_SPLIT,
        region,
        [offset, take_slot(vacant)?, funding.raw(), 0],
    )?;
    Ok(Handle::from_raw(handle))
}

fn create_object(
    funding: Handle,
    kind: ObjectType,
    vacant: &mut u32,
    parameters: u64,
) -> Result<Handle, StatusCode> {
    let rights = Rights::MANAGE | Rights::QUERY;
    let [handle, ..] = syscall::call(
        OBJ_CREATE,
        funding,
        [
            kind as u64,
            take_slot(vacant)?,
            u64::from(rights.bits()),
            parameters,
        ],
    )?;
    Ok(Handle::from_raw(handle))
}

fn map(space: Handle, region: Handle, address: u64, rights: Rights) -> Result<(), StatusCode> {
    syscall::call(
        SPACE_MAP,
        space,
        [address, region.raw(), 0, u64::from(rights.bits())],
    )?;
    Ok(())
}

#[panic_handler]
fn panic(_info: &PanicInfo<'_>) -> ! {
    syscall::exit(u64::MAX)
}
