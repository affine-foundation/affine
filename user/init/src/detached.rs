// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

use super::{
    CHILD_PRIORITY, REGISTER_SAVE_AREA, configure_child_in, create_object, create_port,
    launch_child, map, take_slot, wait_for_child, wait_for_state,
    workload::{
        CALL, CALL_WITHOUT_RECEIVER, CALL_WITHOUT_SERVER, CHILD_REQUEST, DETACHED_SERVER,
        FAULT_PAGE, TWO_CALLS,
    },
};
use affine_uf::{
    object::{CSpaceSize, Handle, ObjectType, Rights},
    status::StatusCode,
    syscall::{
        self,         BUDGET_CONFIG, CAP_DUP, CAP_MOVE, OBJ_CLOSE, PORT_CALL, PORT_RECV, PORT_REPLY,
        PORT_REPLY_RECV, REGION_ZERO, REPLY_DETACH, REPLY_SEND, SPACE_UNMAP, THREAD_KILL,
        THREAD_START,
    },
    thread::ThreadState,
};

pub fn run(
    funding: Handle,
    vacant: &mut u32,
    space: Handle,
    caller_budget: Handle,
    caller_stack: u64,
    worker_stack: Handle,
    page_size: u64,
    cpu: u64,
) -> Result<(), StatusCode> {
    syscall::call(REGION_ZERO, worker_stack, [0; 4])?;
    map(
        space,
        worker_stack,
        FAULT_PAGE,
        Rights::READ | Rights::WRITE,
    )?;
    let worker_budget = create_object(funding, ObjectType::Budget, vacant, 0)?;
    syscall::call(
        BUDGET_CONFIG,
        worker_budget,
        [cpu, 8_000_000, 10_000_000, u64::from(CHILD_PRIORITY)],
    )?;

    let port = create_port(funding, vacant)?;
    let caller = launch_child(
        funding,
        vacant,
        space,
        caller_budget,
        caller_stack,
        TWO_CALLS,
        Some((port, Rights::WRITE)),
        0,
    )?;
    let [a, b, c, token] = syscall::call_registers(PORT_RECV, port.raw(), [0; 4])?;
    let other = create_port(funding, vacant)?;
    if [a, b, c] != CHILD_REQUEST
        || syscall::call_registers(PORT_REPLY_RECV, token, [c, b, a, other.raw()])
            != Err(StatusCode::INVALID_ARGUMENT)
    {
        return Err(StatusCode::INTERNAL_FAILURE);
    }
    syscall::call(OBJ_CLOSE, other, [0; 4])?;
    let [a, b, c, next] = syscall::call_registers(PORT_REPLY_RECV, token, [c, b, a, port.raw()])?;
    if [a, b, c] != CHILD_REQUEST
        || next == token
        || next == 0
        || syscall::call_registers(PORT_REPLY_RECV, token, [c, b, a, port.raw()])
            != Err(StatusCode::REPLY_CLOSED)
    {
        return Err(StatusCode::INTERNAL_FAILURE);
    }
    syscall::call_registers(PORT_REPLY, next, [c, b, a, 0])?;
    wait_for_child(caller)?;
    syscall::call(OBJ_CLOSE, caller, [0; 4])?;

    for mode in [CALL, CALL_WITHOUT_SERVER] {
        let caller = launch_child(
            funding,
            vacant,
            space,
            caller_budget,
            caller_stack,
            mode,
            Some((port, Rights::WRITE)),
            0,
        )?;
        wait_for_state(caller, ThreadState::WaitingForPort)?;
        let [a, b, c, token] = syscall::call_registers(PORT_RECV, port.raw(), [0; 4])?;
        if [a, b, c] != CHILD_REQUEST
            || syscall::call_registers(REPLY_DETACH, token, [u64::from(port.index()), 0, 0, 0])
                != Err(StatusCode::BUSY)
        {
            return Err(StatusCode::INTERNAL_FAILURE);
        }
        let [reply, ..] =
            syscall::call_registers(REPLY_DETACH, token, [take_slot(vacant)?, 0, 0, 0])?;
        let reply = Handle::from_raw(reply);
        if syscall::call_registers(PORT_REPLY, token, [0; 4]) != Err(StatusCode::REPLY_CLOSED)
            || syscall::call(CAP_DUP, reply, [take_slot(vacant)?, 0, 0, 0])
                != Err(StatusCode::UNSUPPORTED)
        {
            return Err(StatusCode::INTERNAL_FAILURE);
        }
        if mode == CALL {
            let cspace = create_object(
                funding,
                ObjectType::CSpace,
                vacant,
                CSpaceSize {
                    initial: 1,
                    maximum: 1,
                }
                .raw(),
            )?;
            let [grant, ..] = syscall::call(CAP_MOVE, reply, [0, cspace.raw(), 0, 0])?;
            if syscall::call(REPLY_SEND, reply, [0; 4]) != Err(StatusCode::INVALID_HANDLE) {
                return Err(StatusCode::INTERNAL_FAILURE);
            }
            let worker = configure_child_in(
                funding,
                vacant,
                space,
                worker_budget,
                FAULT_PAGE + page_size - REGISTER_SAVE_AREA,
                cspace,
                [DETACHED_SERVER, grant, 0, 0, 0],
                0,
            )?;
            syscall::call(THREAD_START, worker, [0; 4])?;
            wait_for_child(worker)?;
            syscall::call(OBJ_CLOSE, worker, [0; 4])?;
        } else {
            syscall::call(OBJ_CLOSE, reply, [0; 4])?;
        }
        wait_for_child(caller)?;
        syscall::call(OBJ_CLOSE, caller, [0; 4])?;
    }

    let caller = launch_child(
        funding,
        vacant,
        space,
        caller_budget,
        caller_stack,
        CALL,
        Some((port, Rights::WRITE)),
        0,
    )?;
    wait_for_state(caller, ThreadState::WaitingForPort)?;
    let [_, _, _, token] = syscall::call_registers(PORT_RECV, port.raw(), [0; 4])?;
    let [reply, ..] = syscall::call_registers(REPLY_DETACH, token, [take_slot(vacant)?, 0, 0, 0])?;
    let reply = Handle::from_raw(reply);
    syscall::call(THREAD_KILL, caller, [0; 4])?;
    if syscall::call(REPLY_SEND, reply, [0; 4]) != Err(StatusCode::CALL_CANCELLED)
        || syscall::call(REPLY_SEND, reply, [0; 4]) != Err(StatusCode::INVALID_HANDLE)
    {
        return Err(StatusCode::INTERNAL_FAILURE);
    }
    syscall::call(OBJ_CLOSE, caller, [0; 4])?;
    let [send_only, ..] = syscall::call(
        CAP_DUP,
        port,
        [take_slot(vacant)?, u64::from(Rights::WRITE.bits()), 0, 0],
    )?;
    let send_only = Handle::from_raw(send_only);
    let caller = launch_child(
        funding,
        vacant,
        space,
        caller_budget,
        caller_stack,
        CALL_WITHOUT_RECEIVER,
        Some((port, Rights::WRITE)),
        0,
    )?;
    wait_for_state(caller, ThreadState::WaitingForPort)?;
    syscall::call(OBJ_CLOSE, port, [0; 4])?;
    if syscall::call(PORT_CALL, send_only, [0; 4]) != Err(StatusCode::PEER_CLOSED) {
        return Err(StatusCode::INTERNAL_FAILURE);
    }
    wait_for_child(caller)?;
    for handle in [caller, send_only, worker_budget] {
        syscall::call(OBJ_CLOSE, handle, [0; 4])?;
    }
    syscall::call(SPACE_UNMAP, space, [FAULT_PAGE, 0, 0, 0])?;
    Ok(())
}
