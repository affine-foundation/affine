// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

use super::{
    Authority, DeviceRef, Engine, Quarantine, Reply, Request, TimingFacilities, release, report,
    request_revocation,
};
use crate::{
    hal::zarch::css::{Listener, StartError},
    mm::lineage::PublishedUse,
    sync::KernelContext,
    sys::device::css::{DeviceClass, ListenBinding, TransferResult},
};
use affine_abi::{
    address::VirtAddr,
    device::{DEVICE_ATTENTION, DEVICE_COMPLETE},
    status::StatusCode,
};
use core::num::NonZeroU64;

impl<'a, 'ipl> Engine<'a, 'ipl> {
    pub(super) fn listen(
        &mut self,
        context: &mut KernelContext<'_>,
        access: Authority<'_, 'a, 'ipl>,
        cspace: NonZeroU64,
    ) -> Reply {
        let device = access.device;
        let hardware = device.get().css();
        let signal = hardware.runtime.with(context, |state, _| {
            if state.quarantine.is_some() {
                return Err(StatusCode::NOT_QUIESCENT);
            }
            if state.listener.is_some() || state.active.is_some() || state.result.is_some() {
                return Err(StatusCode::BUSY);
            }
            if state.class != DeviceClass::Terminal3270 {
                return Err(StatusCode::UNSUPPORTED);
            }
            let binding = state
                .signal
                .as_ref()
                .ok_or(StatusCode::HANDLER_UNAVAILABLE)?;
            if binding.owner != cspace {
                return Err(StatusCode::MISSING_RIGHT);
            }
            Ok(binding.signal.try_clone()?)
        })?;
        if let Err(status) = signal.check_binding(context) {
            signal.close(context);
            return Err(status);
        }
        let (retained, authority) = match access.lineage.retain_with(context, || device.try_clone())
        {
            Ok(retained) => retained,
            Err(status) => {
                signal.close(context);
                return Err(status.into());
            }
        };
        let listener = match Listener::open(context, hardware.info) {
            Ok(listener) => listener,
            Err(error) => {
                signal.close(context);
                authority.release(context);
                let error = match error {
                    StartError::Failed(error) => {
                        release(retained, context);
                        error
                    }
                    StartError::UnverifiedConfiguration(error, configuration) => {
                        let slot = configuration.slot();
                        assert!(self.owners[slot].is_none(), "DUPLICATE CSS ROUTE");
                        self.owners[slot] = Some(retained);
                        hardware.runtime.with(context, |state, _| {
                            state.quarantine = Some(Quarantine::Configuration(configuration));
                        });
                        error
                    }
                };
                return Err(report(hardware.info, error));
            }
        };
        let slot = listener.slot();
        assert!(self.owners[slot].is_none(), "DUPLICATE CSS ROUTE");
        let mut authority = Some(authority);
        let published = hardware.runtime.with(context, |state, held| {
            if state
                .signal
                .as_ref()
                .is_none_or(|binding| binding.owner != cspace)
            {
                return Err(StatusCode::HANDLER_UNAVAILABLE);
            }
            unsafe {
                authority.as_ref().unwrap().register_use(
                    held,
                    &hardware.listen_use,
                    PublishedUse::DeviceTransfer(device.published_address()),
                )?;
            }
            state.listener = Some(ListenBinding {
                owner: cspace,
                authority: authority.take().unwrap(),
                slot,
                stopping: false,
                events: 0,
            });
            Ok(())
        });
        self.owners[slot] = Some(retained);
        self.listeners[slot] = Some(listener);
        if let Err(status) = published {
            signal.close(context);
            authority.unwrap().release(context);
            self.stop_listening(context, device, slot)?;
            return Err(status);
        }
        // A Port lineage can disappear while the subchannel is idle. Wake
        // the BSP so it can recheck the binding and retire the hardware route.
        let armed = signal.notify_on_detach(context, request_revocation, slot);
        signal.close(context);
        if let Err(status) = armed {
            self.stop_listening(context, device, slot)?;
            return Err(status);
        }
        Ok([0; 3])
    }

    pub(super) fn events(
        &self,
        context: &mut KernelContext<'_>,
        device: &DeviceRef<'a, 'ipl>,
        cspace: NonZeroU64,
    ) -> Reply {
        let hardware = device.get().css();
        let (signal, events) = hardware.runtime.with(context, |state, _| {
            let listener = state.listener.as_mut().ok_or(StatusCode::INVALID_HANDLE)?;
            if listener.owner != cspace || listener.stopping {
                return Err(StatusCode::MISSING_RIGHT);
            }
            let binding = state
                .signal
                .as_ref()
                .ok_or(StatusCode::HANDLER_UNAVAILABLE)?;
            Ok((
                binding.signal.try_clone()?,
                core::mem::take(&mut listener.events),
            ))
        })?;
        let bound = signal.check_binding(context);
        signal.clear(context, DEVICE_ATTENTION);
        signal.close(context);
        bound?;
        Ok([u64::from(events), 0, 0])
    }

    pub(super) fn service_listener(
        &self,
        context: &mut KernelContext<'_>,
        timing: &TimingFacilities,
        device: &DeviceRef<'a, 'ipl>,
        slot: usize,
    ) -> bool {
        let Some(listener) = &self.listeners[slot] else {
            return false;
        };
        let events = listener.attention(context);
        let hardware = device.get().css();
        let signal = hardware.runtime.with(context, |state, _| {
            let listener = state.listener.as_mut().unwrap();
            listener.events |= events;
            state
                .signal
                .as_ref()
                .filter(|binding| !listener.stopping && binding.owner == listener.owner)
                .and_then(|binding| binding.signal.try_clone().ok())
        });
        if let Some(signal) = signal {
            let bound = signal.check_binding(context).is_ok();
            if bound && events != 0 {
                signal.raise_bound(context, DEVICE_ATTENTION, timing);
            }
            signal.close(context);
            if bound {
                return false;
            }
        }
        hardware.runtime.with(context, |state, _| {
            state.listener.as_mut().unwrap().stop();
            state.cancel_request(super::Stop::Drain);
            state.active.is_none()
        })
    }

    pub(super) fn retire_closed_listener(
        &mut self,
        context: &mut KernelContext<'_>,
        timing: &TimingFacilities,
        device: &DeviceRef<'a, 'ipl>,
    ) -> Result<(), StatusCode> {
        let hardware = device.get().css();
        let listener = hardware.runtime.with(context, |state, _| {
            state.listener.as_ref().map(|listener| listener.slot)
        });
        if let Some(slot) = listener {
            if self.service_listener(context, timing, device, slot) {
                self.stop_listening(context, device, slot)?;
            } else if hardware
                .runtime
                .with(context, |state, _| state.stop.is_some())
            {
                request_revocation(context, slot);
            }
        }
        Ok(())
    }

    pub(super) fn detach_listener(
        &mut self,
        context: &mut KernelContext<'_>,
        device: &DeviceRef<'a, 'ipl>,
        slot: usize,
    ) -> Listener {
        let hardware = device.get().css();
        let authority = hardware.runtime.with(context, |state, held| {
            let listener = state.listener.take()?;
            unsafe {
                listener
                    .authority
                    .unregister_use(held, &hardware.listen_use)
            };
            Some(listener.authority)
        });
        if let Some(authority) = authority {
            authority.release(context);
        }
        self.listeners[slot].take().unwrap()
    }

    pub(super) fn stop_listening(
        &mut self,
        context: &mut KernelContext<'_>,
        device: &DeviceRef<'a, 'ipl>,
        slot: usize,
    ) -> Reply {
        self.finish_listener(context, device, slot)?;
        release(self.owners[slot].take().unwrap(), context);
        Ok([0; 3])
    }

    pub(super) fn finish_listener(
        &mut self,
        context: &mut KernelContext<'_>,
        device: &DeviceRef<'a, 'ipl>,
        slot: usize,
    ) -> Result<(), StatusCode> {
        let listener = self.detach_listener(context, device, slot);
        let hardware = device.get().css();
        let (signal, result) = hardware.runtime.with(context, |state, _| {
            state.class = DeviceClass::Unknown;
            state.request_owner = None;
            state.stop = None;
            (state.signal.take(), state.result.take())
        });
        if let Some((_, TransferResult::Input(input))) = result {
            input.release(context);
        }
        if let Some(signal) = signal {
            signal.signal.close(context);
        }
        if let Err((configuration, error)) = listener.close(context) {
            hardware.runtime.with(context, |state, _| {
                state.quarantine = Some(Quarantine::Configuration(configuration));
            });
            report(hardware.info, error);
            return Err(StatusCode::NOT_QUIESCENT);
        }
        Ok(())
    }

    pub(super) fn result(
        &self,
        context: &mut KernelContext<'_>,
        request: &Request<'_, 'a, 'ipl>,
        device: &DeviceRef<'a, 'ipl>,
        scoped: bool,
        [ticket, address, capacity]: [u64; 3],
    ) -> Reply {
        let hardware = device.get().css();
        let cspace = request.objects.cspace_incarnation();
        let result = hardware.runtime.with(context, |state, _| {
            if state.request_owner.is_none()
                || ((scoped || state.listener.is_some()) && state.request_owner != Some(cspace))
            {
                return Err(StatusCode::INVALID_HANDLE);
            }
            if let Some((complete, result)) = &state.result
                && *complete == ticket
            {
                match result {
                    TransferResult::Input(input) => {
                        if address == 0 {
                            return Err(StatusCode::INVALID_ARGUMENT);
                        }
                        if capacity < input.bytes().len() as u64 {
                            return Err(StatusCode::BUFFER_TOO_SMALL);
                        }
                    }
                    TransferResult::Words(Ok(_)) if address != 0 || capacity != 0 => {
                        return Err(StatusCode::INVALID_ARGUMENT);
                    }
                    TransferResult::Words(_) => {}
                }
                return Ok(state.result.take().unwrap().1);
            }
            if state
                .active
                .as_ref()
                .is_some_and(|active| active.ticket() == ticket)
            {
                return Err(StatusCode::WOULD_BLOCK);
            }
            Err(StatusCode::INVALID_HANDLE)
        })?;
        let reply = match result {
            TransferResult::Words(reply) => reply,
            TransferResult::Input(input) => {
                let bytes = input.bytes();
                let length = bytes.len() as u64;
                if request
                    .space
                    .copy_to_user(context, VirtAddr::new(address), bytes)
                    .is_err()
                {
                    let mut result = Some(TransferResult::Input(input));
                    hardware.runtime.with(context, |state, _| {
                        if state.request_owner == Some(cspace) {
                            state.result = Some((ticket, result.take().unwrap()));
                        }
                    });
                    if let Some(result) = result {
                        result.release(context);
                    }
                    return Err(StatusCode::FAULT);
                }
                input.release(context);
                Ok([length, 0, 0])
            }
        };
        let signal = hardware.runtime.with(context, |state, _| {
            state.request_owner = None;
            state
                .signal
                .as_ref()
                .and_then(|signal| signal.signal.try_clone().ok())
        });
        if let Some(signal) = signal {
            signal.clear(context, DEVICE_COMPLETE);
            signal.close(context);
        }
        reply
    }
}
