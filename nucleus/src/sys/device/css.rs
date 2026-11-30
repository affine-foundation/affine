// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

//! Mediated command-mode channel I/O.

mod command;
mod dma;
mod engine;

use super::{DeviceRef, Reply, Scope};
use crate::{
    hal::zarch::css::{DmaBuffer, Quarantined, Transfer},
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
    dma_uses: [LiveUse; 2],
    runtime: QSpinLock<Runtime<'a, 'ipl>, 1>,
}

impl Device<'_, '_> {
    pub(super) fn new(info: CssDeviceInfo) -> Self {
        Self {
            info,
            live_use: LiveUse::new(),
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
            assert!(!matches!(
                state.quarantine,
                Some(Quarantine::Transfer { .. })
            ));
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
        let (signal, dma, slot) = self.runtime.with(context, |state, held| {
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
            if owns_request {
                state.result = None;
                state.request_owner = None;
            }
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
            let slot = if cancel { state.cancel_request() } else { None };
            (signal, dma, slot)
        });
        if let Some(slot) = slot {
            engine::request_revocation(context, slot);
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
    revoked: bool,
    result: Option<(u64, Reply)>,
    request_owner: Option<NonZeroU64>,
    quarantine: Option<Quarantine<'a, 'ipl>>,
}

struct CompletionBinding<'a, 'ipl> {
    signal: SignalRef<'a, 'ipl>,
    owner: NonZeroU64,
}

enum Quarantine<'a, 'ipl> {
    Configuration,
    Transfer {
        command: Quarantined<'a, 'ipl>,
        dma: Option<DmaBuffer<'a, 'ipl>>,
    },
}

impl<'a, 'ipl> Runtime<'a, 'ipl> {
    fn cancel_request(&mut self) -> Option<usize> {
        if self.revoked {
            return None;
        }
        self.revoked = true;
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
    let route = device.get().css().runtime.with(context, |state, _| {
        if state.authority.descendant_identity() != Some(descendant) {
            return None;
        }
        state.cancel_request()
    });
    if let Some(slot) = route {
        engine::request_revocation(context, slot);
    }
}
