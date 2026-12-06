// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

#![no_std]

use affine_abi::{status::StatusCode, task::TaskState};

#[cfg(test)]
extern crate std;

#[cfg(test)]
mod model;

#[derive(Clone, Copy, Debug)]
pub enum Publication {
    RejectOccupiedSlot,
    RejectExhaustedPool,
    Create,
    Move,
    CheckConsumedCSpace,
    CheckMovedTask,
}

pub const TASK_PUBLICATION: &[Publication] = &[
    Publication::RejectOccupiedSlot,
    Publication::RejectExhaustedPool,
    Publication::Create,
    Publication::CheckConsumedCSpace,
    Publication::Move,
    Publication::CheckMovedTask,
];

#[derive(Clone, Copy, Debug)]
pub enum Thread {
    Holder,
    Starting,
    Unstarted,
    Late,
}

#[derive(Clone, Copy, Debug)]
pub enum Step {
    Configure(Thread, StatusCode),
    Start(Thread, StatusCode),
    Close,
    Observe(TaskState, u64),
    Killed(Thread),
}

/// Start with a running member holding a detached reply in the Task's
/// CSpace. The target may accept Starting on either side of Close.
pub const TASK_CLOSE: &[Step] = &[
    Step::Configure(Thread::Starting, StatusCode::OK),
    Step::Configure(Thread::Unstarted, StatusCode::OK),
    Step::Observe(TaskState::Open, 3),
    Step::Start(Thread::Starting, StatusCode::OK),
    Step::Close,
    Step::Close,
    Step::Start(Thread::Unstarted, StatusCode::PEER_CLOSED),
    Step::Configure(Thread::Late, StatusCode::PEER_CLOSED),
    Step::Observe(TaskState::Closed, 0),
    Step::Killed(Thread::Holder),
    Step::Killed(Thread::Starting),
    Step::Killed(Thread::Unstarted),
];

#[derive(Clone, Copy, Debug)]
pub enum FaultCloseOrder {
    CloseBeforeReply,
    ReplyBeforeClose,
}

pub const FAULT_CLOSE_ORDERS: &[FaultCloseOrder] =
    &[FaultCloseOrder::CloseBeforeReply, FaultCloseOrder::ReplyBeforeClose];
