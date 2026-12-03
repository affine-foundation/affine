// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

mod listener;
mod recovery;
mod submit;

use super::super::{Authority, DeviceRef, Operation, Reply, Request, release};
use super::{
    CompletionBinding, DeviceClass, Quarantine, Stop, TransferResult, command::device_class, dma,
};
use crate::{
    hal::zarch::{
        cpu::{
            clock::{TimingFacilities, TodTicks},
            interrupt, inventory::CPUS,
            ipi,
        },
        css::{self, ChannelReports, Completion, Listener, ReportScope},
    },
    sync::KernelContext,
    sys::{logging::log, signal::SignalRef},
};
use affine_abi::{
    device::{DEVICE_COMPLETE, DMA_FROM_DEVICE},
    object::Rights,
    status::StatusCode,
};
use affine_messages::ids;
use core::sync::atomic::{AtomicU64, Ordering};

const NO_DEADLINE: u64 = u64::MAX;
// Revocation allows already accepted work to drain, bounded by the
// original CSS recovery interval regardless of the submitter's timeout.
const REVOCATION_DRAIN: TodTicks = TodTicks::from_ns_ceil(500_000_000).unwrap();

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

pub(in crate::sys::device) fn pending(context: &KernelContext<'_>) -> bool {
    context.cpu().logical_id == CPUS.bsp_id()
        && (interrupt::channel_report_pending()
            || css::ready_routes(context) != 0
            || REVOKED.load(Ordering::Acquire) != 0)
}

/// Owns the references charged to in-flight hardware requests. The IPL CPU
/// runs the engine and owns the interruption subclass.
pub(in crate::sys::device) struct Engine<'a, 'ipl> {
    owners: [Option<DeviceRef<'a, 'ipl>>; css::ROUTES],
    listeners: [Option<Listener>; css::ROUTES],
    deadlines: [u64; css::ROUTES],
    next: u64,
    reports: ChannelReports,
    reported_routes: u64,
}

impl<'a, 'ipl> Engine<'a, 'ipl> {
    pub fn new() -> Self {
        Self {
            owners: [const { None }; css::ROUTES],
            listeners: [const { None }; css::ROUTES],
            deadlines: [NO_DEADLINE; css::ROUTES],
            next: NO_DEADLINE,
            reports: ChannelReports::default(),
            reported_routes: 0,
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
        request: &Request<'_, 'a, 'ipl>,
        access: Authority<'_, 'a, 'ipl>,
    ) -> Reply {
        if context.cpu().logical_id != CPUS.bsp_id() {
            return Err(StatusCode::UNSUPPORTED);
        }
        interrupt::probe_channel_report(context);
        if interrupt::channel_report_pending() {
            return Err(StatusCode::BUSY);
        }
        let Authority {
            device,
            lineage: authority,
            scope,
        } = access;
        let extent = scope.css_extent();
        let hardware = device.get().css();
        let objects = &request.objects;
        let operation = request.operation;
        let cspace = objects.cspace_incarnation();

        match operation {
            Operation::Listen | Operation::Events if extent.is_some() => {
                Err(StatusCode::MISSING_RIGHT)
            }
            Operation::Listen => self.listen(context, access, cspace),
            Operation::Events => self.events(context, device, cspace),
            Operation::Reset if extent.is_some() => Err(StatusCode::MISSING_RIGHT),
            Operation::Reset => self.reset(context, device),
            Operation::Bind { port, badge } => {
                let (port, _, port_authority) = objects.port_authority(port, Rights::READ)?;
                objects.track_device(device)?;
                self.retire_closed_listener(context, timing, device)?;
                let previous = hardware.runtime.with(context, |state, _| {
                    if state.quarantine.is_some() {
                        return Err(StatusCode::NOT_QUIESCENT);
                    }
                    if state.active.is_some() || state.result.is_some() || state.listener.is_some()
                    {
                        return Err(StatusCode::BUSY);
                    }
                    Ok(state.signal.take())
                })?;
                if let Some(previous) = previous {
                    if previous.signal.check_binding(context).is_ok() {
                        hardware
                            .runtime
                            .with(context, |state, _| state.signal = Some(previous));
                        return Err(StatusCode::BUSY);
                    }
                    previous.signal.close(context);
                }
                let signal = SignalRef::allocate(context, &device.get().pool)?;
                if let Err(status) =
                    signal.bind(context, port, [authority, port_authority], badge, timing)
                {
                    signal.close(context);
                    return Err(status);
                }
                hardware.runtime.with(context, |state, _| {
                    state.signal = Some(CompletionBinding {
                        signal,
                        owner: cspace,
                    });
                });
                Ok([0; 3])
            }
            Operation::MapDma {
                region,
                offset,
                length,
                direction,
            } => {
                if direction != DMA_FROM_DEVICE {
                    return Err(StatusCode::UNSUPPORTED);
                }
                if extent.is_some()
                    && hardware.runtime.with(context, |state, _| {
                        state
                            .signal
                            .as_ref()
                            .is_none_or(|signal| signal.owner != cspace)
                    })
                {
                    return Err(StatusCode::MISSING_RIGHT);
                }
                let (region, region_authority) = objects.region_authority(region, Rights::WRITE)?;
                objects.track_device(device)?;
                let token = dma::Binding::map(
                    context,
                    device,
                    region,
                    [authority, region_authority],
                    cspace,
                    offset,
                    length,
                )?;
                Ok([token, 0, 0])
            }
            Operation::UnmapDma(token) => {
                let binding = hardware.runtime.with(context, |state, held| {
                    if state.quarantine.is_some() {
                        return Err(StatusCode::NOT_QUIESCENT);
                    }
                    let binding = state
                        .dma
                        .as_ref()
                        .filter(|binding| binding.matches(token, cspace))
                        .ok_or(StatusCode::INVALID_HANDLE)?;
                    if binding.in_use {
                        return Err(StatusCode::BUSY);
                    }
                    Ok(state.take_dma(hardware, held).unwrap())
                })?;
                binding.release(context);
                Ok([0; 3])
            }
            Operation::Submit {
                operation,
                address,
                length,
                timeout_ns,
            } => self.submit(
                context,
                timing,
                request,
                access,
                [operation, address, length],
                timeout_ns,
            ),
            Operation::Result {
                ticket,
                address,
                capacity,
            } => self.result(
                context,
                request,
                device,
                extent.is_some(),
                [ticket, address, capacity],
            ),
            Operation::Cancel(ticket) => hardware.runtime.with(context, |state, held| {
                if state.request_owner.is_none()
                    || ((extent.is_some() || state.listener.is_some())
                        && state.request_owner != Some(cspace))
                {
                    return Err(StatusCode::INVALID_HANDLE);
                }
                if state
                    .result
                    .as_ref()
                    .is_some_and(|(complete, _)| *complete == ticket)
                {
                    return Ok([0; 3]);
                }
                let transfer = state
                    .active
                    .as_ref()
                    .filter(|active| active.ticket() == ticket)
                    .ok_or(StatusCode::INVALID_HANDLE)?;
                transfer
                    .cancel(held)
                    .map_err(|error| report(hardware.info, error))?;
                Ok([0; 3])
            }),
            Operation::Fence => {
                let listener = hardware.runtime.with(context, |state, _| {
                    state.listener.as_ref().map(|listener| listener.slot)
                });
                if let Some(slot) = listener {
                    if extent.is_some() {
                        return Err(StatusCode::MISSING_RIGHT);
                    }
                    let active = hardware.runtime.with(context, |state, _| {
                        state.listener.as_mut().unwrap().stop();
                        state.cancel_request(Stop::Drain);
                        state.active.is_some()
                    });
                    if active {
                        request_revocation(context, slot);
                        return Err(StatusCode::NOT_QUIESCENT);
                    }
                    return self.stop_listening(context, device, slot);
                }
                let (signal, dma, result) = hardware.runtime.with(context, |state, held| {
                    if extent.is_some()
                        && (state
                            .signal
                            .as_ref()
                            .is_some_and(|signal| signal.owner != cspace)
                            || state.request_owner.is_some_and(|owner| owner != cspace)
                            || state
                                .dma
                                .as_ref()
                                .is_some_and(|binding| !binding.belongs_to(cspace)))
                    {
                        return Err(StatusCode::MISSING_RIGHT);
                    }
                    if state.quarantine.is_some() {
                        return Err(StatusCode::NOT_QUIESCENT);
                    }
                    if let Some(transfer) = &state.active {
                        if let Err(error) = transfer.cancel(held) {
                            report(hardware.info, error);
                        }
                        return Err(StatusCode::NOT_QUIESCENT);
                    }
                    state.request_owner = None;
                    state.class = DeviceClass::Unknown;
                    Ok((
                        state.signal.take(),
                        state.take_dma(hardware, held),
                        state.result.take(),
                    ))
                })?;
                if let Some((_, result)) = result {
                    result.release(context);
                }
                if let Some(dma) = dma {
                    dma.release(context);
                }
                if let Some(signal) = signal {
                    signal.signal.close(context);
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
        interrupt::probe_channel_report(context);
        if interrupt::channel_report_pending() {
            let count = self.reports.drain(|scope| match scope {
                ReportScope::AllRoutes => self.reported_routes = u64::MAX,
                ReportScope::Subchannel { set, number } => {
                    for (slot, device) in self.owners.iter().enumerate() {
                        if let Some(device) = device {
                            let info = device.get().css().info;
                            if info.set == set && info.subchannel == number {
                                self.reported_routes |= 1 << slot;
                            }
                        }
                    }
                }
            });
            if count != 0 {
                log!(AFNHLIO006I, count);
            }
            // Keep the same hardware owners through the entire drain. A
            // later report can change how an already queued IRB is handled.
            if interrupt::channel_report_pending() {
                return;
            }
        }
        let reported_routes = core::mem::take(&mut self.reported_routes);
        let mut ready = reported_routes | css::ready_routes(context) | REVOKED.swap(0, Ordering::AcqRel);
        if self.next <= now {
            for (slot, deadline) in self.deadlines.iter().enumerate() {
                if *deadline <= now {
                    ready |= 1u64 << slot;
                }
            }
        }
        while ready != 0 {
            let slot = ready.trailing_zeros() as usize;
            let reported = reported_routes & (1 << slot) != 0;
            ready &= ready - 1;
            let Some(device) = self.owners[slot].take() else {
                continue;
            };
            let hardware = device.get().css();
            let close_listener = if reported {
                self.listeners[slot].is_some()
                    && hardware.runtime.with(context, |state, _| {
                        state.listener.as_mut().unwrap().stop();
                        state.active.is_none()
                    })
            } else {
                self.service_listener(context, timing, &device, slot)
            };
            if close_listener {
                if self.finish_listener(context, &device, slot).is_err() {
                    self.owners[slot] = Some(device);
                } else {
                    release(device, context);
                }
                continue;
            }
            let Some((transfer, stop)) = hardware.runtime.with(context, |state, _| {
                state
                    .active
                    .take()
                    .map(|transfer| (transfer, state.stop))
            }) else {
                // A revocation notice may still name a quarantined route.
                self.owners[slot] = Some(device);
                continue;
            };
            let ticket = transfer.ticket();
            if stop == Some(Stop::Revoke) {
                let drain_deadline = now.saturating_add(REVOCATION_DRAIN.0);
                if drain_deadline < self.deadlines[slot] {
                    self.set_deadline(slot, drain_deadline);
                }
            }
            let expired = now >= self.deadlines[slot];
            if !reported && !transfer.ready(context)
                && (stop.is_some() || expired)
                && let Err(error) = transfer.cancel(context)
            {
                report(hardware.info, error);
            }
            if !reported && !transfer.ready(context) && !expired {
                let stop_changed = hardware.runtime.with(context, |state, _| {
                    state.active = Some(transfer);
                    state.stop != stop
                });
                self.owners[slot] = Some(device);
                if stop_changed {
                    request_revocation(context, slot);
                }
                continue;
            }
            let completion = if reported {
                Err((transfer, css::Error::ChannelReport))
            } else {
                transfer.finish(context)
            };
            let (result, quarantine, class) = match completion {
                Ok(Ok(Completion::SenseId { data, length })) => {
                    let class = device_class(&data, length);
                    let high = u64::from_be_bytes(data[..8].try_into().unwrap());
                    let low = u64::from_be_bytes(data[8..16].try_into().unwrap());
                    (
                        TransferResult::Words(Ok([u64::from(length), high, low])),
                        None,
                        Some(class),
                    )
                }
                Ok(Ok(Completion::Written(length) | Completion::Read(length))) => (
                    TransferResult::Words(Ok([u64::from(length), 0, 0])),
                    None,
                    None,
                ),
                Ok(Ok(Completion::Input(input))) => (TransferResult::Input(input), None, None),
                Ok(Ok(Completion::Cancelled)) => (
                    TransferResult::Words(Err(StatusCode::CANCELLED)),
                    None,
                    None,
                ),
                Ok(Err(error)) => (
                    TransferResult::Words(Err(report(hardware.info, error))),
                    None,
                    None,
                ),
                Err((transfer, error)) => {
                    log!(error.record(hardware.info));
                    (
                        TransferResult::Words(Err(StatusCode::UNKNOWN_OUTCOME)),
                        Some(transfer.quarantine(context)),
                        Some(DeviceClass::Unknown),
                    )
                }
            };
            self.set_deadline(slot, NO_DEADLINE);
            let mut result = Some(result);
            let (signal, authority, binding, pin_uncertain) =
                hardware.runtime.with(context, |state, held| {
                    if let Some(class) = class {
                        state.class = class;
                    }
                    state.stop = None;
                    let signal = state.request_owner.and_then(|_| {
                        state.result = Some((ticket, result.take().unwrap()));
                        state
                            .signal
                            .as_ref()
                            .and_then(|binding| binding.signal.try_clone().ok())
                    });
                    unsafe { state.authority.unregister_use(held, &hardware.live_use) };
                    let pin_uncertain = quarantine.is_some()
                        && state.dma.as_ref().is_some_and(|binding| binding.in_use);
                    let binding = state.finish_dma(hardware, held, pin_uncertain);
                    (
                        signal,
                        core::mem::take(&mut state.authority),
                        binding,
                        pin_uncertain,
                    )
                });
            let dma = binding.and_then(|binding| {
                if pin_uncertain {
                    Some(binding.into_buffer(context))
                } else {
                    binding.release(context);
                    None
                }
            });
            let quarantined = quarantine.is_some();
            if let Some(command) = quarantine {
                if self.listeners[slot].is_some() {
                    // The quarantined Transfer now owns the subchannel.
                    let _ = self.detach_listener(context, &device, slot);
                }
                hardware.runtime.with(context, |state, _| {
                    state.quarantine = Some(Quarantine::Transfer { command, dma });
                });
            }
            authority.release(context);
            if let Some(result) = result {
                result.release(context);
            }
            if let Some(signal) = signal {
                signal.raise_bound(context, DEVICE_COMPLETE, timing);
                signal.close(context);
            }
            if quarantined || self.listeners[slot].is_some() {
                if hardware.runtime.with(context, |state, _| {
                    state
                        .listener
                        .as_ref()
                        .is_some_and(|binding| binding.stopping)
                }) {
                    request_revocation(context, slot);
                }
                self.owners[slot] = Some(device);
            } else {
                release(device, context);
            }
        }
    }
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
