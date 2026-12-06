// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

use super::super::{DeviceRef, lifecycle::DmaBinding};
use super::{Device, engine};
use crate::{
    hal::zarch::css::DmaBuffer,
    mm::{
        lineage::{Lineage, PublishedUse},
        region::RegionRef,
    },
    sync::KernelContext,
};
use affine_uf::status::StatusCode;
use core::num::NonZeroU64;

pub(super) type Binding<'a, 'ipl> = DmaBinding<'a, 'ipl, DmaBuffer<'a, 'ipl>>;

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
        hardware
            .runtime
            .with(context, |state, _| state.check_dma_admission())?;
        let token = object.pool.new_incarnation(context)?;
        let device_authority = authority[0].admit()?;
        let retained_authority = match authority[1].admit() {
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
        let mut binding = Some(Self::new(token, owner, buffer, retained_authority));
        let result = hardware.runtime.with(context, |state, held| {
            state.check_dma_admission()?;
            // Device and Region revocation both order against admission.
            unsafe {
                object.pool.allocator().register_authorized_uses(
                    held,
                    &hardware.dma_uses,
                    binding.as_ref().unwrap().authority(),
                    PublishedUse::DeviceDma(device.published_address()),
                    || Ok(()),
                )?;
            }
            state.dma = binding.take();
            Ok(token)
        });
        if let Some(binding) = binding {
            binding.release(context);
        }
        result
    }

    pub(super) fn unregister(&self, device: &Device<'a, 'ipl>, context: &mut KernelContext<'_, 1>) {
        for (authority, entry) in self.authority().iter().zip(&device.dma_uses) {
            unsafe { authority.unregister_use(context, entry) };
        }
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
            .authority()
            .iter()
            .any(|authority| authority.descendant_identity() == Some(descendant))
        {
            return (None, None);
        }
        if binding.revoke() {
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
