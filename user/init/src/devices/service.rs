// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

use super::{console::Console, eckd::merge_regions};
use crate::{
    CHILD_ENTRY, CHILD_PRIORITY, CHILD_STACK, REGISTER_SAVE_AREA, check_thread_exit, configure_child_in,
    create_object, faults, find_region,
    image::Child,
    map, split_region, take_slot, wait_for_state, wait_generation,
    workload::{CHILD_SUCCESS, DASD_READ, DASD_SERVER_GONE, FAULT_PAGE},
};
use affine_uf::{
    bootstrap::Manifest,
    device::EckdExtent,
    fault::{Actions, Class},
    object::{CSpaceSize, Handle, ObjectType, Rights},
    status::StatusCode,
    syscall::{
        self,         BUDGET_CONFIG, CAP_DUP, CAP_MOVE, CAP_REVOKE, DEVICE_FENCE, DEVICE_RESET, OBJ_CLOSE, OBJ_CREATE,
        POOL_USAGE, REGION_LOAD, REGION_ZERO, SPACE_MAP, SPACE_QUERY, SPACE_UNMAP, THREAD_KILL,
        THREAD_SET_FAULT, THREAD_START, THREAD_WAIT_INFO,
    },
    task::TaskState,
    thread::{InitialRegisters, ThreadExit, ThreadState},
};
use affine_uf::{css, task};

const OUTPUT: u64 = 0x00A0_0000;
const DRIVER_RIGHTS: Rights = Rights::READ.union(Rights::WRITE).union(Rights::MANAGE);

pub(super) fn check(
    disk: Handle,
    console: Option<Handle>,
    manifest: &Manifest<'_>,
    funding: Handle,
    root_space: Handle,
    page: u64,
    client_cpu: u64,
) -> Result<(), StatusCode> {
    let baseline = syscall::call(POOL_USAGE, funding, [0; 4])?;
    let mut vacant = manifest.header.first_vacant;
    let stress = cfg!(feature = "css-stress");
    let total = if stress { 11 * page } else { 10 * page };
    let (first, bytes) = find_region(manifest, total)?;
    let tail = if bytes > total {
        Some(split_region(first, total, funding, &mut vacant)?)
    } else {
        None
    };
    let mut pages = [first; 9];
    for index in 1..pages.len() {
        pages[index] = split_region(pages[index - 1], page, funding, &mut vacant)?;
    }
    let [d0, d1, d2, d3, c0, c1, c2, c3, last] = pages;
    let (peer_stack, buffer) = if stress {
        (Some(last), split_region(last, page, funding, &mut vacant)?)
    } else {
        (None, last)
    };
    let driver_image = [d0, d1, d2, d3];
    let client_image = [c0, c1, c2, c3];
    Child::dasd(page)?.load(driver_image, page)?;
    Child::parse(page)?.load(client_image, page)?;
    let driver_space = create_object(funding, ObjectType::Space, &mut vacant, 0)?;
    let client_space = create_object(funding, ObjectType::Space, &mut vacant, 0)?;
    Child::map(driver_space, driver_image, page)?;
    Child::map(client_space, client_image, page)?;
    if let Some(stack) = peer_stack {
        syscall::call(REGION_ZERO, stack, [0; 4])?;
        map(driver_space, stack, CHILD_STACK + page, Rights::READ | Rights::WRITE)?;
    }
    let driver_budget = create_budget(funding, &mut vacant, u64::from(manifest.header.cpu))?;
    let client_budget = create_budget(funding, &mut vacant, client_cpu)?;
    let port = create_port(
        funding,
        &mut vacant,
        Rights::READ | Rights::WRITE | Rights::DUP,
    )?;
    let completion = create_port(funding, &mut vacant, Rights::READ | Rights::DUP)?;
    let branch = css::derive_extent(
        disk,
        take_slot(&mut vacant)? as u32,
        DRIVER_RIGHTS | Rights::DUP | Rights::REVOKE,
        EckdExtent::new(0, 1).unwrap(),
    )?;
    let nested = take_slot(&mut vacant)? as u32;
    if css::derive_extent(branch, nested, Rights::READ, EckdExtent::new(0, 2).unwrap())
        != Err(StatusCode::MISSING_RIGHT)
    {
        return Err(StatusCode::INTERNAL_FAILURE);
    }
    let nested = css::derive_extent(branch, nested, Rights::READ, EckdExtent::new(0, 1).unwrap())?;
    syscall::call(OBJ_CLOSE, nested, [0; 4])?;
    let console = console
        .map(|device| Console::open(device, funding, take_slot(&mut vacant)?))
        .transpose()?;
    let mut session = Session {
        funding,
        vacant,
        driver_budget,
        client_budget,
        driver_space,
        client_space,
        port,
        completion,
        branch,
        buffer,
        page,
    };
    session.initialize_buffer()?;
    session.map_client_buffer()?;

    let (driver, device) = session.start_driver()?;
    session.read(device)?;
    if syscall::call(DEVICE_RESET, branch, [0; 4]) != Err(StatusCode::MISSING_RIGHT)
        || syscall::call(DEVICE_FENCE, branch, [0; 4]) != Err(StatusCode::MISSING_RIGHT)
        || css::map_from_device(branch, buffer, 0, page) != Err(StatusCode::MISSING_RIGHT)
    {
        return Err(StatusCode::INTERNAL_FAILURE);
    }
    if let Some(console) = &console {
        console.write(format_args!("ROOT TASK DASD SERVICE VERIFIED"))?;
    }
    wait_for_state(driver, ThreadState::WaitingForPort)?;
    if map(root_space, buffer, OUTPUT, Rights::READ | Rights::EXEC) != Err(StatusCode::BUSY) {
        return Err(StatusCode::INTERNAL_FAILURE);
    }
    stop(driver)?;
    session.check_unpinned(root_space)?;
    if let Some(console) = &console {
        console.write(format_args!("ROOT TASK DASD IDLE DMA RELEASE VERIFIED"))?;
    }

    if let Some(peer_stack) = peer_stack {
        let console = console.as_ref().ok_or(StatusCode::DEVICE_ERROR)?;
        let peer_budget = create_budget(funding, &mut session.vacant, client_cpu)?;
        let fault_port = create_port(funding, &mut session.vacant, Rights::READ | Rights::WRITE)?;
        let (group, driver, peer, device) = session.start_driver_task(peer_budget)?;
        session.crash(
            group, driver, peer, device, disk, console, root_space, fault_port,
            peer_stack,
        )?;
        syscall::call(OBJ_CLOSE, fault_port, [0; 4])?;
        syscall::call(OBJ_CLOSE, peer_budget, [0; 4])?;
        let (replacement, device) = session.start_driver()?;
        session.read(device)?;
        stop(replacement)?;
        session.check_unpinned(root_space)?;
        console.write(format_args!("ROOT TASK DASD DRIVER RESTART VERIFIED"))?;
    }
    if let Some(console) = console {
        console.close()?;
    }
    for handle in [
        branch,
        port,
        completion,
        driver_budget,
        client_budget,
        driver_space,
        client_space,
    ] {
        syscall::call(OBJ_CLOSE, handle, [0; 4])?;
    }
    if let Some(stack) = peer_stack {
        merge_regions(stack, buffer)?;
    }
    for region in &pages[1..] {
        merge_regions(first, *region)?;
    }
    if let Some(tail) = tail {
        merge_regions(first, tail)?;
    }
    if syscall::call(POOL_USAGE, funding, [0; 4])? != baseline {
        return Err(StatusCode::INTERNAL_FAILURE);
    }
    Ok(())
}

struct Session {
    funding: Handle,
    vacant: u32,
    driver_budget: Handle,
    client_budget: Handle,
    driver_space: Handle,
    client_space: Handle,
    port: Handle,
    completion: Handle,
    branch: Handle,
    buffer: Handle,
    page: u64,
}

impl Session {
    fn cspace(&mut self) -> Result<Handle, StatusCode> {
        let size = CSpaceSize {
            initial: 8,
            maximum: 8,
        };
        create_object(
            self.funding,
            ObjectType::CSpace,
            &mut self.vacant,
            size.raw(),
        )
    }

    fn grant(
        &mut self,
        cspace: Handle,
        slot: u64,
        source: Handle,
        rights: Rights,
    ) -> Result<u64, StatusCode> {
        let grant = duplicate(take_slot(&mut self.vacant)?, source, rights)?;
        let [handle, ..] = syscall::call(CAP_MOVE, grant, [0, cspace.raw(), slot, 0])?;
        Ok(handle)
    }

    fn driver_cspace(&mut self) -> Result<(Handle, [u64; 5]), StatusCode> {
        let cspace = self.cspace()?;
        let port = self.grant(cspace, 0, self.port, Rights::READ)?;
        let completion = self.grant(cspace, 1, self.completion, Rights::READ)?;
        let device = self.grant(cspace, 2, self.branch, DRIVER_RIGHTS)?;
        let buffer = self.grant(cspace, 3, self.buffer, Rights::WRITE)?;
        Ok((cspace, [port, completion, device, buffer, 2 * self.page]))
    }

    fn start_driver(&mut self) -> Result<(Handle, u64), StatusCode> {
        let (cspace, args) = self.driver_cspace()?;
        let thread = self.start(self.driver_space, self.driver_budget, cspace, args)?;
        Ok((thread, args[2]))
    }

    fn start_driver_task(
        &mut self,
        peer_budget: Handle,
    ) -> Result<(Handle, Handle, Handle, u64), StatusCode> {
        let (cspace, args) = self.driver_cspace()?;
        let group = task::create(
            self.funding,
            self.driver_space,
            cspace,
            take_slot(&mut self.vacant)? as u32,
            Rights::MANAGE | Rights::QUERY,
        )?;
        let mut member = |budget, arguments, stack| {
            let thread = create_object(self.funding, ObjectType::Thread, &mut self.vacant, 0)?;
            task::configure(
                thread,
                group,
                budget,
                InitialRegisters { entry: CHILD_ENTRY, stack, priority: CHILD_PRIORITY, arguments },
                0,
            )?;
            Ok::<_, StatusCode>(thread)
        };
        let stack = CHILD_STACK + self.page - REGISTER_SAVE_AREA;
        let driver = member(self.driver_budget, args, stack)?;
        let peer = member(peer_budget, [0, 0, 0, FAULT_PAGE, 0], stack + self.page)?;
        syscall::call(THREAD_START, driver, [0; 4])?;
        Ok((group, driver, peer, args[2]))
    }

    fn start_client(&mut self, device: u64, mode: u64) -> Result<Handle, StatusCode> {
        let cspace = self.cspace()?;
        let port = self.grant(cspace, 0, self.port, Rights::WRITE)?;
        self.start(
            self.client_space,
            self.client_budget,
            cspace,
            [mode, port, OUTPUT, device, 0],
        )
    }

    fn start(
        &mut self,
        space: Handle,
        budget: Handle,
        cspace: Handle,
        arguments: [u64; 5],
    ) -> Result<Handle, StatusCode> {
        let thread = configure_child_in(
            self.funding,
            &mut self.vacant,
            space,
            budget,
            CHILD_STACK + self.page - REGISTER_SAVE_AREA,
            cspace,
            arguments,
            0,
        )?;
        syscall::call(THREAD_START, thread, [0; 4])?;
        Ok(thread)
    }

    fn read(&mut self, device: u64) -> Result<(), StatusCode> {
        let client = self.start_client(device, DASD_READ)?;
        check_thread_exit(client, ThreadExit::Exited(CHILD_SUCCESS))?;
        syscall::call(OBJ_CLOSE, client, [0; 4]).map(|_| ())
    }

    fn initialize_buffer(&mut self) -> Result<(), StatusCode> {
        let upper = split_region(self.buffer, self.page, self.funding, &mut self.vacant)?;
        // Seed both pages so the client can distinguish DMA from untouched memory.
        let poison = [0xA5_u8];
        for region in [self.buffer, upper] {
            syscall::call(
                REGION_LOAD,
                region,
                [poison.as_ptr().addr() as u64, 1, 0, 0],
            )?;
        }
        merge_regions(self.buffer, upper)
    }

    fn map_client_buffer(&self) -> Result<(), StatusCode> {
        for offset in [0, self.page] {
            syscall::call(
                SPACE_MAP,
                self.client_space,
                [
                    OUTPUT + offset,
                    self.buffer.raw(),
                    offset,
                    u64::from(Rights::READ.bits()),
                ],
            )?;
        }
        Ok(())
    }

    fn check_unpinned(&self, root_space: Handle) -> Result<(), StatusCode> {
        map(root_space, self.buffer, OUTPUT, Rights::READ | Rights::EXEC)?;
        syscall::call(SPACE_UNMAP, root_space, [OUTPUT, 0, 0, 0]).map(|_| ())
    }

    fn crash(
        &mut self,
        group: Handle,
        driver: Handle,
        peer: Handle,
        device: u64,
        disk: Handle,
        console: &Console,
        root_space: Handle,
        fault_port: Handle,
        peer_stack: Handle,
    ) -> Result<(), StatusCode> {
        wait_for_state(driver, ThreadState::WaitingForPort)?;
        let [idle, ..] = syscall::call(THREAD_WAIT_INFO, driver, [0; 4])?;
        console.write(format_args!("ROOT TASK DASD DRIVER CRASH READY"))?;
        console.pause(500_000_000)?;
        let client = self.start_client(device, DASD_SERVER_GONE)?;
        wait_generation(driver, idle)?;
        // Let the emulator worker begin the read before cancelling its caller.
        console.pause(50_000_000)?;
        syscall::call(
            THREAD_SET_FAULT, peer,
            [fault_port.raw(), u64::from(Actions::RETRY.bits()), 0, 0],
        )?;
        syscall::call(THREAD_START, peer, [0; 4])?;
        let (token, _) = faults::receive(fault_port, peer, Class::Page, Actions::RETRY, 1)?;
        task::close(group)?;
        if affine_uf::fault::map_and_retry(token, self.driver_space, peer_stack, 0, Rights::READ)
            != Err(StatusCode::FAULT_CLOSED)
            || syscall::call(SPACE_QUERY, self.driver_space, [FAULT_PAGE, 0, 0, 0])
                != Err(StatusCode::INVALID_ADDRESS)
        {
            return Err(StatusCode::INTERNAL_FAILURE);
        }
        crate::shared_task::wait_task(group, TaskState::Closed, 0)?;
        for handle in [driver, peer] {
            check_thread_exit(handle, ThreadExit::Killed)?;
            syscall::call(OBJ_CLOSE, handle, [0; 4])?;
        }
        syscall::call(OBJ_CLOSE, group, [0; 4])?;
        if syscall::call(DEVICE_RESET, disk, [0; 4]) != Err(StatusCode::BUSY) {
            return Err(StatusCode::INTERNAL_FAILURE);
        }
        check_thread_exit(client, ThreadExit::Exited(CHILD_SUCCESS))?;
        syscall::call(OBJ_CLOSE, client, [0; 4])?;
        console.write(format_args!("ROOT TASK DASD DRIVER TASK CLOSED"))?;
        syscall::call(
            SPACE_UNMAP,
            self.client_space,
            [OUTPUT, 2 * self.page, 0, 0],
        )?;
        let pinned = || {
            if map(root_space, self.buffer, OUTPUT, Rights::READ | Rights::EXEC)
                == Err(StatusCode::BUSY)
            {
                Ok(())
            } else {
                Err(StatusCode::INTERNAL_FAILURE)
            }
        };
        pinned()?;
        syscall::call(CAP_REVOKE, self.branch, [0; 4])?;
        pinned()?;
        console.write(format_args!("ROOT TASK DASD DRIVER GRANT REVOKED"))?;
        console.pause(1_500_000_000)?;
        pinned()?;
        if syscall::call(DEVICE_FENCE, disk, [0; 4]) != Err(StatusCode::NOT_QUIESCENT) {
            return Err(StatusCode::INTERNAL_FAILURE);
        }
        console.write(format_args!("ROOT TASK DASD CRASH PIN VERIFIED"))?;
        let deadline = super::console::now()? + 1_000_000_000;
        loop {
            match syscall::call(DEVICE_RESET, disk, [0; 4]) {
                Ok([0, 0, 0]) => break,
                Err(StatusCode::NOT_QUIESCENT) if super::console::now()? < deadline => {
                    console.pause(10_000_000)?;
                }
                Err(error) => return Err(error),
                Ok(_) => return Err(StatusCode::INTERNAL_FAILURE),
            }
        }
        self.check_unpinned(root_space)?;
        self.initialize_buffer()?;
        self.map_client_buffer()
    }
}

fn stop(thread: Handle) -> Result<(), StatusCode> {
    syscall::call(THREAD_KILL, thread, [0; 4])?;
    check_thread_exit(thread, ThreadExit::Killed)?;
    syscall::call(OBJ_CLOSE, thread, [0; 4]).map(|_| ())
}

fn duplicate(slot: u64, source: Handle, rights: Rights) -> Result<Handle, StatusCode> {
    let [raw, ..] = syscall::call(CAP_DUP, source, [slot, u64::from(rights.bits()), 0, 0])?;
    Ok(Handle::from_raw(raw))
}

fn create_port(funding: Handle, vacant: &mut u32, rights: Rights) -> Result<Handle, StatusCode> {
    let [raw, ..] = syscall::call(
        OBJ_CREATE,
        funding,
        [
            ObjectType::Port as u64,
            take_slot(vacant)?,
            u64::from(rights.bits()),
            0,
        ],
    )?;
    Ok(Handle::from_raw(raw))
}

fn create_budget(funding: Handle, vacant: &mut u32, cpu: u64) -> Result<Handle, StatusCode> {
    let budget = create_object(funding, ObjectType::Budget, vacant, 0)?;
    syscall::call(
        BUDGET_CONFIG,
        budget,
        [cpu, 8_000_000, 10_000_000, u64::from(CHILD_PRIORITY)],
    )?;
    Ok(budget)
}
