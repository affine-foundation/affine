// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

use super::workload::{PUBLISHED, WAITER};
use super::{
    CHILD_PRIORITY, REGISTER_SAVE_AREA, create_object, launch_child, map, wait_for_child,
    wait_for_state,
};
use affine_uf::{
    object::{Handle, ObjectType, Rights},
    status::StatusCode,
    syscall::{
        self,         BUDGET_CONFIG, FUTEX_WAIT, FUTEX_WAKE, OBJ_CLOSE, REGION_ZERO, SPACE_UNMAP, THREAD_KILL,
        THREAD_REGS, THREAD_RESUME, THREAD_STOP,
    },
    thread::ThreadState,
};
use core::{
    ptr,
    sync::atomic::{AtomicU64, Ordering},
};

pub fn run(
    funding: Handle,
    vacant: &mut u32,
    space: Handle,
    budget: Handle,
    stack: u64,
    root_space: Handle,
    [region, stack_region]: [Handle; 2],
    page_size: u64,
    cpu: u64,
) -> Result<(), StatusCode> {
    let producer_address = super::workload::FAULT_PAGE;
    let consumer_address = producer_address + page_size;
    let second_stack = consumer_address + page_size;
    syscall::call(REGION_ZERO, region, [0; 4])?;
    syscall::call(REGION_ZERO, stack_region, [0; 4])?;
    map(
        root_space,
        region,
        producer_address,
        Rights::READ | Rights::WRITE,
    )?;
    map(space, region, consumer_address, Rights::READ)?;
    map(
        space,
        stack_region,
        second_stack,
        Rights::READ | Rights::WRITE,
    )?;

    let wait = |offset, expected| syscall::call(FUTEX_WAIT, region, [offset, expected, 0, 0]);
    let wake = |offset, count| syscall::call(FUTEX_WAKE, region, [offset, count, 0, 0]);
    if wait(0, 1) != Err(StatusCode::VALUE_CHANGED)
        || wait(1, 0) != Err(StatusCode::INVALID_ADDRESS)
        || wake(page_size, 1) != Err(StatusCode::INVALID_ADDRESS)
    {
        return Err(StatusCode::INTERNAL_FAILURE);
    }

    let peer_budget = create_object(funding, ObjectType::Budget, vacant, 0)?;
    syscall::call(
        BUDGET_CONFIG,
        peer_budget,
        [cpu, 8_000_000, 10_000_000, u64::from(CHILD_PRIORITY)],
    )?;
    let launch = |vacant: &mut u32, budget, stack| {
        launch_child(
            funding,
            vacant,
            space,
            budget,
            stack,
            WAITER,
            Some((region, Rights::READ)),
            consumer_address,
        )
    };
    let first = launch(vacant, budget, stack)?;
    wait_for_state(first, ThreadState::WaitingForFutex)?;
    let second = launch(
        vacant,
        peer_budget,
        second_stack + page_size - REGISTER_SAVE_AREA,
    )?;
    wait_for_state(second, ThreadState::WaitingForFutex)?;
    if wake(8, 1)? != [0; 3] || wake(0, 0)? != [0; 3] {
        return Err(StatusCode::INTERNAL_FAILURE);
    }
    syscall::call(THREAD_STOP, first, [0; 4])?;
    // The mapped page is outside the Rust image and the word is aligned.
    let shared =
        unsafe { AtomicU64::from_ptr(ptr::without_provenance_mut(producer_address as usize)) };
    shared.store(PUBLISHED, Ordering::Release);
    if wake(0, 1)? != [1, 0, 0]
        || syscall::call(THREAD_REGS, second, [0; 4])?[0] != ThreadState::WaitingForFutex as u64
    {
        return Err(StatusCode::INTERNAL_FAILURE);
    }
    syscall::call(THREAD_RESUME, first, [0; 4])?;
    wait_for_child(first)?;
    if wake(0, u64::MAX)? != [1, 0, 0] {
        return Err(StatusCode::INTERNAL_FAILURE);
    }
    wait_for_child(second)?;

    shared.store(0, Ordering::Release);
    let killed = launch(vacant, budget, stack)?;
    wait_for_state(killed, ThreadState::WaitingForFutex)?;
    syscall::call(THREAD_KILL, killed, [0; 4])?;
    if wake(0, 1)? != [0; 3] {
        return Err(StatusCode::INTERNAL_FAILURE);
    }
    for handle in [first, second, killed, peer_budget] {
        syscall::call(OBJ_CLOSE, handle, [0; 4])?;
    }
    syscall::call(SPACE_UNMAP, root_space, [producer_address, 0, 0, 0])?;
    syscall::call(SPACE_UNMAP, space, [consumer_address, 0, 0, 0])?;
    syscall::call(SPACE_UNMAP, space, [second_stack, 0, 0, 0])?;
    Ok(())
}
