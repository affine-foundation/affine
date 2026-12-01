// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

use super::super::DeviceRef;
use super::{Device, engine};
use crate::{
    hal::zarch::css::DmaBuffer,
    mm::{
        lineage::{Lineage, PublishedUse},
        region::RegionRef,
    },
    sync::KernelContext,
};
use affine_abi::status::StatusCode;
use core::num::NonZeroU64;

pub(super) struct Binding<'a, 'ipl> {
    token: u64,
    owner: NonZeroU64,
    pub buffer: DmaBuffer<'a, 'ipl>,
    authority: [Lineage<'a, 'ipl>; 2],
    pub in_use: bool,
    pub revoked: bool,
}

impl<'a, 'ipl> Binding<'a, 'ipl> {
    pub(super) fn map(
        context: &mut KernelContext<'_>,
        device: &DeviceRef<'a, 'ipl>,
        region: &RegionRef<'a, 'ipl>,
        authority: [&Lineage<'a, 'ipl>; 2],
        owner: NonZeroU64,
        offset: u64,
        length: u64,
    ) -> Result<u64, StatusCode> {
        let object = device.get();
        let hardware = object.css();
        hardware.runtime.with(context, |state, _| {
            if state.quarantine.is_some() {
                return Err(StatusCode::NOT_QUIESCENT);
            }
            if !state.class.supports_dma() {
                return Err(StatusCode::UNSUPPORTED);
            }
            if state.dma.is_some() || state.active.is_some() {
                return Err(StatusCode::BUSY);
            }
            Ok(())
        })?;
        let token = object.pool.new_incarnation(context)?;
        let device_authority = authority[0].admit()?;
        let mut retained_authority = match authority[1].admit() {
            Ok(lineage) => [device_authority, lineage],
            Err(error) => {
                device_authority.release(context);
                return Err(error.into());
            }
        };
        let buffer = match DmaBuffer::acquire(context, region, offset, length) {
            Ok(buffer) => buffer,
            Err(error) => {
                for authority in retained_authority {
                    authority.release(context);
                }
                return Err(error);
            }
        };
        let mut buffer = Some(buffer);
        let result = hardware.runtime.with(context, |state, held| {
            let target = PublishedUse::DeviceDma(device.published_address());
            // The Device remains live under the caller's reference until
            // both registrations have committed or rolled back.
            unsafe {
                retained_authority[0].register_use(held, &hardware.dma_uses[0], target)?;
                if let Err(error) =
                    retained_authority[1].register_use(held, &hardware.dma_uses[1], target)
                {
                    retained_authority[0].unregister_use(held, &hardware.dma_uses[0]);
                    return Err(error);
                }
            }
            state.dma = Some(Self {
                token,
                owner,
                buffer: buffer.take().unwrap(),
                authority: core::mem::take(&mut retained_authority),
                in_use: false,
                revoked: false,
            });
            Ok(token)
        });
        if let Some(buffer) = buffer {
            unsafe { buffer.release(context) };
            for authority in retained_authority {
                authority.release(context);
            }
        }
        result
    }

    pub(super) fn matches(&self, token: u64, owner: NonZeroU64) -> bool {
        self.token == token && self.belongs_to(owner)
    }

    pub(super) fn belongs_to(&self, owner: NonZeroU64) -> bool {
        self.owner == owner
    }

    pub(super) fn check_live(&self) -> Result<(), StatusCode> {
        if self.revoked {
            return Err(StatusCode::CAP_REVOKED);
        }
        for authority in &self.authority {
            authority.check_live()?;
        }
        Ok(())
    }

    pub(super) fn unregister(&self, device: &Device<'a, 'ipl>, context: &mut KernelContext<'_, 1>) {
        for (authority, entry) in self.authority.iter().zip(&device.dma_uses) {
            unsafe { authority.unregister_use(context, entry) };
        }
    }

    pub(super) fn into_buffer(self, context: &mut KernelContext<'_>) -> DmaBuffer<'a, 'ipl> {
        assert!(!self.in_use, "DETACHING AN ACTIVE DEVICE DMA BINDING");
        for authority in self.authority {
            authority.release(context);
        }
        self.buffer
    }

    pub(super) fn release(self, context: &mut KernelContext<'_>) {
        let buffer = self.into_buffer(context);
        unsafe { buffer.release(context) };
    }
}

pub(in crate::sys::device) fn revoke(
    device: &DeviceRef<'_, '_>,
    context: &mut KernelContext<'_>,
    descendant: NonZeroU64,
) -> bool {
    let hardware = device.get().css();
    let (released, route) = hardware.runtime.with(context, |state, held| {
        let Some(binding) = &mut state.dma else {
            return (None, None);
        };
        if !binding
            .authority
            .iter()
            .any(|authority| authority.descendant_identity() == Some(descendant))
        {
            return (None, None);
        }
        if binding.in_use {
            binding.revoked = true;
            return (None, state.cancel_request(super::Stop::Revoke));
        }
        (state.take_dma(hardware, held), None)
    });
    if let Some(binding) = released {
        binding.release(context);
        return true;
    }
    if let Some(slot) = route {
        engine::request_revocation(context, slot);
    }
    false
}
