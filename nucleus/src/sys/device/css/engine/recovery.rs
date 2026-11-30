// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

use super::{DeviceRef, Engine, Quarantine, Reply, report};
use crate::{hal::zarch::css::ResetError, sync::KernelContext};
use affine_abi::status::StatusCode;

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
            if matches!(state.quarantine, Some(Quarantine::Configuration)) {
                return Err(StatusCode::NOT_QUIESCENT);
            }
            Ok(state.quarantine.take())
        })?;
        let Some(Quarantine::Transfer { command, dma }) = quarantine else {
            return Ok([0; 3]);
        };
        let slot = command.slot();
        if let Err((command, error)) = command.reset(context) {
            hardware.runtime.with(context, |state, _| {
                state.quarantine = Some(Quarantine::Transfer { command, dma });
            });
            if let ResetError::Hardware(error) = error {
                report(hardware.info, error);
            }
            return Err(StatusCode::NOT_QUIESCENT);
        }

        let (signal, idle_dma) = hardware.runtime.with(context, |state, held| {
            state.result = None;
            state.request_owner = None;
            (state.signal.take(), state.take_dma(hardware, held))
        });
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
