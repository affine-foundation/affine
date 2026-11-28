// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

mod engine;

use crate::{
    hal::zarch::css::Transfer,
    libk::object_ref::ObjectRef,
    mm::{
        lineage::{Lineage, LiveUse},
        pool::{Pool, PoolError},
    },
    sync::{KernelContext, QSpinLock},
};
use affine_abi::{device::CssDeviceInfo, object::Handle, status::StatusCode};
use core::num::NonZeroU64;

use super::signal::SignalRef;
pub(super) use engine::{Engine, Request, pending};

pub(crate) struct Device<'a, 'ipl> {
    pub(super) incarnation: u64,
    pub(super) css: CssDeviceInfo,
    pool: Pool<'a, 'ipl>,
    live_use: LiveUse,
    runtime: QSpinLock<Runtime<'a, 'ipl>, 1>,
}

pub(crate) type DeviceRef<'a, 'ipl> = ObjectRef<'a, 'ipl, Device<'a, 'ipl>>;
type Reply = Result<[u64; 3], StatusCode>;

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
    },
    Result(u64),
    Cancel(u64),
    Fence,
}

struct Active<'a, 'ipl> {
    transfer: Transfer<'a, 'ipl>,
    clearing: bool,
}

#[derive(Default)]
struct Runtime<'a, 'ipl> {
    signal: Option<SignalRef<'a, 'ipl>>,
    console: bool,
    active: Option<Active<'a, 'ipl>>,
    authority: Lineage<'a, 'ipl>,
    revoked: bool,
    result: Option<(u64, Reply)>,
    quarantined: bool,
}

impl<'a, 'ipl> Device<'a, 'ipl> {
    pub(super) fn new_css(
        context: &mut KernelContext<'_>,
        pool: &Pool<'a, 'ipl>,
        css: CssDeviceInfo,
    ) -> Result<DeviceRef<'a, 'ipl>, PoolError> {
        let incarnation = pool.new_incarnation(context)?;
        let account = pool.duplicate(context)?;
        let device = Self {
            incarnation,
            css,
            pool: account,
            live_use: LiveUse::new(),
            runtime: QSpinLock::new(Runtime::default()),
        };
        ObjectRef::new(context, pool, device).map_err(|(error, device)| {
            device.pool.close(context);
            error
        })
    }
}

pub(crate) fn revoke_transfer(
    device: &DeviceRef<'_, '_>,
    context: &mut KernelContext<'_>,
    descendant: NonZeroU64,
) {
    let route = device.get().runtime.with(context, |state, _| {
        if state.revoked || state.authority.descendant_identity() != Some(descendant) {
            return None;
        }
        state.revoked = true;
        state.active.as_ref().map(|active| active.transfer.slot())
    });
    if let Some(slot) = route {
        engine::request_revocation(context, slot);
    }
}

pub(crate) fn release(device: DeviceRef<'_, '_>, context: &mut KernelContext<'_>) {
    device.release(context, |mut device, context| {
        let runtime = device.runtime.get_mut();
        assert!(
            runtime.active.is_none(),
            "ACTIVE CSS TRANSFER WITHOUT AN ENGINE REFERENCE"
        );
        if let Some(signal) = runtime.signal.take() {
            signal.close(context);
        }
        device.pool.close(context);
    });
}
