// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

use super::{Active, DeviceRef, Operation, Reply, release};
use crate::{
    hal::zarch::{
        cpu::{
            clock::{TimingFacilities, TodTicks},
            inventory::CPUS,
            ipi,
        },
        css::{self, Command, Completion, Transfer},
    },
    mm::{dat::AddressSpace, lineage::PublishedUse},
    sync::KernelContext,
    sys::{logging::log, objects::ObjectAccess, signal::SignalRef},
};
use affine_abi::{
    address::VirtAddr,
    device::{CONSOLE_WRITE_MAX, CSS_CONSOLE_WRITE, CSS_SENSE_ID, DEVICE_COMPLETE},
    object::{Handle, Rights},
    status::StatusCode,
};
use core::sync::atomic::{AtomicU64, Ordering};

const NO_DEADLINE: u64 = u64::MAX;
const TIMEOUT: TodTicks = TodTicks::from_ns_ceil(500_000_000).unwrap();

static REVOKED: AtomicU64 = AtomicU64::new(0);

pub(super) fn request_revocation(context: &KernelContext<'_>, slot: usize) {
    let mask = 1 << slot;
    if REVOKED.fetch_or(mask, Ordering::Release) & mask == 0
        && context.cpu().logical_id != CPUS.bsp_id()
        && let Some(cpu) = CPUS.online(CPUS.bsp_id())
    {
        let _ = ipi::signal(cpu);
    }
}

pub(in crate::sys) fn pending(context: &KernelContext<'_>) -> bool {
    context.cpu().logical_id == CPUS.bsp_id()
        && (css::ready_routes(context) != 0 || REVOKED.load(Ordering::Acquire) != 0)
}

/// Owns the references charged to in-flight hardware requests. The IPL CPU
/// runs the engine and owns the interruption subclass.
pub(in crate::sys) struct Engine<'a, 'ipl> {
    active: [Option<DeviceRef<'a, 'ipl>>; css::ROUTES],
    deadlines: [u64; css::ROUTES],
    next: u64,
}

pub(in crate::sys) struct Request<'scope, 'a, 'ipl> {
    pub objects: ObjectAccess<'scope, 'a, 'ipl>,
    pub space: &'scope AddressSpace<'a, 'ipl>,
    pub handle: Handle,
    pub operation: Operation,
}

impl<'a, 'ipl> Engine<'a, 'ipl> {
    pub fn new() -> Self {
        Self {
            active: [const { None }; css::ROUTES],
            deadlines: [NO_DEADLINE; css::ROUTES],
            next: NO_DEADLINE,
        }
    }

    pub fn deadline(&self) -> Option<u64> {
        (self.next != NO_DEADLINE).then_some(self.next)
    }

    fn set_deadline(&mut self, slot: usize, deadline: u64) {
        let previous = self.deadlines[slot];
        self.deadlines[slot] = deadline;
        if deadline < self.next {
            self.next = deadline;
        } else if previous == self.next {
            self.next = self.deadlines.iter().copied().min().unwrap();
        }
    }

    pub fn request(
        &mut self,
        context: &mut KernelContext<'_>,
        timing: &TimingFacilities,
        now: u64,
        request: Request<'_, 'a, 'ipl>,
    ) -> Reply {
        if context.cpu().logical_id != CPUS.bsp_id() {
            return Err(StatusCode::UNSUPPORTED);
        }
        let Request {
            objects,
            space,
            handle,
            operation,
        } = request;
        let rights = match operation {
            Operation::Bind { .. } | Operation::Fence => Rights::MANAGE,
            Operation::Submit { .. } | Operation::Cancel(_) => Rights::WRITE,
            Operation::Result(_) => Rights::READ,
        };
        let (device, authority) = objects.device_authority(handle, rights)?;
        let hardware = device.get();

        match operation {
            Operation::Bind { port, badge } => {
                let (port, _, port_authority) = objects.port_authority(port, Rights::READ)?;
                let previous = hardware.runtime.with(context, |state, _| {
                    if state.quarantined {
                        return Err(StatusCode::NOT_QUIESCENT);
                    }
                    if state.active.is_some() || state.result.is_some() {
                        return Err(StatusCode::BUSY);
                    }
                    Ok(state.signal.take())
                })?;
                if let Some(previous) = previous {
                    if previous.check_binding(context).is_ok() {
                        hardware
                            .runtime
                            .with(context, |state, _| state.signal = Some(previous));
                        return Err(StatusCode::BUSY);
                    }
                    previous.close(context);
                }
                let signal = SignalRef::allocate(context, &hardware.pool)?;
                if let Err(status) =
                    signal.bind(context, port, [authority, port_authority], badge, timing)
                {
                    signal.close(context);
                    return Err(status);
                }
                hardware
                    .runtime
                    .with(context, |state, _| state.signal = Some(signal));
                Ok([0; 3])
            }
            Operation::Submit {
                operation,
                address,
                length,
            } => {
                let (console, signal) = hardware.runtime.with(context, |state, _| {
                    if state.quarantined {
                        return Err(StatusCode::NOT_QUIESCENT);
                    }
                    if state.active.is_some() || state.result.is_some() {
                        return Err(StatusCode::BUSY);
                    }
                    let signal = state
                        .signal
                        .as_ref()
                        .ok_or(StatusCode::HANDLER_UNAVAILABLE)?;
                    Ok((state.console, signal.try_clone()?))
                })?;
                let bound = signal.check_binding(context);
                signal.close(context);
                bound?;
                let mut bytes = [0; CONSOLE_WRITE_MAX];
                let command = match operation {
                    CSS_SENSE_ID if address == 0 && length == 0 => Command::SenseId,
                    CSS_CONSOLE_WRITE if !console => return Err(StatusCode::UNSUPPORTED),
                    CSS_CONSOLE_WRITE if (1..=CONSOLE_WRITE_MAX as u64).contains(&length) => {
                        let bytes = &mut bytes[..length as usize];
                        space
                            .copy_from_user(context, bytes, VirtAddr::new(address))
                            .map_err(|_| StatusCode::FAULT)?;
                        Command::ConsoleWrite(bytes)
                    }
                    _ => return Err(StatusCode::INVALID_ARGUMENT),
                };
                let (retained, authority) =
                    authority.retain_with(context, || device.try_clone())?;
                let mut authority = Some(authority);
                let published = hardware.runtime.with(context, |state, held| {
                    let lineage = authority.as_ref().unwrap();
                    // The engine reference pins the Device through detach or rollback.
                    unsafe {
                        lineage.register_use(
                            held,
                            &hardware.live_use,
                            PublishedUse::DeviceTransfer(device.published_address()),
                        )?;
                    }
                    state.authority = authority.take().unwrap();
                    Ok::<_, StatusCode>(())
                });
                if let Err(status) = published {
                    authority.unwrap().release(context);
                    release(retained, context);
                    return Err(status);
                }
                let transfer = match Transfer::start(context, &hardware.pool, hardware.css, command)
                {
                    Ok(transfer) => transfer,
                    Err(error) => {
                        let status = report(hardware.css, error);
                        let authority = hardware.runtime.with(context, |state, held| {
                            state.quarantined = status == StatusCode::NOT_QUIESCENT;
                            state.revoked = false;
                            unsafe { state.authority.unregister_use(held, &hardware.live_use) };
                            core::mem::take(&mut state.authority)
                        });
                        authority.release(context);
                        release(retained, context);
                        return Err(status);
                    }
                };
                let slot = transfer.slot();
                let ticket = transfer.ticket();
                assert!(self.active[slot].is_none(), "DUPLICATE CSS ROUTE");
                let revoked = hardware.runtime.with(context, |state, _| {
                    state.active = Some(Active {
                        transfer,
                        clearing: false,
                    });
                    state.revoked
                });
                if revoked {
                    request_revocation(context, slot);
                }
                self.active[slot] = Some(retained);
                self.set_deadline(slot, now.saturating_add(TIMEOUT.0));
                Ok([ticket, 0, 0])
            }
            Operation::Result(ticket) => {
                let (result, signal) = hardware.runtime.with(context, |state, _| {
                    if state.result.is_some_and(|(complete, _)| complete == ticket) {
                        return Ok((state.result.take().unwrap().1, state.signal.take()));
                    }
                    if state
                        .active
                        .as_ref()
                        .is_some_and(|active| active.transfer.ticket() == ticket)
                    {
                        return Err(StatusCode::WOULD_BLOCK);
                    }
                    Err(StatusCode::INVALID_HANDLE)
                })?;
                if let Some(signal) = signal {
                    signal.clear(context, DEVICE_COMPLETE);
                    hardware
                        .runtime
                        .with(context, |state, _| state.signal = Some(signal));
                }
                result
            }
            Operation::Cancel(ticket) => {
                let slot = hardware.runtime.with(context, |state, held| {
                    if state.result.is_some_and(|(complete, _)| complete == ticket) {
                        return Ok(None);
                    }
                    let active = state
                        .active
                        .as_mut()
                        .filter(|active| active.transfer.ticket() == ticket)
                        .ok_or(StatusCode::INVALID_HANDLE)?;
                    request_clear(active, held, false).map_err(|error| report(hardware.css, error))
                })?;
                if let Some(slot) = slot {
                    self.set_deadline(slot, now.saturating_add(TIMEOUT.0));
                }
                Ok([0; 3])
            }
            Operation::Fence => {
                let (signal, slot) = hardware.runtime.with(context, |state, held| {
                    if state.quarantined {
                        return Err(StatusCode::NOT_QUIESCENT);
                    }
                    if let Some(active) = &mut state.active {
                        let slot = request_clear(active, held, false).map_err(|error| {
                            report(hardware.css, error);
                            StatusCode::NOT_QUIESCENT
                        })?;
                        return Ok((None, slot));
                    }
                    state.result = None;
                    state.console = false;
                    Ok((state.signal.take(), None))
                })?;
                if let Some(slot) = slot {
                    self.set_deadline(slot, now.saturating_add(TIMEOUT.0));
                }
                if hardware
                    .runtime
                    .with(context, |state, _| state.active.is_some())
                {
                    return Err(StatusCode::NOT_QUIESCENT);
                }
                if let Some(signal) = signal {
                    signal.close(context);
                }
                Ok([0; 3])
            }
        }
    }

    pub fn service(
        &mut self,
        context: &mut KernelContext<'_>,
        timing: &TimingFacilities,
        now: u64,
    ) {
        if context.cpu().logical_id != CPUS.bsp_id() {
            return;
        }
        let mut ready = css::ready_routes(context) | REVOKED.swap(0, Ordering::AcqRel);
        if self.next <= now {
            for (slot, deadline) in self.deadlines.iter().enumerate() {
                if *deadline <= now {
                    ready |= 1u64 << slot;
                }
            }
        }
        while ready != 0 {
            let slot = ready.trailing_zeros() as usize;
            ready &= ready - 1;
            let Some(device) = self.active[slot].take() else {
                continue;
            };
            let hardware = device.get();
            let (mut active, revoked) = hardware.runtime.with(context, |state, _| {
                (state.active.take().unwrap(), state.revoked)
            });
            let ticket = active.transfer.ticket();
            let expired = now >= self.deadlines[slot];
            if !active.transfer.ready(context) {
                let clear = if !active.clearing && (revoked || expired) {
                    request_clear(&mut active, context, expired)
                } else {
                    Ok(None)
                };
                match clear {
                    Ok(Some(_)) => self.set_deadline(slot, now.saturating_add(TIMEOUT.0)),
                    Err(error) => {
                        report(hardware.css, error);
                    }
                    _ => {}
                }
                if !active.transfer.ready(context) && self.deadlines[slot] > now {
                    let newly_revoked = hardware.runtime.with(context, |state, _| {
                        state.active = Some(active);
                        state.revoked && !revoked
                    });
                    self.active[slot] = Some(device);
                    if newly_revoked {
                        request_revocation(context, slot);
                    }
                    continue;
                }
            }
            let (result, quarantined, console) = match active.transfer.finish(context) {
                Ok(Ok(Completion::SenseId { data, length })) => {
                    let is_console = length >= 7
                        && data[0] == 0xFF
                        && matches!(u16::from_be_bytes([data[1], data[2]]), 0x1052 | 0x3215)
                        && matches!(u16::from_be_bytes([data[4], data[5]]), 0x1052 | 0x3215);
                    let high = u64::from_be_bytes(data[..8].try_into().unwrap());
                    let low = u64::from_be_bytes(data[8..16].try_into().unwrap());
                    (Ok([u64::from(length), high, low]), false, Some(is_console))
                }
                Ok(Ok(Completion::Written(length))) => (Ok([u64::from(length), 0, 0]), false, None),
                Ok(Ok(Completion::Cancelled)) => (Err(StatusCode::CANCELLED), false, None),
                Ok(Ok(Completion::Cleared)) => (Err(StatusCode::ABORTED), false, None),
                Ok(Err(error)) => (Err(report(hardware.css, error)), false, None),
                Err((transfer, error)) => {
                    log!(error.record(hardware.css));
                    transfer.quarantine(context);
                    (Err(StatusCode::UNKNOWN_OUTCOME), true, Some(false))
                }
            };
            self.set_deadline(slot, NO_DEADLINE);
            let (signal, authority) = hardware.runtime.with(context, |state, held| {
                if let Some(console) = console {
                    state.console = console;
                }
                state.quarantined = quarantined;
                state.revoked = false;
                state.result = Some((ticket, result));
                unsafe { state.authority.unregister_use(held, &hardware.live_use) };
                (state.signal.take(), core::mem::take(&mut state.authority))
            });
            authority.release(context);
            if let Some(signal) = signal {
                signal.raise_bound(context, DEVICE_COMPLETE, timing);
                hardware
                    .runtime
                    .with(context, |state, _| state.signal = Some(signal));
            }
            release(device, context);
        }
    }
}

fn request_clear<'a, 'ipl, const RANK: u8>(
    active: &mut Active<'a, 'ipl>,
    context: &KernelContext<'_, RANK>,
    deadline_expired: bool,
) -> Result<Option<usize>, css::Error> {
    if active.clearing || active.transfer.ready(context) {
        return Ok(None);
    }
    active.clearing = active.transfer.cancel(context, deadline_expired)?;
    Ok(active.clearing.then(|| active.transfer.slot()))
}

fn report(info: affine_abi::device::CssDeviceInfo, error: css::Error) -> StatusCode {
    match error {
        css::Error::Pool(error) => return error.into(),
        css::Error::Busy => return StatusCode::BUSY,
        css::Error::InvalidCommand => return StatusCode::INVALID_ARGUMENT,
        _ => log!(error.record(info)),
    }
    match error {
        css::Error::Readback | css::Error::Rollback(_) => StatusCode::NOT_QUIESCENT,
        _ => StatusCode::DEVICE_ERROR,
    }
}
