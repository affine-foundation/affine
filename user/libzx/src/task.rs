// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

use crate::syscall::call;
use affine_abi::{
    object::{Handle, Rights},
    status::StatusCode,
    syscall::{TASK_CLOSE, TASK_CREATE, TASK_INFO, THREAD_CONFIG_TASK},
    task::TaskState,
    thread::InitialRegisters,
};

pub fn create(
    funding: Handle,
    space: Handle,
    cspace: Handle,
    slot: u32,
    rights: Rights,
) -> Result<Handle, StatusCode> {
    let [handle, ..] = call(
        TASK_CREATE,
        funding,
        [
            space.raw(),
            cspace.raw(),
            u64::from(slot),
            u64::from(rights.bits()),
        ],
    )?;
    Ok(Handle::from_raw(handle))
}

pub fn configure(
    thread: Handle,
    task: Handle,
    budget: Handle,
    registers: InitialRegisters,
    lend_slots: u8,
) -> Result<(), StatusCode> {
    let frame = if lend_slots == 0 {
        registers.encode()
    } else {
        registers.encode_with_lend_slots(lend_slots)
    };
    call(
        THREAD_CONFIG_TASK,
        thread,
        [task.raw(), budget.raw(), frame.as_ptr().addr() as u64, 0],
    )?;
    Ok(())
}

pub fn close(task: Handle) -> Result<(), StatusCode> {
    call(TASK_CLOSE, task, [0; 4]).map(|_| ())
}

pub fn info(task: Handle) -> Result<(TaskState, u64), StatusCode> {
    let [state, members, reserved] = call(TASK_INFO, task, [0; 4])?;
    let state = u8::try_from(state).ok().and_then(TaskState::from_raw);
    match (state, reserved) {
        (Some(state), 0) => Ok((state, members)),
        _ => Err(StatusCode::INTERNAL_FAILURE),
    }
}
