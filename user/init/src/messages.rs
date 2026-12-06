// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

use super::{
    NULL, create_port, launch_child, take_slot, wait_for_child, wait_for_state,
    workload::{CALL, CHILD_REPLY, CHILD_REQUEST, MESSAGE_WORDS, RECEIVE_MESSAGE, SEND_MESSAGE},
};
use affine_uf::{
    object::{Handle, ObjectType, Rights},
    status::StatusCode,
    syscall::{
        self,         CAP_MINT, OBJ_CLOSE, OBJ_CREATE, PORT_CAPACITY_MAX, PORT_MESSAGE, PORT_RECV, PORT_REPLY,
        PORT_SEND, TIME_NOW,
    },
    thread::ThreadState,
};

pub fn run(
    funding: Handle,
    vacant: &mut u32,
    space: Handle,
    budget: Handle,
    stack: u64,
) -> Result<(), StatusCode> {
    let receive = |port: Handle| syscall::call_registers(PORT_RECV, port.raw(), [0; 4]);
    let send =
        |port, [a, b]: [u64; 2], deadline| syscall::call(PORT_SEND, port, [a, b, 0, deadline]);
    let close = |handle| syscall::call(OBJ_CLOSE, handle, [0; 4]);
    let port = create_port(funding, vacant)?;
    let [a, b] = MESSAGE_WORDS;

    let child = launch_child(
        funding,
        vacant,
        space,
        budget,
        stack,
        SEND_MESSAGE,
        Some((port, Rights::WRITE)),
        0,
    )?;
    wait_for_state(child, ThreadState::WaitingForPort)?;
    check(receive(port)? == [a, b, 0, PORT_MESSAGE])?;
    wait_for_child(child)?;
    close(child)?;

    let badge = 0xaff1_4444;
    let [send_only, ..] = syscall::call(
        CAP_MINT,
        port,
        [
            take_slot(vacant)?,
            u64::from(Rights::WRITE.bits()),
            badge,
            0,
        ],
    )?;
    let send_only = Handle::from_raw(send_only);
    let child = launch_child(
        funding,
        vacant,
        space,
        budget,
        stack,
        RECEIVE_MESSAGE,
        Some((port, Rights::READ)),
        badge,
    )?;
    wait_for_state(child, ThreadState::WaitingForPort)?;
    send(send_only, MESSAGE_WORDS, 0)?;
    wait_for_child(child)?;
    close(child)?;
    let [now, ..] = syscall::call(TIME_NOW, NULL, [0; 4])?;
    check(send(port, MESSAGE_WORDS, now + 1_000_000) == Err(StatusCode::TIMED_OUT))?;
    close(send_only)?;
    close(port)?;

    let mut create = |capacity| {
        let rights = Rights::READ | Rights::WRITE | Rights::DUP;
        syscall::call(
            OBJ_CREATE,
            funding,
            [
                ObjectType::Port as u64,
                take_slot(vacant)?,
                u64::from(rights.bits()),
                capacity,
            ],
        )
    };
    check(create(PORT_CAPACITY_MAX as u64 + 1) == Err(StatusCode::INVALID_ARGUMENT))?;
    let [buffered, ..] = create(2)?;
    let buffered = Handle::from_raw(buffered);
    send(buffered, MESSAGE_WORDS, 0)?;
    let child = launch_child(
        funding,
        vacant,
        space,
        budget,
        stack,
        CALL,
        Some((buffered, Rights::WRITE)),
        0,
    )?;
    wait_for_state(child, ThreadState::WaitingForPort)?;
    send(buffered, [b, a], 0)?;
    check(send(buffered, [0; 2], 0) == Err(StatusCode::QUEUE_FULL))?;
    check(receive(buffered)? == [a, b, 0, PORT_MESSAGE])?;
    let [a_req, b_req, c_req, token] = receive(buffered)?;
    check([a_req, b_req, c_req] == CHILD_REQUEST && token != 0 && token != PORT_MESSAGE)?;
    check(
        syscall::call_registers(PORT_REPLY, PORT_MESSAGE, [0; 4]) == Err(StatusCode::REPLY_CLOSED),
    )?;
    let [r0, r1, r2] = CHILD_REPLY;
    syscall::call_registers(PORT_REPLY, token, [r0, r1, r2, 0])?;
    check(receive(buffered)? == [b, a, 0, PORT_MESSAGE])?;
    wait_for_child(child)?;
    close(child)?;
    close(buffered)?;
    Ok(())
}

fn check(passed: bool) -> Result<(), StatusCode> {
    passed.then_some(()).ok_or(StatusCode::INTERNAL_FAILURE)
}
