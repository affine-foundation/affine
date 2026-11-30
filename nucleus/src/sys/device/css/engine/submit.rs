// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

use super::super::command::Submission;
use super::{
    Authority, Engine, Quarantine, Reply, Request, TIMEOUT, release, report, request_revocation,
};
use crate::{
    hal::zarch::{
        cpu::clock::{MONOTONIC_CLOCK, TimingFacilities},
        css::Transfer,
    },
    mm::lineage::PublishedUse,
    sync::KernelContext,
};
use affine_abi::{device::CONSOLE_WRITE_MAX, status::StatusCode};

impl<'a, 'ipl> Engine<'a, 'ipl> {
    pub(super) fn submit(
        &mut self,
        context: &mut KernelContext<'_>,
        timing: &TimingFacilities,
        request: &Request<'_, 'a, 'ipl>,
        access: Authority<'_, 'a, 'ipl>,
        descriptor: [u64; 3],
    ) -> Reply {
        let Authority {
            device,
            lineage: authority,
            scope,
        } = access;
        let extent = scope.css_extent();
        let hardware = device.get().css();
        let cspace = request.objects.cspace_incarnation();
        let (class, signal, signal_owner) = hardware.runtime.with(context, |state, _| {
            if state.quarantine.is_some() {
                return Err(StatusCode::NOT_QUIESCENT);
            }
            if state.active.is_some() || state.result.is_some() {
                return Err(StatusCode::BUSY);
            }
            let signal = state
                .signal
                .as_ref()
                .ok_or(StatusCode::HANDLER_UNAVAILABLE)?;
            if extent.is_some() && signal.owner != cspace {
                return Err(StatusCode::MISSING_RIGHT);
            }
            Ok((state.class, signal.signal.try_clone()?, signal.owner))
        })?;
        let bound = signal.check_binding(context);
        signal.close(context);
        bound?;
        let mut bytes = [0; CONSOLE_WRITE_MAX];
        let submission = Submission::decode(
            context,
            request.space,
            class,
            extent,
            descriptor,
            &mut bytes,
        )?;
        // Start the timeout at submission, after checking the request.
        let deadline = MONOTONIC_CLOCK
            .elapsed_ticks(timing)
            .map_err(|_| StatusCode::INTERNAL_FAILURE)?
            .0
            .saturating_add(TIMEOUT.0);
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
                lineage.register_use(
                    held,
                    &hardware.live_use,
                    PublishedUse::DeviceTransfer(device.published_address()),
                )?;
            }
            if uses_dma {
                state.dma.as_mut().unwrap().in_use = true;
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
        let start = unsafe { Transfer::start(context, &device.get().pool, hardware.info, command) };
        let transfer = match start {
            Ok(transfer) => transfer,
            Err(error) => {
                let status = report(hardware.info, error);
                let (authority, binding) = hardware.runtime.with(context, |state, held| {
                    if status == StatusCode::NOT_QUIESCENT {
                        state.quarantine = Some(Quarantine::Configuration);
                    }
                    state.revoked = false;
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
                release(retained, context);
                return Err(status);
            }
        };
        let slot = transfer.slot();
        let ticket = transfer.ticket();
        assert!(self.owners[slot].is_none(), "DUPLICATE CSS ROUTE");
        let revoked = hardware.runtime.with(context, |state, _| {
            state.active = Some(transfer);
            state.request_owner = Some(cspace);
            state.revoked
        });
        if revoked {
            request_revocation(context, slot);
        }
        self.owners[slot] = Some(retained);
        self.set_deadline(slot, deadline);
        Ok([ticket, 0, 0])
    }
}
