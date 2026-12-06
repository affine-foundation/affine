// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

use super::{
    NULL, create_port, launch_child, take_slot, wait_for_child, wait_generation,
    workload::{RECEIVE_POOL_THRESHOLD, WAIT_SIGNAL_CANCEL, WAIT_SIGNAL_REARM},
};
use affine_uf::{
    object::{Handle, ObjectType, Rights},
    status::StatusCode,
    syscall::{
        self,         CAP_DUP, OBJ_CLOSE, OBJ_CREATE, POOL_MERGE, POOL_SPLIT, POOL_USAGE, PORT_RECV, SIGNAL_ARM,
        SIGNAL_BIND, SIGNAL_LABEL, SIGNAL_POOL_BIT, SIGNAL_RAISE, SIGNAL_SOURCE, SIGNAL_TIMER_BIT,
        SIGNAL_WAIT, THREAD_CANCEL_WAIT, TIME_NOW,
    },
};

const BADGE: u64 = 9;

pub fn run(
    funding: Handle,
    vacant: &mut u32,
    space: Handle,
    budget: Handle,
    stack: u64,
    page: u64,
) -> Result<(), StatusCode> {
    let rights = Rights::READ | Rights::WRITE | Rights::DUP | Rights::MANAGE;
    let [signal, ..] = syscall::call(
        OBJ_CREATE,
        funding,
        [
            ObjectType::Signal as u64,
            take_slot(vacant)?,
            u64::from(rights.bits()),
            0,
        ],
    )?;
    let signal = Handle::from_raw(signal);
    let [write, ..] = syscall::call(
        CAP_DUP,
        signal,
        [take_slot(vacant)?, u64::from(Rights::WRITE.bits()), 0, 0],
    )?;
    let write = Handle::from_raw(write);
    let wait = |deadline| syscall::call(SIGNAL_WAIT, signal, [deadline, 0, 0, 0]);
    let arm = |deadline| syscall::call(SIGNAL_ARM, signal, [deadline, 0, 0, 0]);
    let raise = |bits| syscall::call(SIGNAL_RAISE, signal, [bits, 0, 0, 0]);
    let now = || syscall::call(TIME_NOW, NULL, [0; 4]).map(|words| words[0]);
    let close = |handle| syscall::call(OBJ_CLOSE, handle, [0; 4]);

    if syscall::call(SIGNAL_WAIT, write, [0; 4]) != Err(StatusCode::MISSING_RIGHT) {
        return Err(StatusCode::INTERNAL_FAILURE);
    }
    raise(2)?;
    raise(6)?;
    if wait(0)? != [6, 0, 0] || wait(now()? + 1_000_000) != Err(StatusCode::TIMED_OUT) {
        return Err(StatusCode::INTERNAL_FAILURE);
    }

    let port = create_port(funding, vacant)?;
    let bind = || syscall::call(SIGNAL_BIND, signal, [port.raw(), BADGE, 0, 0]);
    if syscall::call(SIGNAL_SOURCE, signal, [funding.raw(), 0, 0, 0])
        != Err(StatusCode::NOT_QUIESCENT)
    {
        return Err(StatusCode::INTERNAL_FAILURE);
    }
    let [manager, ..] = syscall::call(
        CAP_DUP,
        signal,
        [take_slot(vacant)?, u64::from(Rights::MANAGE.bits()), 0, 0],
    )?;
    let manager = Handle::from_raw(manager);
    syscall::call(SIGNAL_ARM, manager, [now()? + 1_000_000_000, 0, 0, 0])?;
    close(manager)?;
    if bind() != Err(StatusCode::BUSY) {
        return Err(StatusCode::INTERNAL_FAILURE);
    }
    for mode in [WAIT_SIGNAL_REARM, WAIT_SIGNAL_CANCEL] {
        let child = launch_child(
            funding,
            vacant,
            space,
            budget,
            stack,
            mode,
            Some((signal, Rights::READ)),
            0,
        )?;
        let generation = wait_generation(child, 0)?;
        if mode == WAIT_SIGNAL_REARM {
            arm(now()? + 10_000_000)?;
            if wait(now()? + 1_000_000_000)? != [SIGNAL_TIMER_BIT, 0, 0] {
                return Err(StatusCode::INTERNAL_FAILURE);
            }
        } else {
            if bind() != Err(StatusCode::BUSY) {
                return Err(StatusCode::INTERNAL_FAILURE);
            }
            syscall::call(THREAD_CANCEL_WAIT, child, [generation, 0, 0, 0])?;
        }
        wait_for_child(child)?;
        close(child)?;
    }

    raise(0x80)?;
    let [read, ..] = syscall::call(
        CAP_DUP,
        port,
        [take_slot(vacant)?, u64::from(Rights::READ.bits()), 0, 0],
    )?;
    let read = Handle::from_raw(read);
    syscall::call(SIGNAL_BIND, signal, [read.raw(), BADGE, 0, 0])?;
    close(read)?;
    let delivered = syscall::call_registers(PORT_RECV, port.raw(), [0; 4])?;
    if wait(0) != Err(StatusCode::BUSY) || delivered != [SIGNAL_LABEL, BADGE, 0x80, 0] {
        return Err(StatusCode::INTERNAL_FAILURE);
    }
    if syscall::call(SIGNAL_SOURCE, write, [funding.raw(), 0, 0, 0])
        != Err(StatusCode::MISSING_RIGHT)
    {
        return Err(StatusCode::INTERNAL_FAILURE);
    }
    pool_threshold(funding, vacant, signal, port, page)?;
    let pool = split(
        funding,
        take_slot(vacant)?,
        page,
        Rights::QUERY | Rights::MANAGE,
    )?;
    syscall::call(SIGNAL_SOURCE, signal, [pool.raw(), 0, 0, 0])?;
    let receiver = launch_child(
        funding,
        vacant,
        space,
        budget,
        stack,
        RECEIVE_POOL_THRESHOLD,
        Some((port, Rights::READ)),
        BADGE,
    )?;
    wait_generation(receiver, 0)?;
    let charge = charge_page(pool, take_slot(vacant)?)?;
    wait_for_child(receiver)?;
    close(receiver)?;
    close(charge)?;
    close(pool)?;
    close(write)?;
    close(signal)?;
    close(port)?;
    Ok(())
}

fn pool_threshold(
    funding: Handle,
    vacant: &mut u32,
    signal: Handle,
    port: Handle,
    page: u64,
) -> Result<(), StatusCode> {
    let set_source =
        |pool: Handle, bytes| syscall::call(SIGNAL_SOURCE, signal, [pool.raw(), bytes, 0, 0]);
    let close = |handle| syscall::call(OBJ_CLOSE, handle, [0; 4]);
    let receive = |ns| {
        let [now, ..] = syscall::call(TIME_NOW, NULL, [0; 4])?;
        syscall::call_registers(PORT_RECV, port.raw(), [0, 0, 0, now + ns])
    };
    let quiet = || receive(20_000_000) == Err(StatusCode::TIMED_OUT);
    let edge = [SIGNAL_LABEL, BADGE, SIGNAL_POOL_BIT, 0];
    let rights = Rights::QUERY | Rights::MANAGE;
    let baseline = syscall::call(POOL_USAGE, funding, [0; 4])?;
    let pool_slot = take_slot(vacant)?;
    let first_slot = take_slot(vacant)?;
    let second_slot = take_slot(vacant)?;
    let pool = split(funding, pool_slot, 6 * page, rights)?;
    set_source(pool, 2 * page)?;
    if set_source(pool, 0) != Err(StatusCode::BUSY)
        || split(pool, first_slot, 6 * page, rights) != Err(StatusCode::OUT_OF_POOL)
    {
        return Err(StatusCode::INTERNAL_FAILURE);
    }

    let first = split(pool, first_slot, page, Rights::MANAGE)?;
    if set_source(first, 0) != Err(StatusCode::MISSING_RIGHT) || !quiet() {
        return Err(StatusCode::INTERNAL_FAILURE);
    }
    let second = split(pool, second_slot, page, rights)?;
    if syscall::call(POOL_USAGE, pool, [0; 4])? != [6 * page, 2 * page, 2 * page]
        || receive(1_000_000_000)? != edge
    {
        return Err(StatusCode::INTERNAL_FAILURE);
    }

    close(second)?;
    for _ in 0..2 {
        close(split(pool, second_slot, page, rights)?)?;
    }
    if receive(1_000_000_000)? != edge || !quiet() {
        return Err(StatusCode::INTERNAL_FAILURE);
    }

    let second = split(pool, second_slot, page, rights)?;
    receive(1_000_000_000)?;
    set_source(NULL, 0)?;
    set_source(pool, 2 * page)?;
    if receive(1_000_000_000)? != edge {
        return Err(StatusCode::INTERNAL_FAILURE);
    }
    close(second)?;
    close(first)?;
    syscall::call(POOL_MERGE, funding, [pool.raw(), 0, 0, 0])?;
    if set_source(pool, 2 * page) != Err(StatusCode::PEER_CLOSED) {
        return Err(StatusCode::INTERNAL_FAILURE);
    }
    close(pool)?;

    // Allocate through the frame allocator this time. The charge pins the
    // descriptor after its last Pool handle closes.
    let pool = split(funding, pool_slot, page, rights | Rights::DUP)?;
    let [observer, ..] = syscall::call(
        CAP_DUP,
        pool,
        [second_slot, u64::from(Rights::QUERY.bits()), 0, 0],
    )?;
    let observer = Handle::from_raw(observer);
    if split(observer, first_slot, 0, Rights::QUERY) != Err(StatusCode::MISSING_RIGHT)
        || syscall::call(
            CAP_DUP,
            observer,
            [first_slot, u64::from(Rights::QUERY.bits()), 0, 0],
        ) != Err(StatusCode::MISSING_RIGHT)
    {
        return Err(StatusCode::INTERNAL_FAILURE);
    }
    set_source(observer, 0)?;
    let charge = charge_page(pool, first_slot)?;
    if receive(1_000_000_000)? != edge
        || syscall::call(POOL_USAGE, pool, [0; 4])? != [page, page, 0]
    {
        return Err(StatusCode::INTERNAL_FAILURE);
    }
    close(pool)?;
    if set_source(funding, 0) != Err(StatusCode::BUSY)
        || syscall::call(POOL_USAGE, observer, [0; 4])? != [page, page, 0]
    {
        return Err(StatusCode::INTERNAL_FAILURE);
    }
    close(observer)?;
    set_source(funding, 0)?;
    set_source(NULL, 0)?;
    close(charge)?;
    if !quiet() || syscall::call(POOL_USAGE, funding, [0; 4])? != baseline {
        return Err(StatusCode::INTERNAL_FAILURE);
    }
    Ok(())
}

fn split(parent: Handle, index: u64, bytes: u64, rights: Rights) -> Result<Handle, StatusCode> {
    syscall::call(
        POOL_SPLIT,
        parent,
        [bytes, index, u64::from(rights.bits()), 0],
    )
    .map(|[raw, ..]| Handle::from_raw(raw))
}

fn charge_page(pool: Handle, index: u64) -> Result<Handle, StatusCode> {
    syscall::call(OBJ_CREATE, pool, [ObjectType::Signal as u64, index, 0, 0])
        .map(|[raw, ..]| Handle::from_raw(raw))
}
