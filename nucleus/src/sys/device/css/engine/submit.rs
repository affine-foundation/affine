// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

use super::super::command::Submission;
use super::{Authority, Engine, Quarantine, Reply, Request, release, report, request_revocation};
use crate::{
    hal::zarch::{
        cpu::clock::{MONOTONIC_CLOCK, TimingFacilities, TodTicks},
        css::{STAGED_DATA_BYTES, StartError, Transfer},
    },
    mm::lineage::PublishedUse,
    sync::KernelContext,
};
use affine_uf::status::StatusCode;

impl<'a, 'ipl> Engine<'a, 'ipl> {
    pub(super) fn submit(
        &mut self,
        context: &mut KernelContext<'_>,
        timing: &TimingFacilities,
        request: &Request<'_, 'a, 'ipl>,
        access: Authority<'_, 'a, 'ipl>,
        descriptor: [u64; 3],
        timeout_ns: u64,
    ) -> Reply {
        let timeout = TodTicks::from_ns_ceil(timeout_ns)
            .filter(|ticks| ticks.0 != 0 && ticks.0 <= i64::MAX as u64)
            .ok_or(StatusCode::INVALID_ARGUMENT)?;
        let Authority {
            device,
            lineage: authority,
            scope,
        } = access;
        let extent = scope.css_extent();
        let hardware = device.get().css();
        let cspace = request.objects.cspace_incarnation();
        let (class, signal, signal_owner, listen_slot) =
            hardware.runtime.with(context, |state, _| {
                if state.quarantine.is_some() {
                    return Err(StatusCode::NOT_QUIESCENT);
                }
                if state.active.is_some() || state.transfer.result.is_some() {
                    return Err(StatusCode::BUSY);
                }
                let signal = state
                    .transfer.signal
                    .as_ref()
                    .ok_or(StatusCode::HANDLER_UNAVAILABLE)?;
                if (extent.is_some() || state.class.is_ctc()) && signal.owner != cspace {
                    return Err(StatusCode::MISSING_RIGHT);
                }
                let listen_slot = if let Some(listener) = &state.listener {
                    if listener.owner != cspace || listener.stopping {
                        return Err(StatusCode::MISSING_RIGHT);
                    }
                    Some(listener.slot)
                } else {
                    None
                };
                Ok((
                    state.class,
                    signal.signal.try_clone()?,
                    signal.owner,
                    listen_slot,
                ))
            })?;
        let bound = signal.check_binding(context);
        signal.close(context);
        bound?;
        let mut bytes = [0; STAGED_DATA_BYTES];
        let submission = Submission::decode(
            context,
            request.space,
            class,
            extent,
            listen_slot.is_some(),
            descriptor,
            &mut bytes,
        )?;
        // Start the timeout at submission, after checking the request.
        let now = MONOTONIC_CLOCK
            .elapsed_ticks(timing)
            .map_err(|_| StatusCode::INTERNAL_FAILURE)?;
        let deadline = now
            .0
            .checked_add(timeout.0)
            .filter(|ticks| *ticks <= i64::MAX as u64)
            .ok_or(StatusCode::INVALID_ARGUMENT)?;
        // A binding registered by this CSpace already tracks the Device.
        if signal_owner != cspace {
            request.objects.track_device(device)?;
        }
        let (retained, authority) = authority.retain_with(context, || device.try_clone())?;
        let mut authority = Some(authority);
        let published = hardware.runtime.with(context, |state, held| {
            let (command, uses_dma) = submission.command(state.dma.as_ref(), cspace)?;
            let lineage = authority.as_ref().unwrap();
            // The engine reference pins the Device through detach or rollback.
            unsafe {
                device.get().pool.allocator().register_authorized_uses(
                    held,
                    core::array::from_ref(&hardware.live_use),
                    core::array::from_ref(lineage),
                    PublishedUse::DeviceTransfer(device.published_address()),
                    || {
                        if uses_dma {
                            state.dma.as_ref().unwrap().check_live()?;
                        }
                        Ok(())
                    },
                )?;
            }
            if uses_dma {
                state.dma.as_mut().unwrap().activate();
            }
            state.authority = authority.take().unwrap();
            Ok::<_, StatusCode>(command)
        });
        let command = match published {
            Ok(command) => command,
            Err(status) => {
                authority.unwrap().release(context);
                release(retained, context);
                return Err(status);
            }
        };
        // The published Device keeps a DMA binding marked in use
        // through finish, or hands its pinned pages to quarantine.
        let start = if let Some(slot) = listen_slot {
            self.listeners[slot]
                .as_ref()
                .unwrap()
                .start(context, &device.get().pool, command)
                .map_err(StartError::from)
        } else {
            unsafe { Transfer::start(context, &device.get().pool, hardware.info, command) }
        };
        let transfer = match start {
            Ok(transfer) => transfer,
            Err(error) => {
                let (error, quarantine) = match error {
                    StartError::Failed(error) => (error, None),
                    StartError::UnverifiedConfiguration(error, configuration) => {
                        let slot = configuration.slot();
                        assert!(self.owners[slot].is_none(), "DUPLICATE CSS ROUTE");
                        (
                            error,
                            Some((slot, Quarantine::Configuration(configuration))),
                        )
                    }
                };
                let status = report(hardware.info, error);
                let slot = quarantine.as_ref().map(|(slot, _)| *slot);
                let (authority, binding) = hardware.runtime.with(context, |state, held| {
                    state.quarantine = quarantine.map(|(_, quarantine)| quarantine);
                    state.stop = None;
                    unsafe { state.authority.unregister_use(held, &hardware.live_use) };
                    // SSCH did not accept this channel program.
                    (
                        core::mem::take(&mut state.authority),
                        state.finish_dma(hardware, held, false),
                    )
                });
                if let Some(binding) = binding {
                    binding.release(context);
                }
                authority.release(context);
                if let Some(slot) = slot {
                    self.owners[slot] = Some(retained);
                } else {
                    release(retained, context);
                }
                return Err(status);
            }
        };
        let slot = transfer.slot();
        let ticket = transfer.ticket();
        assert_eq!(
            self.owners[slot].is_some(),
            listen_slot.is_some(),
            "UNEXPECTED CSS ROUTE OWNER"
        );
        let revoked = hardware.runtime.with(context, |state, _| {
            state.active = Some(transfer);
            // Quarantine can clear the class and remove the listener before
            // the submitter collects the terminal result.
            state.transfer.set_owner(cspace, class.is_ctc() || listen_slot.is_some());
            state.stop.is_some()
                || state
                    .listener
                    .as_ref()
                    .is_some_and(|listener| listener.stopping)
        });
        if revoked {
            request_revocation(context, slot);
        }
        if listen_slot.is_some() {
            release(retained, context);
        } else {
            self.owners[slot] = Some(retained);
        }
        self.set_deadline(slot, deadline);
        Ok([ticket, 0, 0])
    }
}
