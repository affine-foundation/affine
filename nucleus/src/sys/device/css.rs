// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

//! Mediated command-mode channel I/O.

mod command;
mod dma;
mod engine;

use super::{DeviceRef, Reply, Scope};
use crate::{
    hal::zarch::css::{DmaBuffer, Input, Quarantined, QuarantinedConfiguration, Transfer},
    mm::lineage::{Lineage, LiveUse},
    sync::{KernelContext, QSpinLock},
    sys::signal::SignalRef,
};
use affine_abi::device::{CssDeviceInfo, EckdExtent};
use command::DeviceClass;
use core::num::NonZeroU64;

pub(super) use dma::revoke as revoke_dma;
pub(super) use engine::{Engine, pending};

impl Scope {
    fn css_extent(self) -> Option<EckdExtent> {
        match self {
            Self::Whole => None,
            Self::CssExtent(extent) => Some(extent),
        }
    }
}

pub(super) struct Device<'a, 'ipl> {
    pub(super) info: CssDeviceInfo,
    live_use: LiveUse,
    listen_use: LiveUse,
    dma_uses: [LiveUse; 2],
    runtime: QSpinLock<Runtime<'a, 'ipl>, 1>,
}

impl Device<'_, '_> {
    pub(super) fn new(info: CssDeviceInfo) -> Self {
        Self {
            info,
            live_use: LiveUse::new(),
            listen_use: LiveUse::new(),
            dma_uses: [const { LiveUse::new() }; 2],
            runtime: QSpinLock::new(Runtime::default()),
        }
    }

    pub(super) fn unpublish(&self, context: &mut KernelContext<'_>) {
        let binding = self.runtime.with(context, |state, held| {
            assert!(
                state.active.is_none(),
                "ACTIVE CSS TRANSFER WITHOUT AN ENGINE REFERENCE"
            );
            assert!(
                state.quarantine.is_none() && state.listener.is_none(),
                "QUARANTINED CSS ROUTE WITHOUT AN ENGINE REFERENCE"
            );
            state.take_dma(self, held)
        });
        if let Some(binding) = binding {
            binding.release(context);
        }
    }

    pub(super) fn close(mut self, context: &mut KernelContext<'_>) {
        if let Some(binding) = self.runtime.get_mut().signal.take() {
            binding.signal.close(context);
        }
    }

    pub(super) fn close_cspace(&self, context: &mut KernelContext<'_>, owner: NonZeroU64) {
        let (signal, dma, slot, listener, result) = self.runtime.with(context, |state, held| {
            let signal = if state
                .signal
                .as_ref()
                .is_some_and(|binding| binding.owner == owner)
            {
                state.signal.take()
            } else {
                None
            };
            let owns_request = state.request_owner == Some(owner);
            let mut cancel = owns_request && state.result.is_none();
            let result = if owns_request {
                state.request_owner = None;
                state.result.take()
            } else {
                None
            };
            let mut dma = None;
            if let Some(binding) = state
                .dma
                .as_mut()
                .filter(|binding| binding.belongs_to(owner))
            {
                if binding.in_use {
                    binding.revoked = true;
                    cancel = true;
                } else {
                    dma = state.take_dma(self, held);
                }
            }
            let slot = if cancel { state.cancel_request(Stop::Drain) } else { None };
            let listener = state
                .listener
                .as_mut()
                .filter(|listener| listener.owner == owner);
            let listener = listener.map(ListenBinding::stop);
            (signal, dma, slot, listener, result)
        });
        if let Some(slot) = slot {
            engine::request_revocation(context, slot);
        }
        if let Some(slot) = listener {
            engine::request_revocation(context, slot);
        }
        if let Some((_, result)) = result {
            result.release(context);
        }
        if let Some(signal) = signal {
            signal.signal.close(context);
        }
        if let Some(dma) = dma {
            dma.release(context);
        }
    }
}

#[derive(Default)]
struct Runtime<'a, 'ipl> {
    signal: Option<CompletionBinding<'a, 'ipl>>,
    class: DeviceClass,
    dma: Option<dma::Binding<'a, 'ipl>>,
    active: Option<Transfer<'a, 'ipl>>,
    authority: Lineage<'a, 'ipl>,
    stop: Option<Stop>,
    result: Option<(u64, TransferResult<'a, 'ipl>)>,
    request_owner: Option<NonZeroU64>,
    quarantine: Option<Quarantine<'a, 'ipl>>,
    listener: Option<ListenBinding<'a, 'ipl>>,
}

#[derive(Clone, Copy, Eq, Ord, PartialEq, PartialOrd)]
enum Stop {
    Drain,
    Revoke,
}

enum TransferResult<'a, 'ipl> {
    Words(Reply),
    Input(Input<'a, 'ipl>),
}

impl TransferResult<'_, '_> {
    fn release(self, context: &mut KernelContext<'_>) {
        if let Self::Input(input) = self {
            input.release(context);
        }
    }
}

struct ListenBinding<'a, 'ipl> {
    owner: NonZeroU64,
    authority: Lineage<'a, 'ipl>,
    slot: usize,
    stopping: bool,
    events: u8,
}

impl ListenBinding<'_, '_> {
    fn stop(&mut self) -> usize {
        self.stopping = true;
        self.slot
    }
}

struct CompletionBinding<'a, 'ipl> {
    signal: SignalRef<'a, 'ipl>,
    owner: NonZeroU64,
}

enum Quarantine<'a, 'ipl> {
    Configuration(QuarantinedConfiguration),
    Transfer {
        command: Quarantined<'a, 'ipl>,
        dma: Option<DmaBuffer<'a, 'ipl>>,
    },
}

impl<'a, 'ipl> Runtime<'a, 'ipl> {
    fn cancel_request(&mut self, stop: Stop) -> Option<usize> {
        if self.stop >= Some(stop) {
            return None;
        }
        self.stop = Some(stop);
        self.active.as_ref().map(Transfer::slot)
    }

    fn take_dma(
        &mut self,
        device: &Device<'a, 'ipl>,
        context: &mut KernelContext<'_, 1>,
    ) -> Option<dma::Binding<'a, 'ipl>> {
        let binding = self.dma.take()?;
        binding.unregister(device, context);
        Some(binding)
    }

    fn finish_dma(
        &mut self,
        device: &Device<'a, 'ipl>,
        context: &mut KernelContext<'_, 1>,
        quarantine: bool,
    ) -> Option<dma::Binding<'a, 'ipl>> {
        let binding = self.dma.as_mut()?;
        let uncertain = binding.in_use && quarantine;
        binding.in_use = false;
        if uncertain || binding.revoked {
            self.take_dma(device, context)
        } else {
            None
        }
    }
}

pub(super) fn revoke_transfer(
    device: &DeviceRef<'_, '_>,
    context: &mut KernelContext<'_>,
    descendant: NonZeroU64,
) {
    let (active, listener) = device.get().css().runtime.with(context, |state, _| {
        let active = if state.authority.descendant_identity() == Some(descendant) {
            state.cancel_request(Stop::Revoke)
        } else {
            None
        };
        let listener = state
            .listener
            .as_mut()
            .filter(|listener| listener.authority.descendant_identity() == Some(descendant))
            .map(ListenBinding::stop);
        (active, listener)
    });
    for slot in [active, listener].into_iter().flatten() {
        engine::request_revocation(context, slot);
    }
}
