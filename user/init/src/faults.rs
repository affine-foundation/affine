// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

use super::workload::{
    DROP_FAULT, FAULT_PAGE, INSTRUCTION_FAULT, PAGE_FAULT, PROTECTION_FAULT, SECONDARY_PAGE_FAULT,
    SHARED_VALUE,
};
use super::{
    CHILD_ENTRY, CHILD_PRIORITY, NULL, REGISTER_SAVE_AREA, check_thread_exit, configure_child,
    create_object, create_port, launch_child, map, take_slot, wait_for_child,
};
use affine_uf::{
    fault::{self, Actions, Class, Edits, Flags, REPLY_TOKEN_BIT},
    object::{Handle, ObjectType, Rights},
    status::StatusCode,
    syscall::{
        self,         BUDGET_CONFIG, CAP_DUP, FAULT_INFO, FAULT_REPLY, OBJ_CLOSE, OBJ_CREATE, OBJ_INFO, POOL_USAGE,
        PORT_RECV, PORT_REPLY, REGION_LOAD, REGION_ZERO, SPACE_PROTECT, SPACE_QUERY, SPACE_REPLACE,
        SPACE_UNMAP,
        THREAD_FAULT_STATUS, THREAD_KILL, THREAD_REGS, THREAD_RESUME, THREAD_SET_FAULT,
        THREAD_START, THREAD_YIELD, TIME_NOW,
    },
    thread::{ThreadExit, ThreadState},
};
use affine_uf::fault::map_and_retry;

pub fn run(
    funding: Handle,
    vacant: &mut u32,
    space: Handle,
    budget: Handle,
    stack: u64,
    root_space: Handle,
    [page_region, private_region]: [Handle; 2],
    page_size: u64,
    cpu: u64,
) -> Result<(), StatusCode> {
    let port = create_port(funding, vacant)?;
    let read_only = duplicate(port, vacant, Rights::READ)?;
    let bind = |thread, port: Handle, actions: Actions| {
        syscall::call(
            THREAD_SET_FAULT,
            thread,
            [port.raw(), u64::from(actions.bits()), 0, 0],
        )
    };
    let kill = |thread| syscall::call(THREAD_KILL, thread, [0; 4]);
    let close = |handle| syscall::call(OBJ_CLOSE, handle, [0; 4]);

    let target = configure_child(funding, vacant, space, budget, stack, PAGE_FAULT, None, 0)?;
    check(bind(target, read_only, Actions::RETRY) == Err(StatusCode::MISSING_RIGHT))?;
    close(read_only)?;
    let send = duplicate(port, vacant, Rights::WRITE)?;
    bind(target, send, Actions::RETRY)?;
    close(send)?;
    syscall::call(THREAD_START, target, [0; 4])?;
    let (token, flags) = receive(port, target, Class::Page, Actions::RETRY, 1)?;
    let [instruction, page, syndrome, _] = inspect(token)?;
    check(
        flags.contains(Flags::ADDRESS_VALID | Flags::INSTRUCTION_VALID | Flags::RETRYABLE)
            && page == FAULT_PAGE
            && syndrome as u16 == 0x39
            && (CHILD_ENTRY..CHILD_ENTRY + page_size).contains(&instruction),
    )?;
    check(syscall::call_registers(PORT_REPLY, token, [0; 4]) == Err(StatusCode::REPLY_CLOSED))?;
    check(reply(token, fault::TERMINATE, [0; 3]) == Err(StatusCode::MISSING_RIGHT))?;
    reply(token, fault::RETRY, [0; 3])?;
    let stale = token;
    let (token, _) = receive(port, target, Class::Page, Actions::RETRY, 2)?;
    check(token != stale && inspect(stale) == Err(StatusCode::FAULT_CLOSED))?;
    check(inspect(token)? == [instruction, page, syndrome, 0])?;
    let rw = Rights::READ | Rights::WRITE;
    let [query_space, ..] = syscall::call(
        OBJ_CREATE,
        funding,
        [ObjectType::Space as u64, take_slot(vacant)?, u64::from(Rights::QUERY.bits()), 0],
    )?;
    let query_space = Handle::from_raw(query_space);
    let read_region = duplicate(page_region, vacant, Rights::READ)?;
    let usage = syscall::call(POOL_USAGE, funding, [0; 4])?;
    for (reply, destination, backing, offset, status) in [
        (stale, space, page_region, 0, StatusCode::FAULT_CLOSED),
        (token, root_space, page_region, 0, StatusCode::INVALID_ARGUMENT),
        (token, query_space, page_region, 0, StatusCode::MISSING_RIGHT),
        (token, space, read_region, 0, StatusCode::MISSING_RIGHT),
        (token, space, page_region, 1, StatusCode::INVALID_ADDRESS),
        (token, space, page_region, page_size, StatusCode::INVALID_ADDRESS),
        (token, space, private_region, 0, StatusCode::NOT_QUIESCENT),
    ] {
        let result = map_and_retry(reply, destination, backing, offset, rw);
        check(result == Err(status))?;
        check_unmapped(space)?;
        check_unmapped(root_space)?;
        check(syscall::call(POOL_USAGE, funding, [0; 4])? == usage)?;
        check(inspect(token)? == [instruction, page, syndrome, 0])?;
    }
    close(query_space)?;
    close(read_region)?;
    map_and_retry(token, space, page_region, 0, rw)?;
    check(map_and_retry(token, space, page_region, 0, rw) == Err(StatusCode::FAULT_CLOSED))?;
    check(
        syscall::call(SPACE_QUERY, space, [FAULT_PAGE, 0, 0, 0])?
            == [FAULT_PAGE, page_size, u64::from(rw.bits())],
    )?;
    wait_for_child(target)?;
    close(target)?;

    syscall::call(SPACE_UNMAP, space, [FAULT_PAGE, 0, 0, 0])?;
    let target = configure_child(
        funding,
        vacant,
        space,
        budget,
        stack,
        SECONDARY_PAGE_FAULT,
        None,
        0,
    )?;
    bind(target, port, Actions::RETRY)?;
    syscall::call(THREAD_START, target, [0; 4])?;
    let (token, flags) = receive(port, target, Class::Page, Actions::RETRY, 1)?;
    let [_, page, syndrome, _] = inspect(token)?;
    check(
        flags.contains(Flags::ADDRESS_VALID | Flags::RETRYABLE)
            && page == FAULT_PAGE
            && syndrome as u16 == 0x39,
    )?;
    check(
        map_and_retry(token, root_space, page_region, 0, rw)
            == Err(StatusCode::INVALID_ARGUMENT),
    )?;
    map_and_retry(token, space, page_region, 0, rw)?;
    wait_for_child(target)?;
    close(target)?;

    let target = configure_child(
        funding,
        vacant,
        space,
        budget,
        stack,
        INSTRUCTION_FAULT,
        None,
        0,
    )?;
    bind(target, port, Actions::EDIT | Actions::RETRY)?;
    syscall::call(THREAD_START, target, [0; 4])?;
    let (token, flags) = receive(
        port,
        target,
        Class::Instruction,
        Actions::EDIT | Actions::RETRY,
        1,
    )?;
    let [instruction, page, syndrome, _] = inspect(token)?;
    check(
        flags == Flags::INSTRUCTION_VALID
            && page == 0
            && syndrome as u16 == 1
            && (CHILD_ENTRY..CHILD_ENTRY + page_size - 2).contains(&instruction),
    )?;
    check(reply(token, fault::RETRY, [0; 3]) == Err(StatusCode::UNSUPPORTED))?;
    check(
        reply(
            token,
            fault::RESUME_WITH_EDITS,
            [Edits::VERSION << 32 | 4, 0, 0],
        ) == Err(StatusCode::INVALID_ARGUMENT),
    )?;
    let mut edits = Edits {
        instruction: Some(instruction + 1),
        stack: None,
    };
    check(
        reply(token, fault::RESUME_WITH_EDITS, edits.encode()) == Err(StatusCode::INVALID_ADDRESS),
    )?;
    edits.instruction = Some(instruction + 2);
    reply(token, fault::RESUME_WITH_EDITS, edits.encode())?;
    wait_for_child(target)?;
    close(target)?;

    let protect = |rights: Rights| {
        syscall::call(
            SPACE_PROTECT,
            space,
            [FAULT_PAGE, page_region.raw(), u64::from(rights.bits()), 0],
        )
    };
    protect(Rights::READ)?;
    let target = configure_child(
        funding,
        vacant,
        space,
        budget,
        stack,
        PROTECTION_FAULT,
        None,
        0,
    )?;
    bind(target, port, Actions::RETRY)?;
    syscall::call(THREAD_START, target, [0; 4])?;
    let (token, flags) = receive(port, target, Class::Page, Actions::RETRY, 1)?;
    let [instruction, page, syndrome, _] = inspect(token)?;
    let [_, saved, _] = syscall::call(THREAD_REGS, target, [0; 4])?;
    check(
        flags.contains(
            Flags::ADDRESS_VALID | Flags::INSTRUCTION_VALID | Flags::RETRYABLE | Flags::STORE,
        ) && page == FAULT_PAGE
            && syndrome as u16 == 4
            && instruction + 6 == saved,
    )?;
    check(map_and_retry(token, space, page_region, 0, rw) == Err(StatusCode::UNSUPPORTED))?;
    syscall::call(SPACE_UNMAP, space, [FAULT_PAGE, 0, 0, 0])?;
    syscall::call(REGION_ZERO, page_region, [0; 4])?;
    reply(token, fault::RETRY, [0; 3])?;
    let (token, flags) = receive(port, target, Class::Page, Actions::RETRY, 2)?;
    let [retried, page, syndrome, _] = inspect(token)?;
    check(
        flags.contains(Flags::ADDRESS_VALID | Flags::RETRYABLE)
            && retried == instruction
            && page == FAULT_PAGE
            && syndrome as u16 == 0x39,
    )?;
    map(space, page_region, FAULT_PAGE, Rights::READ)?;
    reply(token, fault::RETRY, [0; 3])?;
    let (token, flags) = receive(port, target, Class::Page, Actions::RETRY, 3)?;
    check(flags.contains(Flags::STORE) && inspect(token)?[2] as u16 == 4)?;
    protect(Rights::READ | Rights::WRITE)?;
    reply(token, fault::RETRY, [0; 3])?;
    wait_for_child(target)?;
    close(target)?;

    // The write fault is resolved by replacing the mapping with private
    // backing. Keep a second alias of the original to verify isolation.
    let alias = FAULT_PAGE + page_size;
    syscall::call(SPACE_UNMAP, space, [FAULT_PAGE, 0, 0, 0])?;
    let image = SHARED_VALUE.to_be_bytes();
    let load = [image.as_ptr().addr() as u64, image.len() as u64, 0, 0];
    syscall::call(REGION_LOAD, page_region, load)?;
    map(space, page_region, FAULT_PAGE, Rights::READ)?;
    map(space, page_region, alias, Rights::READ)?;
    let target = configure_child(
        funding,
        vacant,
        space,
        budget,
        stack,
        PROTECTION_FAULT,
        None,
        alias,
    )?;
    bind(target, port, Actions::RETRY)?;
    syscall::call(THREAD_START, target, [0; 4])?;
    let (token, flags) = receive(port, target, Class::Page, Actions::RETRY, 1)?;
    check(flags.contains(Flags::STORE) && inspect(token)?[2] as u16 == 4)?;
    let [_, _, shared] = syscall::call(OBJ_INFO, page_region, [0; 4])?;
    let [_, _, private] = syscall::call(OBJ_INFO, private_region, [0; 4])?;
    let replace = |expected| {
        syscall::call(
            SPACE_REPLACE,
            space,
            [
                FAULT_PAGE,
                private_region.raw(),
                expected,
                u64::from((Rights::READ | Rights::WRITE).bits()),
            ],
        )
    };
    check(replace(private) == Err(StatusCode::VALUE_CHANGED))?;
    check(replace(shared) == Err(StatusCode::NOT_QUIESCENT))?;
    map(root_space, page_region, FAULT_PAGE, Rights::READ)?;
    syscall::call(REGION_LOAD, private_region, [FAULT_PAGE, page_size, 0, 0])?;
    syscall::call(SPACE_UNMAP, root_space, [FAULT_PAGE, 0, 0, 0])?;
    replace(shared)?;
    check(replace(shared) == Err(StatusCode::VALUE_CHANGED))?;
    reply(token, fault::RETRY, [0; 3])?;
    wait_for_child(target)?;
    close(target)?;
    syscall::call(SPACE_UNMAP, space, [alias, 0, 0, 0])?;

    check_competing_replies(
        funding, vacant, space, budget, stack, port, page_region, private_region, page_size, cpu,
    )?;

    let target = configure_child(
        funding,
        vacant,
        space,
        budget,
        stack,
        INSTRUCTION_FAULT,
        None,
        0,
    )?;
    bind(target, port, Actions::empty())?;
    syscall::call(THREAD_START, target, [0; 4])?;
    let (token, _) = receive(port, target, Class::Instruction, Actions::empty(), 1)?;
    reply(token, fault::LEAVE_STOPPED, [0; 3])?;
    wait_for_fault(target, StatusCode::FAULT)?;
    check(syscall::call(THREAD_RESUME, target, [0; 4]) == Err(StatusCode::NOT_QUIESCENT))?;
    kill(target)?;
    close(target)?;

    for kill_target in [false, true] {
        let target = configure_child(
            funding,
            vacant,
            space,
            budget,
            stack,
            INSTRUCTION_FAULT,
            None,
            0,
        )?;
        bind(target, port, Actions::TERMINATE)?;
        syscall::call(THREAD_START, target, [0; 4])?;
        let (token, _) = receive(port, target, Class::Instruction, Actions::TERMINATE, 1)?;
        if kill_target {
            kill(target)?;
            check(inspect(token) == Err(StatusCode::FAULT_CLOSED))?;
            check(reply(token, fault::TERMINATE, [0; 3]) == Err(StatusCode::FAULT_CLOSED))?;
        } else {
            reply(token, fault::TERMINATE, [0; 3])?;
        }
        let outcome = if kill_target {
            ThreadExit::Killed
        } else {
            ThreadExit::FaultTerminated
        };
        check_thread_exit(target, outcome)?;
        close(target)?;
    }

    let handler_budget = create_object(funding, ObjectType::Budget, vacant, 0)?;
    syscall::call(
        BUDGET_CONFIG,
        handler_budget,
        [cpu, 8_000_000, 10_000_000, u64::from(CHILD_PRIORITY)],
    )?;
    syscall::call(SPACE_UNMAP, space, [FAULT_PAGE, 0, 0, 0])?;
    map(space, private_region, alias, rw)?;
    let handler = launch_child(
        funding,
        vacant,
        space,
        handler_budget,
        alias + page_size - REGISTER_SAVE_AREA,
        DROP_FAULT,
        Some((port, Rights::READ)),
        0,
    )?;
    let target = configure_child(
        funding,
        vacant,
        space,
        budget,
        stack,
        PAGE_FAULT,
        None,
        0,
    )?;
    bind(target, port, Actions::RETRY)?;
    syscall::call(THREAD_START, target, [0; 4])?;
    wait_for_child(handler)?;
    wait_for_fault(target, StatusCode::HANDLER_UNAVAILABLE)?;
    check_unmapped(space)?;
    kill(target)?;
    close(handler)?;
    close(handler_budget)?;
    close(target)?;
    syscall::call(SPACE_UNMAP, space, [alias, 0, 0, 0])?;

    let target = configure_child(
        funding,
        vacant,
        space,
        budget,
        stack,
        INSTRUCTION_FAULT,
        None,
        0,
    )?;
    bind(target, port, Actions::empty())?;
    syscall::call(THREAD_START, target, [0; 4])?;
    wait_for_fault(target, StatusCode::WOULD_BLOCK)?;
    close(port)?;
    wait_for_fault(target, StatusCode::HANDLER_UNAVAILABLE)?;
    kill(target)?;
    close(target)?;

    let target = launch_child(
        funding,
        vacant,
        space,
        budget,
        stack,
        INSTRUCTION_FAULT,
        None,
        0,
    )?;
    wait_for_fault(target, StatusCode::HANDLER_UNAVAILABLE)?;
    kill(target)?;
    close(target)?;
    Ok(())
}

fn check_competing_replies(
    funding: Handle,
    vacant: &mut u32,
    space: Handle,
    budget: Handle,
    stack: u64,
    port: Handle,
    page_region: Handle,
    private_region: Handle,
    page_size: u64,
    cpu: u64,
) -> Result<(), StatusCode> {
    let alias = FAULT_PAGE + page_size;
    let rw = Rights::READ | Rights::WRITE;
    syscall::call(SPACE_UNMAP, space, [FAULT_PAGE, 0, 0, 0])?;
    map(space, private_region, alias, rw)?;
    let peer_budget = create_object(funding, ObjectType::Budget, vacant, 0)?;
    syscall::call(
        BUDGET_CONFIG,
        peer_budget,
        [cpu, 8_000_000, 10_000_000, u64::from(CHILD_PRIORITY)],
    )?;
    let start = |vacant: &mut u32, budget, stack| {
        let target = configure_child(funding, vacant, space, budget, stack, PAGE_FAULT, None, 0)?;
        syscall::call(
            THREAD_SET_FAULT, target, [port.raw(), u64::from(Actions::RETRY.bits()), 0, 0],
        )?;
        syscall::call(THREAD_START, target, [0; 4])?;
        Ok::<_, StatusCode>(target)
    };

    let killed = start(vacant, budget, stack)?;
    let (token, _) = receive(port, killed, Class::Page, Actions::RETRY, 1)?;
    syscall::call(THREAD_KILL, killed, [0; 4])?;
    check_thread_exit(killed, ThreadExit::Killed)?;
    let usage = syscall::call(POOL_USAGE, funding, [0; 4])?;
    check(map_and_retry(token, space, page_region, 0, rw) == Err(StatusCode::FAULT_CLOSED))?;
    check_unmapped(space)?;
    check(syscall::call(POOL_USAGE, funding, [0; 4])? == usage)?;
    syscall::call(OBJ_CLOSE, killed, [0; 4])?;

    let first = start(vacant, budget, stack)?;
    let (token, _) = receive(port, first, Class::Page, Actions::RETRY, 1)?;
    let peer = start(vacant, peer_budget, alias + page_size - REGISTER_SAVE_AREA)?;
    wait_for_fault(peer, StatusCode::WOULD_BLOCK)?;
    map_and_retry(token, space, page_region, 0, rw)?;
    let (token, _) = receive(port, peer, Class::Page, Actions::RETRY, 1)?;
    wait_for_child(first)?;
    let before = syscall::call(SPACE_QUERY, space, [FAULT_PAGE, 0, 0, 0])?;
    let usage = syscall::call(POOL_USAGE, funding, [0; 4])?;
    check(
        map_and_retry(token, space, private_region, 0, Rights::READ)
            == Err(StatusCode::ADDRESS_CONFLICT),
    )?;
    check(syscall::call(SPACE_QUERY, space, [FAULT_PAGE, 0, 0, 0])? == before)?;
    check(syscall::call(POOL_USAGE, funding, [0; 4])? == usage)?;
    check(inspect(token)?[1] == FAULT_PAGE)?;
    reply(token, fault::RETRY, [0; 3])?;
    wait_for_child(peer)?;
    for handle in [first, peer, peer_budget] {
        syscall::call(OBJ_CLOSE, handle, [0; 4])?;
    }
    syscall::call(SPACE_UNMAP, space, [alias, 0, 0, 0])?;
    Ok(())
}

fn duplicate(handle: Handle, vacant: &mut u32, rights: Rights) -> Result<Handle, StatusCode> {
    let [raw, ..] = syscall::call(
        CAP_DUP, handle, [take_slot(vacant)?, u64::from(rights.bits()), 0, 0],
    )?;
    Ok(Handle::from_raw(raw))
}

fn check_unmapped(space: Handle) -> Result<(), StatusCode> {
    check(syscall::call(SPACE_QUERY, space, [FAULT_PAGE, 0, 0, 0]) == Err(StatusCode::INVALID_ADDRESS))
}

pub(super) fn receive(
    port: Handle,
    target: Handle,
    class: Class,
    actions: Actions,
    expected_generation: u64,
) -> Result<(u64, Flags), StatusCode> {
    let [now, ..] = syscall::call(TIME_NOW, NULL, [0; 4])?;
    let [_, _, expected_incarnation] = syscall::call(OBJ_INFO, target, [0; 4])?;
    let [header, incarnation, generation, token] =
        syscall::call_registers(PORT_RECV, port.raw(), [0, 0, 0, now + 1_000_000_000])?;
    check(
        token & REPLY_TOKEN_BIT != 0
            && incarnation == expected_incarnation
            && generation == expected_generation,
    )?;
    check(header as u8 == class as u8 && header >> 16 == u64::from(actions.bits()))?;
    let flags = Flags::from_bits((header >> 8) as u8).ok_or(StatusCode::INTERNAL_FAILURE)?;
    Ok((token, flags))
}

fn inspect(token: u64) -> Result<[u64; 4], StatusCode> {
    syscall::call_registers(FAULT_INFO, token, [0; 4])
}

fn reply(
    token: u64,
    action: u64,
    [descriptor, instruction, stack]: [u64; 3],
) -> Result<[u64; 4], StatusCode> {
    syscall::call_registers(FAULT_REPLY, token, [action, descriptor, instruction, stack])
}

fn wait_for_fault(thread: Handle, status: StatusCode) -> Result<(), StatusCode> {
    let [start, ..] = syscall::call(TIME_NOW, NULL, [0; 4])?;
    loop {
        if syscall::call(THREAD_FAULT_STATUS, thread, [0; 4])? == [u64::from(status.raw()), 1, 0]
            && syscall::call(THREAD_REGS, thread, [0; 4])?[0] == ThreadState::Faulted as u64
        {
            return Ok(());
        }
        wait_turn(start)?;
    }
}

fn wait_turn(start: u64) -> Result<(), StatusCode> {
    let [now, ..] = syscall::call(TIME_NOW, NULL, [0; 4])?;
    if now.saturating_sub(start) >= 1_000_000_000 {
        return Err(StatusCode::TIMED_OUT);
    }
    syscall::call(THREAD_YIELD, NULL, [0; 4])?;
    Ok(())
}

fn check(condition: bool) -> Result<(), StatusCode> {
    condition.then_some(()).ok_or(StatusCode::INTERNAL_FAILURE)
}
