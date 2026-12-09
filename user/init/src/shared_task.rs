// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

use crate::{
    CHILD_ENTRY, CHILD_PRIORITY, CHILD_STACK, NULL, REGISTER_SAVE_AREA, check_thread_exit,
    create_object, create_port, faults, launch_child, map, take_slot, wait_for_child,
    wait_for_state, workload::*,
};
use affine_uf::{
    fault::{Actions, Class},
    object::{CSpaceSize, Handle, ObjectType, Rights},
    status::StatusCode,
    syscall::{
        self,         BUDGET_CONFIG, CAP_DUP, CAP_MOVE, OBJ_CLOSE, OBJ_INFO, POOL_SPLIT, POOL_USAGE,
        PORT_MESSAGE, PORT_RECV, REGION_ZERO, SPACE_PROTECT, SPACE_QUERY, SPACE_UNMAP,
        THREAD_KILL, THREAD_SET_FAULT, THREAD_START, THREAD_YIELD, TIME_NOW,
    },
    task::TaskState,
    thread::{InitialRegisters, ThreadExit, ThreadState},
};

use affine_conformance::{
    FAULT_CLOSE_ORDERS, FaultCloseOrder, Publication, Step, TASK_CLOSE, TASK_PUBLICATION, Thread,
};
use affine_uf::{fault::map_and_retry, task};

const WAIT_NS: u64 = 2_000_000_000;
const RIGHTS: Rights = Rights::MANAGE.union(Rights::QUERY);
const SPACE_EDIT_READY: u64 = 0xAFC2;

pub(super) fn run(
    funding: Handle,
    mut vacant: u32,
    space: Handle,
    [local, remote]: [u64; 2],
    scratch: [Handle; 2],
    page: u64,
) -> Result<(), StatusCode> {
    let usage = || syscall::call(POOL_USAGE, funding, [0; 4]);
    let baseline = usage()?;
    let stacks = [CHILD_STACK, CHILD_STACK + page, CHILD_STACK + 2 * page];
    let stack = |index: usize| stacks[index] + page - REGISTER_SAVE_AREA;
    for (address, region) in stacks[1..].iter().zip(scratch) {
        syscall::call(REGION_ZERO, region, [0; 4])?;
        map(space, region, *address, Rights::READ | Rights::WRITE)?;
    }
    let remote_budget = create_budget(funding, &mut vacant, remote)?;
    close_with_pending_fault(
        funding, &mut vacant, space, remote_budget, stack(0), scratch[0], page,
    )?;

    let requests = create_port(funding, &mut vacant)?;
    let ready = create_port(funding, &mut vacant)?;
    let table = create_table(funding, &mut vacant)?;
    let port = grant(&mut vacant, table, 0, requests, Rights::READ)?;
    let report = grant(&mut vacant, table, 1, ready, Rights::WRITE)?;
    let task = publish_task(funding, &mut vacant, space, table, page)?;

    let holder_budget = create_budget(funding, &mut vacant, remote)?;
    let local_budget = create_budget(funding, &mut vacant, local)?;
    let client_budget = create_budget(funding, &mut vacant, local)?;
    let late_start_budget = create_budget(funding, &mut vacant, remote)?;
    let holder = create_object(funding, ObjectType::Thread, &mut vacant, 0)?;
    configure(
        holder,
        task,
        holder_budget,
        stack(1),
        [HOLD_TASK_REPLY, port, report, 0, 0],
    )?;
    syscall::call(THREAD_START, holder, [0; 4])?;
    wait_for_state(holder, ThreadState::WaitingForPort)?;

    let edit_peer = create_object(funding, ObjectType::Thread, &mut vacant, 0)?;
    configure(
        edit_peer,
        task,
        remote_budget,
        stack(0),
        [SPIN, report, SPACE_EDIT_READY, 0, 0],
    )?;
    syscall::call(THREAD_START, edit_peer, [0; 4])?;
    let [ready_word, ready_detail, _, kind] = receive(ready)?;
    if [ready_word, ready_detail, kind] != [SPACE_EDIT_READY, 0, PORT_MESSAGE] {
        return Err(StatusCode::INTERNAL_FAILURE);
    }
    syscall::call(
        SPACE_PROTECT,
        space,
        [
            stacks[2],
            scratch[1].raw(),
            u64::from(Rights::READ.bits()),
            0,
        ],
    )?;
    if syscall::call(SPACE_QUERY, space, [stacks[2], 0, 0, 0])?
        != [stacks[2], page, u64::from(Rights::READ.bits())]
    {
        return Err(StatusCode::INTERNAL_FAILURE);
    }
    syscall::call(
        SPACE_PROTECT,
        space,
        [
            stacks[2],
            scratch[1].raw(),
            u64::from((Rights::READ | Rights::WRITE).bits()),
            0,
        ],
    )?;
    syscall::call(THREAD_KILL, edit_peer, [0; 4])?;
    check_thread_exit(edit_peer, ThreadExit::Killed)?;
    syscall::call(OBJ_CLOSE, edit_peer, [0; 4])?;

    let first = create_object(funding, ObjectType::Thread, &mut vacant, 0)?;
    configure(
        first,
        task,
        local_budget,
        stack(0),
        [SEND_MESSAGE, report, 0, 0, 0],
    )?;
    syscall::call(THREAD_START, first, [0; 4])?;
    let [a, b, _, kind] = receive(ready)?;
    if [a, b] != MESSAGE_WORDS || kind != PORT_MESSAGE {
        return Err(StatusCode::INTERNAL_FAILURE);
    }
    wait_for_child(first)?;
    wait_task(task, TaskState::Open, 1)?;
    syscall::call(OBJ_CLOSE, first, [0; 4])?;

    let client = launch_child(
        funding,
        &mut vacant,
        space,
        client_budget,
        stack(2),
        CALL_WITHOUT_SERVER,
        Some((requests, Rights::WRITE)),
        0,
    )?;
    let [a, _, _, kind] = receive(ready)?;
    if a != TASK_REPLY_HELD || kind != PORT_MESSAGE {
        return Err(StatusCode::INTERNAL_FAILURE);
    }

    let starting = create_object(funding, ObjectType::Thread, &mut vacant, 0)?;
    let never_started = create_object(funding, ObjectType::Thread, &mut vacant, 0)?;
    let late = create_object(funding, ObjectType::Thread, &mut vacant, 0)?;
    let member = |member| match member {
        Thread::Holder => (holder, holder_budget),
        Thread::Starting => (starting, remote_budget),
        Thread::Unstarted => (never_started, late_start_budget),
        Thread::Late => (late, local_budget),
    };
    for step in TASK_CLOSE {
        match *step {
            Step::Configure(thread, expected) => {
                let (thread, budget) = member(thread);
                check_status(
                    configure(thread, task, budget, stack(0), [SPIN, 0, 0, 0, 0]),
                    expected,
                )?;
            }
            Step::Start(thread, expected) => {
                let (thread, _) = member(thread);
                check_status(syscall::call(THREAD_START, thread, [0; 4]), expected)?;
            }
            Step::Close => task::close(task)?,
            Step::Observe(state, count) => wait_task(task, state, count)?,
            Step::Killed(thread) => check_thread_exit(member(thread).0, ThreadExit::Killed)?,
        }
    }
    for thread in [holder, starting, never_started, late] {
        syscall::call(OBJ_CLOSE, thread, [0; 4])?;
    }
    wait_for_child(client)?;
    syscall::call(OBJ_CLOSE, client, [0; 4])?;
    syscall::call(OBJ_CLOSE, task, [0; 4])?;

    // Dropping the administration capability starts close even if a
    // configured member has never entered a scheduler queue.
    let table = create_table(funding, &mut vacant)?;
    let task = create_task(funding, &mut vacant, space, table)?;
    let orphan = create_object(funding, ObjectType::Thread, &mut vacant, 0)?;
    configure(orphan, task, local_budget, stack(0), [SPIN, 0, 0, 0, 0])?;
    syscall::call(OBJ_CLOSE, task, [0; 4])?;
    check_thread_exit(orphan, ThreadExit::Killed)?;
    syscall::call(OBJ_CLOSE, orphan, [0; 4])?;

    for handle in [
        requests,
        ready,
        holder_budget,
        local_budget,
        client_budget,
        remote_budget,
        late_start_budget,
    ] {
        syscall::call(OBJ_CLOSE, handle, [0; 4])?;
    }
    for (address, region) in stacks[1..].iter().zip(scratch) {
        syscall::call(SPACE_UNMAP, space, [*address, 0, 0, 0])?;
        syscall::call(REGION_ZERO, region, [0; 4])?;
    }
    until(|| Ok(usage()? == baseline))
}

fn close_with_pending_fault(
    funding: Handle,
    vacant: &mut u32,
    space: Handle,
    budget: Handle,
    stack: u64,
    backing: Handle,
    page: u64,
) -> Result<(), StatusCode> {
    let port = create_port(funding, vacant)?;
    let query = || syscall::call(SPACE_QUERY, space, [FAULT_PAGE, 0, 0, 0]);
    let usage = || syscall::call(POOL_USAGE, funding, [0; 4]);
    let baseline = usage()?;

    for &order in FAULT_CLOSE_ORDERS {
        let table = create_table(funding, vacant)?;
        let task = create_task(funding, vacant, space, table)?;
        let thread = create_object(funding, ObjectType::Thread, vacant, 0)?;
        configure(thread, task, budget, stack, [PAGE_FAULT, 0, 0, 0, 0])?;
        syscall::call(
            THREAD_SET_FAULT,
            thread,
            [port.raw(), u64::from(Actions::RETRY.bits()), 0, 0],
        )?;
        syscall::call(THREAD_START, thread, [0; 4])?;
        let (token, _) = faults::receive(port, thread, Class::Page, Actions::RETRY, 1)?;
        let resolve = || map_and_retry(token, space, backing, 0, Rights::READ);

        match order {
            FaultCloseOrder::CloseBeforeReply => {
                task::close(task)?;
                check_status(resolve(), StatusCode::FAULT_CLOSED)?;
                check_status(query(), StatusCode::INVALID_ADDRESS)?;
                check_thread_exit(thread, ThreadExit::Killed)?;
            }
            FaultCloseOrder::ReplyBeforeClose => {
                resolve()?;
                wait_for_child(thread)?;
                if query()? != [FAULT_PAGE, page, u64::from(Rights::READ.bits())] {
                    return Err(StatusCode::INTERNAL_FAILURE);
                }
                task::close(task)?;
                syscall::call(SPACE_UNMAP, space, [FAULT_PAGE, 0, 0, 0])?;
            }
        }
        wait_task(task, TaskState::Closed, 0)?;
        syscall::call(OBJ_CLOSE, thread, [0; 4])?;
        syscall::call(OBJ_CLOSE, task, [0; 4])?;
        until(|| Ok(usage()? == baseline))?;
    }
    syscall::call(OBJ_CLOSE, port, [0; 4])?;
    Ok(())
}

fn create_table(funding: Handle, slots: &mut u32) -> Result<Handle, StatusCode> {
    create_object(
        funding,
        ObjectType::CSpace,
        slots,
        CSpaceSize {
            initial: 8,
            maximum: 8,
        }
        .raw(),
    )
}

fn publish_task(
    funding: Handle,
    slots: &mut u32,
    space: Handle,
    table: Handle,
    page: u64,
) -> Result<Handle, StatusCode> {
    let destination = take_slot(slots)? as u32;
    // Observe the generation before the failures by cycling a Budget
    // through the slot once. Root workloads reuse this range.
    let mut probe_slot = destination;
    let probe = create_object(funding, ObjectType::Budget, &mut probe_slot, 0)?;
    syscall::call(OBJ_CLOSE, probe, [0; 4])?;
    let expected = Handle::new(destination, probe.generation() + 1);
    let mut task = NULL;
    let mut original = NULL;
    for step in TASK_PUBLICATION {
        match step {
            Publication::RejectOccupiedSlot => {
                check_status(
                    task::create(funding, space, table, table.index(), RIGHTS),
                    StatusCode::BUSY,
                )?;
                if syscall::call(OBJ_INFO, table, [0; 4])?[0] != ObjectType::CSpace as u64 {
                    return Err(StatusCode::INTERNAL_FAILURE);
                }
            }
            Publication::RejectExhaustedPool => {
                reject_exhausted_pool(funding, *slots, space, table, destination, page)?;
            }
            Publication::Create => {
                original = task::create(funding, space, table, destination, RIGHTS)?;
                if original != expected {
                    return Err(StatusCode::INTERNAL_FAILURE);
                }
                task = original;
            }
            Publication::CheckConsumedCSpace => {
                check_status(
                    syscall::call(OBJ_INFO, table, [0; 4]),
                    StatusCode::INVALID_HANDLE,
                )?;
                if syscall::call(OBJ_INFO, task, [0; 4])?[0] != ObjectType::Task as u64 {
                    return Err(StatusCode::INTERNAL_FAILURE);
                }
            }
            Publication::Move => {
                let [handle, ..] =
                    syscall::call(CAP_MOVE, task, [0, 0, u64::from(table.index()), 0])?;
                task = Handle::from_raw(handle);
            }
            Publication::CheckMovedTask => {
                check_status(task::info(original), StatusCode::INVALID_HANDLE)?;
                check_status(
                    syscall::call(OBJ_INFO, table, [0; 4]),
                    StatusCode::INVALID_HANDLE,
                )?;
                if task::info(task)? != (TaskState::Open, 0) {
                    return Err(StatusCode::INTERNAL_FAILURE);
                }
            }
        }
    }
    Ok(task)
}

fn reject_exhausted_pool(
    funding: Handle,
    mut scratch: u32,
    space: Handle,
    table: Handle,
    destination: u32,
    page: u64,
) -> Result<(), StatusCode> {
    let before = syscall::call(POOL_USAGE, funding, [0; 4])?;
    let [raw, ..] = syscall::call(
        POOL_SPLIT,
        funding,
        [page, take_slot(&mut scratch)?, u64::from(RIGHTS.bits()), 0],
    )?;
    let pool = Handle::from_raw(raw);
    let filler = create_object(pool, ObjectType::Budget, &mut scratch, 0)?;
    let full = syscall::call(POOL_USAGE, pool, [0; 4])?;
    check_status(
        task::create(pool, space, table, destination, RIGHTS),
        StatusCode::OUT_OF_POOL,
    )?;
    if syscall::call(POOL_USAGE, pool, [0; 4])? != full
        || syscall::call(OBJ_INFO, table, [0; 4])?[0] != ObjectType::CSpace as u64
    {
        return Err(StatusCode::INTERNAL_FAILURE);
    }
    for handle in [filler, pool] {
        syscall::call(OBJ_CLOSE, handle, [0; 4])?;
    }
    if syscall::call(POOL_USAGE, funding, [0; 4])? != before {
        return Err(StatusCode::INTERNAL_FAILURE);
    }
    Ok(())
}

fn check_status<T>(result: Result<T, StatusCode>, expected: StatusCode) -> Result<(), StatusCode> {
    let actual = result.err().unwrap_or(StatusCode::OK);
    if actual != expected {
        return Err(if actual == StatusCode::OK {
            StatusCode::INTERNAL_FAILURE
        } else {
            actual
        });
    }
    Ok(())
}

fn create_task(
    funding: Handle,
    slots: &mut u32,
    space: Handle,
    table: Handle,
) -> Result<Handle, StatusCode> {
    task::create(funding, space, table, take_slot(slots)? as u32, RIGHTS)
}

fn grant(
    slots: &mut u32,
    table: Handle,
    index: u64,
    source: Handle,
    rights: Rights,
) -> Result<u64, StatusCode> {
    let [handle, ..] = syscall::call(
        CAP_DUP,
        source,
        [take_slot(slots)?, u64::from(rights.bits()), 0, 0],
    )?;
    let [moved, ..] = syscall::call(
        CAP_MOVE,
        Handle::from_raw(handle),
        [0, table.raw(), index, 0],
    )?;
    Ok(moved)
}

fn create_budget(funding: Handle, slots: &mut u32, cpu: u64) -> Result<Handle, StatusCode> {
    let budget = create_object(funding, ObjectType::Budget, slots, 0)?;
    syscall::call(
        BUDGET_CONFIG,
        budget,
        [cpu, 8_000_000, 10_000_000, u64::from(CHILD_PRIORITY)],
    )?;
    Ok(budget)
}

fn configure(
    thread: Handle,
    task: Handle,
    budget: Handle,
    stack: u64,
    arguments: [u64; 5],
) -> Result<(), StatusCode> {
    let registers = InitialRegisters {
        entry: CHILD_ENTRY,
        stack,
        priority: CHILD_PRIORITY,
        arguments,
    };
    task::configure(thread, task, budget, registers, 0)
}

fn receive(port: Handle) -> Result<[u64; 4], StatusCode> {
    let [now, ..] = syscall::call(TIME_NOW, NULL, [0; 4])?;
    syscall::call_registers(PORT_RECV, port.raw(), [0, 0, 0, now + WAIT_NS])
}

pub(super) fn wait_task(task: Handle, state: TaskState, count: u64) -> Result<(), StatusCode> {
    until(|| Ok(task::info(task)? == (state, count)))
}

fn until(mut check: impl FnMut() -> Result<bool, StatusCode>) -> Result<(), StatusCode> {
    let [start, ..] = syscall::call(TIME_NOW, NULL, [0; 4])?;
    while !check()? {
        let [now, ..] = syscall::call(TIME_NOW, NULL, [0; 4])?;
        if now.saturating_sub(start) >= WAIT_NS {
            return Err(StatusCode::TIMED_OUT);
        }
        syscall::call(THREAD_YIELD, NULL, [0; 4])?;
    }
    Ok(())
}
