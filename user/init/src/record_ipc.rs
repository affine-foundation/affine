// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

use crate::{
    syscall,
    workload::{
        CALL_LEND, CALL_RECORD, CHILD_SUCCESS, FAULT_PAGE, LEND_CANCEL, LEND_DATA, LEND_EXIT,
        LEND_FAULT_OUTPUT, LEND_NO_SLOT, LEND_REPLY, LEND_REVOKE, LEND_TIMEOUT, RECEIVE_LEND,
        RECEIVE_RECORD, RECEIVE_RECORD_BAD_SLOTS, RECEIVE_RECORD_FAULT_OUTPUT,
    },
};
use affine_abi::{
    ipc::{
        CapabilityTransfer, MESSAGE_HEADER_BYTES, MESSAGE_TRANSFER_BYTES, MessageHeader,
        MessageView, TransferMode,
    },
    object::{CSpaceSize, Handle, ObjectType, Rights},
    status::StatusCode,
    syscall::{CAP_DUP, CAP_MOVE, CAP_REVOKE, OBJ_CLOSE, PORT_CALL_RECORD, THREAD_START},
    thread::ThreadExit,
};

const MESSAGE_LABEL: u64 = 0xAFF1;
const MESSAGE_WORD: u64 = 0x1234_5678_9ABC_DEF0;

pub fn run(
    funding: Handle,
    vacant: &mut u32,
    space: Handle,
    budget: Handle,
    stack: u64,
    source: Handle,
) -> Result<(), StatusCode> {
    let port = super::create_port(funding, vacant)?;
    let caller = super::launch_child(
        funding,
        vacant,
        space,
        budget,
        stack,
        CALL_RECORD,
        Some((port, Rights::WRITE)),
        0,
    )?;
    super::wait_for_state(caller, affine_abi::thread::ThreadState::WaitingForPort)?;
    let mut received = [0; MESSAGE_HEADER_BYTES];
    let [0, 0, 0, token] = syscall::call_registers(
        affine_abi::syscall::PORT_RECV_RECORD,
        port.raw(),
        [
            received.as_mut_ptr().addr() as u64,
            received.len() as u64,
            0,
            0,
        ],
    )?
    else {
        return Err(StatusCode::INTERNAL_FAILURE);
    };
    let view = MessageView::decode(&received).ok_or(StatusCode::INTERNAL_FAILURE)?;
    if view.header().label != 0xAFF2
        || view.header().word_count != 0
        || view.header().transfer_count != 0
        || view.header().badge != 0
    {
        return Err(StatusCode::INTERNAL_FAILURE);
    }
    syscall::call_registers(affine_abi::syscall::PORT_REPLY, token, [0; 4])?;
    super::check_thread_exit(caller, ThreadExit::Exited(CHILD_SUCCESS))?;
    syscall::call(OBJ_CLOSE, caller, [0; 4])?;

    let [source_copy, ..] = syscall::call(
        affine_abi::syscall::CAP_DUP,
        source,
        [
            super::take_slot(vacant)?,
            u64::from((Rights::READ | Rights::QUERY | Rights::DUP).bits()),
            0,
            0,
        ],
    )?;
    let source_copy = Handle::from_raw(source_copy);

    let receiver = super::launch_child(
        funding,
        vacant,
        space,
        budget,
        stack,
        RECEIVE_RECORD,
        Some((port, Rights::READ)),
        0,
    )?;
    super::wait_for_state(receiver, affine_abi::thread::ThreadState::WaitingForPort)?;
    let record = message(source_copy)?;
    let result = call_record(port, &record);
    if result != Ok([0; 4]) {
        return Err(result.err().unwrap_or(StatusCode::INTERNAL_FAILURE));
    }
    super::check_thread_exit(receiver, ThreadExit::Exited(CHILD_SUCCESS))?;
    syscall::call(OBJ_CLOSE, receiver, [0; 4])?;

    for (mode, expected) in [
        (RECEIVE_RECORD_BAD_SLOTS, StatusCode::BUSY),
        (RECEIVE_RECORD_FAULT_OUTPUT, StatusCode::FAULT),
    ] {
        let receiver = super::launch_child(
            funding,
            vacant,
            space,
            budget,
            stack,
            mode,
            Some((port, Rights::READ)),
            0,
        )?;
        super::wait_for_state(receiver, affine_abi::thread::ThreadState::WaitingForPort)?;
        if call_record(port, &record) != Err(expected) {
            return Err(StatusCode::INTERNAL_FAILURE);
        }
        super::check_thread_exit(receiver, ThreadExit::Exited(CHILD_SUCCESS))?;
        syscall::call(OBJ_CLOSE, receiver, [0; 4])?;
    }

    if syscall::call(affine_abi::syscall::OBJ_INFO, source, [0; 4])?[0] != ObjectType::Region as u64
    {
        return Err(StatusCode::INTERNAL_FAILURE);
    }
    syscall::call(OBJ_CLOSE, source_copy, [0; 4])?;

    let [branch, ..] = syscall::call(
        CAP_DUP,
        source,
        [
            super::take_slot(vacant)?,
            u64::from((Rights::READ | Rights::QUERY | Rights::DUP | Rights::REVOKE).bits()),
            0,
            0,
        ],
    )?;
    let branch = Handle::from_raw(branch);
    let cspace = super::create_object(
        funding,
        ObjectType::CSpace,
        vacant,
        CSpaceSize {
            initial: 8,
            maximum: 64,
        }
        .raw(),
    )?;
    let [parent_port, ..] = syscall::call(
        CAP_DUP,
        port,
        [
            super::take_slot(vacant)?,
            u64::from(Rights::WRITE.bits()),
            0,
            0,
        ],
    )?;
    let [child_port, ..] = syscall::call(
        CAP_MOVE,
        Handle::from_raw(parent_port),
        [0, cspace.raw(), 0, 0],
    )?;
    let [parent_source, ..] = syscall::call(
        CAP_DUP,
        branch,
        [
            super::take_slot(vacant)?,
            u64::from((Rights::READ | Rights::QUERY | Rights::DUP).bits()),
            0,
            0,
        ],
    )?;
    let [child_source, ..] = syscall::call(
        CAP_MOVE,
        Handle::from_raw(parent_source),
        [0, cspace.raw(), 1, 0],
    )?;
    let caller = super::configure_child_in(
        funding,
        vacant,
        space,
        budget,
        stack,
        cspace,
        [CALL_RECORD, child_port, child_source, 0, 0],
        0,
    )?;
    syscall::call(THREAD_START, caller, [0; 4])?;
    super::wait_for_state(caller, affine_abi::thread::ThreadState::WaitingForPort)?;
    syscall::call(CAP_REVOKE, branch, [0; 4])?;
    super::check_thread_exit(caller, ThreadExit::Exited(0xAFF2))?;
    syscall::call(OBJ_CLOSE, caller, [0; 4])?;
    syscall::call(OBJ_CLOSE, branch, [0; 4])?;
    syscall::call(OBJ_CLOSE, port, [0; 4])?;
    Ok(())
}

fn message(
    source: Handle,
) -> Result<[u8; MESSAGE_HEADER_BYTES + 8 + 2 * MESSAGE_TRANSFER_BYTES], StatusCode> {
    let mut bytes = [0; MESSAGE_HEADER_BYTES + 8 + 2 * MESSAGE_TRANSFER_BYTES];
    MessageHeader {
        label: MESSAGE_LABEL,
        word_count: 1,
        transfer_count: 2,
        badge: 0,
        reserved: 0,
    }
    .encode(&mut bytes)
    .ok_or(StatusCode::INTERNAL_FAILURE)?;
    bytes[MESSAGE_HEADER_BYTES..MESSAGE_HEADER_BYTES + 8]
        .copy_from_slice(&MESSAGE_WORD.to_be_bytes());
    let transfer = CapabilityTransfer {
        handle: source,
        rights: Rights::READ | Rights::QUERY,
        mode: TransferMode::Copy,
        region_offset: 0,
        region_length: 0,
    };
    for position in 0..2 {
        let start = MESSAGE_HEADER_BYTES + 8 + position * MESSAGE_TRANSFER_BYTES;
        transfer
            .encode(&mut bytes[start..start + MESSAGE_TRANSFER_BYTES])
            .ok_or(StatusCode::INTERNAL_FAILURE)?;
    }
    Ok(bytes)
}

fn call_record(port: Handle, bytes: &[u8]) -> Result<[u64; 4], StatusCode> {
    syscall::call_registers(
        PORT_CALL_RECORD,
        port.raw(),
        [bytes.as_ptr().addr() as u64, bytes.len() as u64, 0, 0],
    )
}

pub fn lend(
    funding: Handle,
    vacant: &mut u32,
    space: Handle,
    budget: Handle,
    stack: u64,
    source: Handle,
    page: u64,
) -> Result<(), StatusCode> {
    use affine_abi::syscall::{MACHINE_INFO, MACHINE_INFO_WINDOW_LIMITS, REGION_ZERO, TIME_NOW};
    use affine_zx::{Window, ipc::port_call_record};

    let [slots, 0, 0] = syscall::call(
        MACHINE_INFO,
        super::NULL,
        [MACHINE_INFO_WINDOW_LIMITS, 0, 0, 0],
    )?
    else {
        return Err(StatusCode::INTERNAL_FAILURE);
    };
    if slots < 8 {
        return Err(StatusCode::INTERNAL_FAILURE);
    }
    let port = super::create_port(funding, vacant)?;
    let mut record = [0; MESSAGE_HEADER_BYTES + MESSAGE_TRANSFER_BYTES];
    MessageHeader {
        label: MESSAGE_LABEL,
        word_count: 0,
        transfer_count: 1,
        badge: 0,
        reserved: 0,
    }
    .encode(&mut record)
    .ok_or(StatusCode::INTERNAL_FAILURE)?;
    let transfer = CapabilityTransfer {
        handle: source,
        rights: Rights::READ | Rights::WRITE | Rights::WINDOW,
        mode: TransferMode::Lend,
        region_offset: 0,
        region_length: page,
    };

    let scratch = *vacant;
    for (scenario, expected) in [
        (LEND_REPLY, Ok(())),
        (LEND_NO_SLOT, Err(StatusCode::NO_WINDOW_SLOT)),
        (LEND_FAULT_OUTPUT, Err(StatusCode::FAULT)),
        (LEND_EXIT, Err(StatusCode::SERVER_GONE)),
        (LEND_TIMEOUT, Err(StatusCode::REPLY_TIMEOUT)),
        (LEND_REVOKE, Err(StatusCode::CAP_REVOKED)),
    ] {
        let (cspace, child_port) =
            super::create_child_cspace(funding, vacant, Some((port, Rights::READ)))?;
        let mut transfer = transfer;
        if scenario == LEND_REVOKE {
            let [branch, ..] = syscall::call(
                CAP_DUP,
                source,
                [
                    super::take_slot(vacant)?,
                    u64::from((transfer.rights | Rights::DUP | Rights::REVOKE).bits()),
                    0,
                    0,
                ],
            )?;
            let branch = Handle::from_raw(branch);
            let [derived, ..] = syscall::call(
                CAP_DUP,
                branch,
                [
                    super::take_slot(vacant)?,
                    u64::from(transfer.rights.bits()),
                    0,
                    0,
                ],
            )?;
            syscall::call(CAP_MOVE, branch, [0, cspace.raw(), 1, 0])?;
            transfer.handle = Handle::from_raw(derived);
        }
        transfer
            .encode(&mut record[MESSAGE_HEADER_BYTES..])
            .ok_or(StatusCode::INTERNAL_FAILURE)?;
        let receiver = super::configure_child_in(
            funding,
            vacant,
            space,
            budget,
            stack,
            cspace,
            [RECEIVE_LEND, child_port, scenario, 0, 0],
            u8::from(scenario != LEND_NO_SLOT),
        )?;
        syscall::call(THREAD_START, receiver, [0; 4])?;
        super::wait_for_state(receiver, affine_abi::thread::ThreadState::WaitingForPort)?;
        let deadline = if scenario == LEND_TIMEOUT {
            let [now, ..] = syscall::call(TIME_NOW, super::NULL, [0; 4])?;
            now + 200_000_000
        } else {
            0
        };
        if port_call_record(port, &record, deadline) != expected {
            return Err(StatusCode::INTERNAL_FAILURE);
        }
        if scenario == LEND_REPLY {
            let mut window = Window::bind(source, 0, 0, page, false).map_err(super::art::status)?;
            let mut data = [0; LEND_DATA.len()];
            window.read(0, &mut data).map_err(super::art::status)?;
            window.unbind().map_err(super::art::status)?;
            if data != LEND_DATA {
                return Err(StatusCode::INTERNAL_FAILURE);
            }
        }
        // Zero requires exclusive ownership. In particular, the timeout
        // must release the ART mapping before returning to this caller.
        if scenario != LEND_REVOKE {
            syscall::call(REGION_ZERO, source, [0; 4])?;
        }
        super::check_thread_exit(receiver, ThreadExit::Exited(CHILD_SUCCESS))?;
        syscall::call(OBJ_CLOSE, receiver, [0; 4])?;
        if scenario == LEND_REVOKE
            && syscall::call(OBJ_CLOSE, transfer.handle, [0; 4]) != Err(StatusCode::INVALID_HANDLE)
        {
            return Err(StatusCode::INTERNAL_FAILURE);
        }
        if scenario == LEND_REVOKE {
            syscall::call(REGION_ZERO, source, [0; 4])?;
        }
        *vacant = scratch;
    }
    syscall::call(OBJ_CLOSE, port, [0; 4])?;
    Ok(())
}

pub fn end_lend(
    funding: Handle,
    vacant: &mut u32,
    space: Handle,
    receiver_budget: Handle,
    receiver_stack: u64,
    caller_stack: Handle,
    page: u64,
    cpu: u64,
    source: Handle,
) -> Result<(), StatusCode> {
    use affine_abi::syscall::{BUDGET_CONFIG, REGION_ZERO, SPACE_UNMAP};

    let port = super::create_port(funding, vacant)?;
    let control = super::create_port(funding, vacant)?;
    syscall::call(REGION_ZERO, source, [0; 4])?;
    syscall::call(REGION_ZERO, caller_stack, [0; 4])?;
    super::map(
        space,
        caller_stack,
        FAULT_PAGE,
        Rights::READ | Rights::WRITE,
    )?;
    let local_budget = super::create_object(funding, ObjectType::Budget, vacant, 0)?;
    syscall::call(
        BUDGET_CONFIG,
        local_budget,
        [cpu, 8_000_000, 10_000_000, u64::from(super::CHILD_PRIORITY)],
    )?;
    let scratch = *vacant;
    for (caller_budget, receiver_budget, kill) in [
        (local_budget, receiver_budget, false),
        (local_budget, receiver_budget, true),
        (receiver_budget, local_budget, true),
    ] {
        end_lend_call(
            funding,
            vacant,
            space,
            receiver_budget,
            receiver_stack,
            caller_budget,
            FAULT_PAGE + page - super::REGISTER_SAVE_AREA,
            source,
            page,
            port,
            control,
            kill,
        )?;
        *vacant = scratch;
    }
    for handle in [local_budget, control, port] {
        syscall::call(OBJ_CLOSE, handle, [0; 4])?;
    }
    syscall::call(SPACE_UNMAP, space, [FAULT_PAGE, 0, 0, 0])?;
    Ok(())
}

fn end_lend_call(
    funding: Handle,
    vacant: &mut u32,
    space: Handle,
    receiver_budget: Handle,
    receiver_stack: u64,
    caller_budget: Handle,
    caller_stack: u64,
    source: Handle,
    page: u64,
    port: Handle,
    control: Handle,
    kill: bool,
) -> Result<(), StatusCode> {
    use affine_abi::syscall::{
        PORT_RECV, PORT_REPLY, REGION_ZERO, THREAD_CANCEL_WAIT, THREAD_EXIT_INFO, THREAD_KILL,
        THREAD_RESUME, THREAD_STOP, TIME_NOW,
    };
    use affine_zx::Window;

    let (cspace, read_port) =
        super::create_child_cspace(funding, vacant, Some((port, Rights::READ)))?;
    let [grant, ..] = syscall::call(
        CAP_DUP,
        control,
        [super::take_slot(vacant)?, u64::from(Rights::WRITE.bits()), 0, 0],
    )?;
    let [control_grant, ..] =
        syscall::call(CAP_MOVE, Handle::from_raw(grant), [0, cspace.raw(), 1, 0])?;
    let receiver = super::configure_child_in(
        funding,
        vacant,
        space,
        receiver_budget,
        receiver_stack,
        cspace,
        [RECEIVE_LEND, read_port, LEND_CANCEL, control_grant, 0],
        1,
    )?;
    syscall::call(THREAD_START, receiver, [0; 4])?;
    super::wait_for_state(receiver, affine_abi::thread::ThreadState::WaitingForPort)?;

    let (cspace, write_port) =
        super::create_child_cspace(funding, vacant, Some((port, Rights::WRITE)))?;
    let [grant, ..] = syscall::call(
        CAP_DUP,
        source,
        [
            super::take_slot(vacant)?,
            u64::from((Rights::READ | Rights::WRITE | Rights::WINDOW).bits()),
            0,
            0,
        ],
    )?;
    let [grant, ..] = syscall::call(CAP_MOVE, Handle::from_raw(grant), [0, cspace.raw(), 1, 0])?;
    let caller = super::configure_child_in(
        funding,
        vacant,
        space,
        caller_budget,
        caller_stack,
        cspace,
        [CALL_LEND, write_port, grant, 0, 0],
        0,
    )?;
    let mut window = Window::bind(source, 0, 0, page, false).map_err(super::art::status)?;
    syscall::call(THREAD_START, caller, [0; 4])?;
    let generation = super::wait_generation(caller, 0)?;
    let [now, ..] = syscall::call(TIME_NOW, super::NULL, [0; 4])?;
    let [0, 0, 0, token] = syscall::call_registers(
        PORT_RECV,
        control.raw(),
        [0, 0, 0, now + 1_000_000_000],
    )? else {
        return Err(StatusCode::INTERNAL_FAILURE);
    };
    let mut bytes = [0; LEND_DATA.len()];
    window.read(0, &mut bytes).map_err(super::art::status)?;
    if bytes != LEND_DATA {
        return Err(StatusCode::INTERNAL_FAILURE);
    }
    window.unbind().map_err(super::art::status)?;
    if kill {
        // The receiver stays stopped across the call to THREAD_KILL. The
        // owner CPU must service the cleanup even without running it.
        syscall::call(THREAD_STOP, receiver, [0; 4])?;
        syscall::call(THREAD_KILL, caller, [0; 4])?;
        if syscall::call(THREAD_EXIT_INFO, caller, [0; 4])? != ThreadExit::Killed.words() {
            return Err(StatusCode::INTERNAL_FAILURE);
        }
        syscall::call(REGION_ZERO, source, [0; 4])?;
    } else {
        syscall::call(THREAD_CANCEL_WAIT, caller, [generation, 0, 0, 0])?;
        super::check_thread_exit(caller, ThreadExit::Exited(CHILD_SUCCESS))?;
        syscall::call(REGION_ZERO, source, [0; 4])?;
    }
    syscall::call_registers(PORT_REPLY, token, [0; 4])?;
    if kill {
        syscall::call(THREAD_RESUME, receiver, [0; 4])?;
    }
    super::check_thread_exit(receiver, ThreadExit::Exited(CHILD_SUCCESS))?;
    for handle in [caller, receiver] {
        syscall::call(OBJ_CLOSE, handle, [0; 4])?;
    }
    Ok(())
}
