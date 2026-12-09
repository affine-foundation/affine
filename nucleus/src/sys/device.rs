// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

mod css;
mod lifecycle;

#[cfg(feature = "ipl-tests")]
pub(crate) use lifecycle::ipl::check_transfer_owner;

use super::objects::ObjectAccess;
use crate::{
    hal::zarch::{cpu::clock::TimingFacilities, css::Claim},
    libk::object_ref::ObjectRef,
    mm::{
        dat::AddressSpace,
        lineage::Lineage,
        pool::{Pool, PoolError},
    },
    sync::KernelContext,
};
use affine_uf::{
    device::{CssDeviceInfo, DeviceInfo, DeviceInterface, DeviceModes, EckdExtent},
    object::{Handle, Rights},
    status::StatusCode,
};
use core::num::NonZeroU64;

pub(crate) struct Device<'a, 'ipl> {
    pub(super) incarnation: u64,
    pool: Pool<'a, 'ipl>,
    backend: Backend<'a, 'ipl>,
}

// Each backend owns its request and DMA state. Device references and lineage
// stay valid for as long as a backend retains them.
enum Backend<'a, 'ipl> {
    Css(css::Device<'a, 'ipl>),
}

pub(crate) type DeviceRef<'a, 'ipl> = ObjectRef<'a, 'ipl, Device<'a, 'ipl>>;
type Reply = Result<[u64; 3], StatusCode>;

#[derive(Clone, Copy)]
pub(super) enum Scope {
    Whole,
    CssExtent(EckdExtent),
}

impl Scope {
    pub(super) fn contains_css_extent(self, extent: EckdExtent) -> bool {
        match self {
            Self::Whole => true,
            Self::CssExtent(parent) => parent.contains(extent),
        }
    }
}

pub(super) struct Authority<'scope, 'a, 'ipl> {
    pub device: &'scope DeviceRef<'a, 'ipl>,
    pub lineage: &'scope Lineage<'a, 'ipl>,
    pub scope: Scope,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Operation {
    Bind {
        port: Handle,
        badge: u64,
    },
    Submit {
        operation: u64,
        address: u64,
        length: u64,
        timeout_ns: u64,
    },
    MapDma {
        region: Handle,
        offset: u64,
        length: u64,
        direction: u64,
    },
    UnmapDma(u64),
    Result {
        ticket: u64,
        address: u64,
        capacity: u64,
    },
    Listen,
    Events,
    Cancel(u64),
    Fence,
    Reset,
}

impl Operation {
    fn rights(self) -> Rights {
        match self {
            Self::Bind { .. }
            | Self::MapDma { .. }
            | Self::UnmapDma(_)
            | Self::Fence
            | Self::Listen
            | Self::Reset => Rights::MANAGE,
            Self::Submit { .. } | Self::Cancel(_) => Rights::WRITE,
            Self::Result { .. } | Self::Events => Rights::READ,
        }
    }
}

pub(super) struct Request<'scope, 'a, 'ipl> {
    pub objects: ObjectAccess<'scope, 'a, 'ipl>,
    pub space: &'scope AddressSpace<'a, 'ipl>,
    pub handle: Handle,
    pub operation: Operation,
}

pub(super) struct Engine<'a, 'ipl> {
    css: css::Engine<'a, 'ipl>,
}

impl<'a, 'ipl> Engine<'a, 'ipl> {
    pub fn new() -> Self {
        Self {
            css: css::Engine::new(),
        }
    }

    pub fn deadline(&self) -> Option<u64> {
        self.css.deadline()
    }

    pub fn request(
        &mut self,
        context: &mut KernelContext<'_>,
        timing: &TimingFacilities,
        request: Request<'_, 'a, 'ipl>,
    ) -> Reply {
        let authority = request
            .objects
            .device_authority(request.handle, request.operation.rights())?;
        match &authority.device.get().backend {
            Backend::Css(_) => self.css.request(context, timing, &request, authority),
        }
    }

    pub fn service(
        &mut self,
        context: &mut KernelContext<'_>,
        timing: &TimingFacilities,
        now: u64,
    ) {
        self.css.service(context, timing, now);
    }
}

pub(super) fn pending(context: &KernelContext<'_>) -> bool {
    css::pending(context)
}

impl<'a, 'ipl> Device<'a, 'ipl> {
    pub(super) fn info(&self) -> DeviceInfo {
        match &self.backend {
            Backend::Css(_) => DeviceInfo {
                interface: DeviceInterface::ChannelSubsystem,
                modes: DeviceModes::CSS_COMMAND,
            },
        }
    }

    pub(super) fn new_css(
        context: &mut KernelContext<'_>,
        pool: &Pool<'a, 'ipl>,
        claim: Claim,
        info: CssDeviceInfo,
    ) -> Result<DeviceRef<'a, 'ipl>, PoolError> {
        let incarnation = pool.new_incarnation(context)?;
        let account = pool.duplicate(context)?;
        let device = Self {
            incarnation,
            pool: account,
            backend: Backend::Css(css::Device::new(claim, info)),
        };
        ObjectRef::new(context, pool, device).map_err(|(error, device)| {
            device.pool.close(context);
            error
        })
    }

    /// Used by the CSS engine for devices admitted to its route table.
    fn css(&self) -> &css::Device<'a, 'ipl> {
        let Backend::Css(device) = &self.backend;
        device
    }

    pub(super) fn css_info(&self) -> CssDeviceInfo {
        self.css().info
    }
}

pub(crate) fn revoke_transfer(
    device: &DeviceRef<'_, '_>,
    context: &mut KernelContext<'_>,
    descendant: NonZeroU64,
) {
    match &device.get().backend {
        Backend::Css(_) => css::revoke_transfer(device, context, descendant),
    }
}

pub(crate) fn revoke_dma(
    device: &DeviceRef<'_, '_>,
    context: &mut KernelContext<'_>,
    descendant: NonZeroU64,
) -> bool {
    match &device.get().backend {
        Backend::Css(_) => css::revoke_dma(device, context, descendant),
    }
}

pub(super) fn close_cspace(
    device: &DeviceRef<'_, '_>,
    context: &mut KernelContext<'_>,
    owner: NonZeroU64,
) {
    match &device.get().backend {
        Backend::Css(css) => css.close_cspace(context, owner),
    }
}

pub(crate) fn release(device: DeviceRef<'_, '_>, context: &mut KernelContext<'_>) {
    device.release_after_unpublish(
        context,
        |device, context| match &device.backend {
            Backend::Css(css) => css.unpublish(context),
        },
        |device, context| {
            match device.backend {
                Backend::Css(css) => css.close(context),
            }
            device.pool.close(context);
        },
    );
}
