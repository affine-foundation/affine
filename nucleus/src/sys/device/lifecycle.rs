// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

use crate::{mm::lineage::Lineage, sync::KernelContext, sys::signal::SignalRef};
use affine_abi::status::StatusCode;
use core::num::NonZeroU64;

#[cfg(feature = "ipl-tests")]
#[path = "../../../tests/ipl/device_lifecycle.rs"]
pub(crate) mod ipl;

pub(super) struct CompletionBinding<'a, 'ipl> {
    pub(super) signal: SignalRef<'a, 'ipl>,
    pub(super) owner: NonZeroU64,
}

/// One mediated request and its result. A backend supplies the completion
/// payload and holds its hardware route until completion or fencing.
pub(super) struct TransferState<'a, 'ipl, T> {
    pub(super) signal: Option<CompletionBinding<'a, 'ipl>>,
    pub(super) result: Option<(u64, T)>,
    owner: Option<TransferOwner>,
}

struct TransferOwner {
    cspace: NonZeroU64,
    exclusive: bool,
}

impl<T> Default for TransferState<'_, '_, T> {
    fn default() -> Self {
        Self {
            signal: None,
            result: None,
            owner: None,
        }
    }
}

impl<'a, 'ipl, T> TransferState<'a, 'ipl, T> {
    pub(super) fn set_owner(&mut self, cspace: NonZeroU64, exclusive: bool) {
        self.owner = Some(TransferOwner { cspace, exclusive });
    }

    pub(super) fn clear_owner(&mut self) {
        self.owner = None;
    }

    pub(super) fn owner(&self) -> Option<NonZeroU64> {
        self.owner.as_ref().map(|owner| owner.cspace)
    }

    pub(super) fn check_owner(
        &self,
        caller: NonZeroU64,
        exclusive: bool,
    ) -> Result<(), StatusCode> {
        match &self.owner {
            Some(owner) if owner.cspace == caller || !(owner.exclusive || exclusive) => Ok(()),
            _ => Err(StatusCode::INVALID_HANDLE),
        }
    }

    pub(super) fn abandon(&mut self, owner: NonZeroU64) -> Option<(u64, T)> {
        if self.owner() != Some(owner) {
            return None;
        }
        self.clear_owner();
        self.result.take()
    }

    /// A closed CSpace cannot collect results. Leave its payload with the
    /// backend so it can release staging separately from the DMA lease.
    pub(super) fn complete(
        &mut self,
        ticket: u64,
        result: &mut Option<T>,
    ) -> Option<SignalRef<'a, 'ipl>> {
        self.owner.as_ref()?;
        assert!(self.result.is_none(), "DEVICE RESULT ALREADY PUBLISHED");
        self.result = Some((ticket, result.take().unwrap()));
        self.signal
            .as_ref()
            .and_then(|binding| binding.signal.try_clone().ok())
    }
}

/// A scoped DMA lease. Its buffer owns the pin and any backend-specific
/// mappings or keys until the backend proves quiescence.
#[must_use]
pub(super) struct DmaBinding<'a, 'ipl, B> {
    token: u64,
    owner: NonZeroU64,
    pub(super) buffer: B,
    authority: [Lineage<'a, 'ipl>; 2],
    state: DmaState,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DmaState {
    Idle,
    Active,
    Revoked,
}

impl<'a, 'ipl, B> DmaBinding<'a, 'ipl, B> {
    pub(super) fn new(
        token: u64,
        owner: NonZeroU64,
        buffer: B,
        authority: [Lineage<'a, 'ipl>; 2],
    ) -> Self {
        Self {
            token,
            owner,
            buffer,
            authority,
            state: DmaState::Idle,
        }
    }

    pub(super) fn matches(&self, token: u64, owner: NonZeroU64) -> bool {
        self.token == token && self.belongs_to(owner)
    }

    pub(super) fn belongs_to(&self, owner: NonZeroU64) -> bool {
        self.owner == owner
    }

    pub(super) fn authority(&self) -> &[Lineage<'a, 'ipl>; 2] {
        &self.authority
    }

    pub(super) fn check_live(&self) -> Result<(), StatusCode> {
        if self.state == DmaState::Revoked {
            return Err(StatusCode::CAP_REVOKED);
        }
        for lineage in &self.authority {
            lineage.check_live()?;
        }
        Ok(())
    }

    pub(super) fn activate(&mut self) {
        assert!(self.state == DmaState::Idle, "DMA BINDING ALREADY ACTIVE");
        self.state = DmaState::Active;
    }

    pub(super) fn active(&self) -> bool {
        self.state != DmaState::Idle
    }

    /// True if retirement must wait for active hardware.
    pub(super) fn revoke(&mut self) -> bool {
        if self.active() {
            self.state = DmaState::Revoked;
            return true;
        }
        false
    }

    /// True if the binding must detach. For uncertain completion its
    /// buffer moves to quarantine with the hardware request.
    pub(super) fn finish(&mut self, uncertain: bool) -> bool {
        let detach = self.state == DmaState::Revoked || (uncertain && self.active());
        self.state = DmaState::Idle;
        detach
    }

    pub(super) fn into_buffer(self, context: &mut KernelContext<'_>) -> B {
        assert!(!self.active(), "DETACHING AN ACTIVE DEVICE DMA BINDING");
        for lineage in self.authority {
            lineage.release(context);
        }
        self.buffer
    }
}
