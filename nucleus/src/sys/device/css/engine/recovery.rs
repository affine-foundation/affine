// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

use super::{DeviceRef, Engine, Quarantine, Reply, report};
use crate::{hal::zarch::css::ResetError, sync::KernelContext};
use affine_uf::status::StatusCode;

impl<'a, 'ipl> Engine<'a, 'ipl> {
    pub(super) fn reset(
        &mut self,
        context: &mut KernelContext<'_>,
        device: &DeviceRef<'a, 'ipl>,
    ) -> Reply {
        let hardware = device.get().css();
        let quarantine = hardware.runtime.with(context, |state, _| {
            if state.active.is_some() {
                return Err(StatusCode::BUSY);
            }
            Ok(state.quarantine.take())
        })?;
        let Some(quarantine) = quarantine else {
            return Ok([0; 3]);
        };
        let (slot, result) = match quarantine {
            Quarantine::Configuration(configuration) => {
                let slot = configuration.slot();
                let result = configuration.reset(context).map(|()| None).map_err(
                    |(configuration, error)| (Quarantine::Configuration(configuration), error),
                );
                (slot, result)
            }
            Quarantine::Transfer { command, dma } => {
                let slot = command.slot();
                let result = match command.reset(context) {
                    Ok(()) => Ok(dma),
                    Err((command, error)) => Err((Quarantine::Transfer { command, dma }, error)),
                };
                (slot, result)
            }
        };
        let dma = match result {
            Ok(dma) => dma,
            Err((quarantine, error)) => {
                hardware.runtime.with(context, |state, _| {
                    state.quarantine = Some(quarantine);
                });
                if let ResetError::Hardware(error) = error {
                    report(hardware.info, error);
                }
                return Err(StatusCode::NOT_QUIESCENT);
            }
        };

        let (signal, idle_dma, result) = hardware.runtime.with(context, |state, held| {
            state.transfer.clear_owner();
            state.class = super::DeviceClass::Unknown;
            (
                state.transfer.signal.take(),
                state.take_dma(hardware, held),
                state.transfer.result.take(),
            )
        });
        if let Some((_, result)) = result {
            result.release(context);
        }
        if let Some(dma) = dma {
            unsafe { dma.release(context) };
        }
        if let Some(binding) = idle_dma {
            binding.release(context);
        }
        if let Some(signal) = signal {
            signal.signal.close(context);
        }
        let owner = self.owners[slot].take().unwrap();
        assert!(owner.ptr_eq(device), "CSS RECOVERY OWNER CHANGED");
        super::release(owner, context);
        Ok([0; 3])
    }
}
