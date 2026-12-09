// SPDX-License-Identifier: Apache-2.0

mod fault;
mod image;
mod inventory;
mod process;
mod slots;
mod storage;

use affine_demo::{
    control::{self, NULL, now},
    evidence,
};
use affine_uf::syscall;
use affine_uf::{
    bootstrap::Manifest,
    fault::{LEAVE_STOPPED, REPLY_TOKEN_BIT},
    machine::MachineInfo,
    object::{Handle, ObjectType, Rights},
    status::StatusCode,
    syscall::{
        CAP_DUP, CAP_MOVE, DEVICE_FENCE, DEVICE_RESET, FAULT_REPLY, MACHINE_INFO, OBJ_CLOSE, OBJ_CREATE,
        POOL_MERGE, POOL_SPLIT, POOL_USAGE, PORT_MESSAGE, PORT_RECV, PORT_REPLY, REPLY_DETACH,
        REPLY_SEND,
    },
    thread::ThreadExit,
};
use fault::ApplicationFault;
use image::Image;
use inventory::Inventory;
use process::Process;
use slots::Slots;
use storage::Storage;

const EXIT_POLL_NS: u64 = 25_000_000;
const RECOVERY_POLL_NS: u64 = 5_000_000;
const RECOVERY_LIMIT_NS: u64 = 4_000_000_000;
const MAX_SERVICE_FAILURES: u64 = 3;
const SERVICE_QUOTA: u64 = 2 << 20;
const STORAGE_QUOTA: u64 = 1 << 20;

pub fn run(pool: Handle, manifest: &Manifest<'_>) -> Result<(), StatusCode> {
    let machine = MachineInfo::from_words(syscall::call(MACHINE_INFO, NULL, [0; 4])?);
    if machine.base_page_bytes != 4096 {
        return Err(StatusCode::UNSUPPORTED);
    }

    let mut slots = Slots::new(manifest.header);
    let inventory = Inventory::discover(manifest, pool, &mut slots)?;
    let terminal = inventory.console;
    let funding = handle(
        POOL_SPLIT,
        pool,
        [
            SERVICE_QUOTA,
            slots.take()?,
            u64::from((Rights::MANAGE | Rights::QUERY).bits()),
            0,
        ],
    )?;
    let pool_usage = || syscall::call(POOL_USAGE, funding, [0; 4]);
    let initial_charge = pool_usage()?;
    let image = Image::prepare(funding, manifest, &mut slots)?;
    let storage_image = Image::prepare_storage(funding, manifest, &mut slots)?;
    let space = manifest
        .grants()
        .find(|grant| grant.kind() == Some(ObjectType::Space))
        .ok_or(StatusCode::INVALID_HANDLE)?
        .handle;
    let storage_pool = handle(
        POOL_SPLIT,
        funding,
        [
            STORAGE_QUOTA,
            slots.take()?,
            u64::from((Rights::MANAGE | Rights::QUERY).bits()),
            0,
        ],
    )?;
    let mut storage = Storage::open(
        storage_pool,
        space,
        inventory.disk,
        &storage_image,
        &mut slots,
        manifest.header.cpu,
    )?;
    let idle_charge = pool_usage()?;
    let mut generation = 1;
    let mut previous = control::FIRST_START;
    let mut previous_fault = None;
    let mut failures = 0;
    loop {
        let service = Service::start(
            funding,
            terminal,
            &image,
            storage.request_port(),
            &mut slots,
            manifest.header.cpu,
            generation,
            previous,
            previous_fault,
        )?;
        let outcome = service.monitor(&inventory, &mut storage, &mut slots);
        let recovery = service.recover(terminal, &mut slots, outcome);
        let (outcome, timing) = recovery?;
        if pool_usage()? != idle_charge {
            return Err(StatusCode::INTERNAL_FAILURE);
        }
        previous_fault = None;
        match outcome {
            Outcome::Exit(ThreadExit::Exited(0)) => break,
            Outcome::Restart => previous = control::IDLE_RESTART,
            #[cfg(feature = "recovery-test")]
            Outcome::Probe(_) => {
                previous = timing.ok_or(StatusCode::INTERNAL_FAILURE)?.encode();
            }
            Outcome::Fault(fault) => {
                failures += 1;
                if failures >= MAX_SERVICE_FAILURES {
                    return Err(StatusCode::FAULT);
                }
                previous_fault = Some(fault);
                previous = control::FAILED_SERVICE;
            }
            Outcome::Exit(exit) => {
                failures += 1;
                if failures >= MAX_SERVICE_FAILURES {
                    return Err(exit_status(exit));
                }
                previous = control::FAILED_SERVICE;
            }
        }
        #[cfg(not(feature = "recovery-test"))]
        let _ = timing;
        generation += 1;
    }
    storage.close(&mut slots)?;
    syscall::call(POOL_MERGE, funding, [storage_pool.raw(), 0, 0, 0])?;
    close(storage_pool, &mut slots)?;
    storage_image.release(&mut slots)?;
    image.release(&mut slots)?;
    if pool_usage()? != initial_charge {
        return Err(StatusCode::INTERNAL_FAILURE);
    }
    syscall::call(POOL_MERGE, pool, [funding.raw(), 0, 0, 0])?;
    close(funding, &mut slots)?;
    close(inventory.console, &mut slots)?;
    close(inventory.disk, &mut slots)
}

#[derive(Clone, Copy)]
enum Outcome {
    Exit(ThreadExit),
    Fault(ApplicationFault),
    Restart,
    #[cfg(feature = "recovery-test")]
    Probe(u64),
}

struct Service {
    process: Process,
    control: Handle,
    generation: u64,
    previous: u64,
    previous_fault: Option<ApplicationFault>,
}

impl Service {
    fn start(
        pool: Handle,
        device: Handle,
        image: &Image,
        requests: Handle,
        slots: &mut Slots,
        cpu: u16,
        generation: u64,
        previous: u64,
        previous_fault: Option<ApplicationFault>,
    ) -> Result<Self, StatusCode> {
        let control = create(
            pool,
            slots,
            ObjectType::Port,
            Rights::READ | Rights::WRITE | Rights::DUP,
            2,
        )?;
        let process = Process::start(pool, image, slots, cpu, Some(control), |cspace, slots| {
            let completion = create(pool, slots, ObjectType::Port, Rights::READ, 0)?;
            let receive = move_to(completion, slots, cspace, 0)?;
            let device = grant(
                device,
                slots,
                cspace,
                1,
                Rights::READ | Rights::WRITE | Rights::MANAGE,
            )?;
            let report = grant(control, slots, cspace, 2, Rights::WRITE)?;
            let requests = grant(requests, slots, cspace, 3, Rights::WRITE)?;
            Ok([device, receive, report, requests, 0])
        })?;
        Ok(Self {
            process,
            control,
            generation,
            previous,
            previous_fault,
        })
    }

    fn monitor(
        &self,
        inventory: &Inventory,
        storage: &mut Storage<'_>,
        slots: &mut Slots,
    ) -> Result<Outcome, StatusCode> {
        loop {
            if let Some(exit) = self.process.exit()? {
                return Ok(Outcome::Exit(exit));
            }
            let deadline = now()?.saturating_add(EXIT_POLL_NS);
            match syscall::call_registers(PORT_RECV, self.control.raw(), [0, 0, 0, deadline]) {
                Ok([control::RESTART, 0, 0, PORT_MESSAGE]) => {
                    syscall::call(DEVICE_RESET, inventory.console, [0; 4])?;
                    return Ok(Outcome::Restart);
                }
                #[cfg(feature = "recovery-test")]
                Ok([control::PROBE, submitted, 0, PORT_MESSAGE]) => {
                    if syscall::call(DEVICE_RESET, inventory.console, [0; 4])
                        != Err(StatusCode::BUSY)
                    {
                        return Err(StatusCode::INTERNAL_FAILURE);
                    }
                    return Ok(Outcome::Probe(submitted));
                }
                Ok(fault) if fault[3] & REPLY_TOKEN_BIT != 0 && fault[3] != PORT_MESSAGE => {
                    let record = ApplicationFault::capture(self.process.thread(), fault);
                    // Consume the reply before teardown so it releases its Port reference.
                    syscall::call(FAULT_REPLY, Handle::from_raw(fault[3]), [LEAVE_STOPPED, 0, 0, 0])?;
                    return record.map(Outcome::Fault);
                }
                Ok([operation, value, 0, reply]) if reply != 0 && reply & PORT_MESSAGE == 0 => {
                    self.answer(
                        inventory,
                        storage,
                        slots,
                        operation,
                        value,
                        Handle::from_raw(reply),
                    )?;
                }
                Ok(_) => return Err(StatusCode::INVALID_ARGUMENT),
                Err(StatusCode::TIMED_OUT) => {}
                Err(status) => return Err(status),
            }
        }
    }

    fn answer(
        &self,
        inventory: &Inventory,
        storage: &mut Storage<'_>,
        slots: &mut Slots,
        operation: u64,
        value: u64,
        reply: Handle,
    ) -> Result<(), StatusCode> {
        if operation == evidence::ARM_FAULT {
            reply_to(PORT_REPLY, reply, [0; 3])?;
            storage.fault(slots);
            return Ok(());
        }
        let words = if operation == evidence::ECHO {
            [value, 0, 0]
        } else if operation == evidence::CONSOLE {
            [self.generation, self.previous, 0]
        } else if operation == evidence::CONSOLE_FAULT {
            match self.previous_fault {
                Some(fault) => fault.words(value)?,
                None => [0; 3],
            }
        } else if operation == evidence::DEVICES {
            inventory.summary()
        } else if operation == evidence::DEVICE {
            inventory
                .entry(value)
                .map_or([u64::MAX, 0, 0], |info| info.words())
        } else if let Some(words) = storage.snapshot(operation) {
            words
        } else {
            let slot = slots.take()?;
            let detached = handle(REPLY_DETACH, reply, [slot, 0, 0, 0]);
            let result = match detached {
                Ok(detached) => {
                    let status = storage
                        .action(operation, slots)
                        .err()
                        .unwrap_or(StatusCode::OK);
                    reply_to(REPLY_SEND, detached, [u64::from(status.raw()), 0, 0])
                }
                Err(StatusCode::CALL_CANCELLED) => reply_to(PORT_REPLY, reply, [0; 3]),
                Err(status) => Err(status),
            };
            slots.put(slot as u32)?;
            return result;
        };
        reply_to(PORT_REPLY, reply, words)
    }

    fn recover(
        self,
        device: Handle,
        slots: &mut Slots,
        outcome: Result<Outcome, StatusCode>,
    ) -> Result<(Outcome, Option<control::RecoveryTiming>), StatusCode> {
        self.process.stop()?;
        #[cfg(feature = "recovery-test")]
        let probe_start = if let Ok(Outcome::Probe(start)) = outcome {
            if syscall::call(DEVICE_RESET, device, [0; 4]) != Err(StatusCode::BUSY) {
                return Err(StatusCode::INTERNAL_FAILURE);
            }
            Some(start)
        } else {
            None
        };
        #[cfg(not(feature = "recovery-test"))]
        let probe_start = None;
        let timing = self.fence(device, probe_start)?;
        self.process.close(slots)?;
        close(self.control, slots)?;
        Ok((outcome?, timing))
    }

    fn fence(
        &self,
        device: Handle,
        probe_start: Option<u64>,
    ) -> Result<Option<control::RecoveryTiming>, StatusCode> {
        let deadline = now()?.saturating_add(RECOVERY_LIMIT_NS);
        let mut quarantine_ms = None;
        loop {
            match syscall::call(DEVICE_FENCE, device, [0; 4]) {
                Ok(_) => {
                    return match (probe_start, quarantine_ms) {
                        (Some(start), Some(quarantine_ms)) => Ok(Some(control::RecoveryTiming {
                            quarantine_ms,
                            fenced_ms: elapsed_ms(start)?,
                        })),
                        (None, _) => Ok(None),
                        (Some(_), None) => Err(StatusCode::INTERNAL_FAILURE),
                    };
                }
                Err(StatusCode::NOT_QUIESCENT) => {
                    match syscall::call(DEVICE_RESET, device, [0; 4]) {
                        Ok(_) | Err(StatusCode::BUSY) => {}
                        Err(StatusCode::NOT_QUIESCENT) => {
                            if let Some(start) = probe_start
                                && quarantine_ms.is_none()
                            {
                                quarantine_ms = Some(elapsed_ms(start)?);
                            }
                        }
                        Err(status) => return Err(status),
                    }
                }
                Err(status) => return Err(status),
            }
            let tick = now()?;
            if tick >= deadline {
                return Err(StatusCode::NOT_QUIESCENT);
            }
            match syscall::call(
                PORT_RECV,
                self.control,
                [0, 0, 0, tick.saturating_add(RECOVERY_POLL_NS)],
            ) {
                Err(StatusCode::TIMED_OUT) | Ok(_) => {}
                Err(status) => return Err(status),
            }
        }
    }
}

fn elapsed_ms(start: u64) -> Result<u32, StatusCode> {
    u32::try_from(now()?.saturating_sub(start).div_ceil(1_000_000))
        .map_err(|_| StatusCode::LIMIT_EXCEEDED)
}

fn exit_status(exit: ThreadExit) -> StatusCode {
    match exit {
        ThreadExit::Exited(code) => StatusCode::from_raw(code as u32),
        ThreadExit::Killed => StatusCode::ABORTED,
        ThreadExit::FaultTerminated => StatusCode::FAULT,
    }
}

fn create(
    pool: Handle,
    slots: &mut Slots,
    kind: ObjectType,
    rights: Rights,
    parameter: u64,
) -> Result<Handle, StatusCode> {
    handle(
        OBJ_CREATE,
        pool,
        [
            kind as u64,
            slots.take()?,
            u64::from(rights.bits()),
            parameter,
        ],
    )
}

fn grant(
    source: Handle,
    slots: &mut Slots,
    cspace: Handle,
    slot: u64,
    rights: Rights,
) -> Result<u64, StatusCode> {
    let temporary = handle(
        CAP_DUP,
        source,
        [slots.take()?, u64::from(rights.bits()), 0, 0],
    )?;
    move_to(temporary, slots, cspace, slot)
}

fn move_to(cap: Handle, slots: &mut Slots, cspace: Handle, slot: u64) -> Result<u64, StatusCode> {
    let [moved, ..] = syscall::call(CAP_MOVE, cap, [0, cspace.raw(), slot, 0])?;
    slots.put(cap.index())?;
    Ok(moved)
}

fn close(cap: Handle, slots: &mut Slots) -> Result<(), StatusCode> {
    syscall::call(OBJ_CLOSE, cap, [0; 4])?;
    slots.put(cap.index())
}

fn handle(selector: u64, cap: Handle, args: [u64; 4]) -> Result<Handle, StatusCode> {
    syscall::call(selector, cap, args).map(|[raw, ..]| Handle::from_raw(raw))
}

fn reply_to(selector: u64, reply: Handle, [a, b, c]: [u64; 3]) -> Result<(), StatusCode> {
    match syscall::call(selector, reply, [a, b, c, 0]) {
        Ok(_) | Err(StatusCode::CALL_CANCELLED | StatusCode::REPLY_CLOSED) => Ok(()),
        Err(status) => Err(status),
    }
}
