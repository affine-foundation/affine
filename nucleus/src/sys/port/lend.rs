// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

use super::{PORT_RANK, PortRef};
use crate::{
    hal::zarch::cpu::percpu::PerCpu,
    sync::{KernelContext, QSpinLock},
    sys::{objects::ThreadRef, wake},
};
use core::{mem::offset_of, ptr};

/// The caller's wait owns this until the Port orders completion.
pub(in crate::sys) struct LendTarget<'a, 'ipl> {
    pub receiver: ThreadRef<'a, 'ipl>,
    pub cpu: &'static PerCpu,
    pub port: PortRef<'a, 'ipl>,
}

pub(in crate::sys) struct LendEnd<'a, 'ipl> {
    pub receiver: ThreadRef<'a, 'ipl>,
    pub port: PortRef<'a, 'ipl>,
    pub token: u64,
}

/// One request per receiver. A Thread can hold one active reply. The queue
/// owns the request (including its enclosing record's pin) until it takes it.
pub(in crate::sys) struct LendWake<'a, 'ipl> {
    entry: wake::Entry,
    request: QSpinLock<Option<LendEnd<'a, 'ipl>>, 5>,
}

impl<'a, 'ipl> LendWake<'a, 'ipl> {
    pub const fn new() -> Self {
        Self {
            entry: wake::Entry::new(wake::Kind::Lend),
            request: QSpinLock::new(None),
        }
    }

    /// The wake queue has handed the owning CPU a live Lend entry.
    pub unsafe fn take(
        entry: *mut wake::Entry,
        context: &mut KernelContext<'_>,
    ) -> LendEnd<'a, 'ipl> {
        let wake = unsafe { &*entry.byte_sub(offset_of!(Self, entry)).cast::<Self>() };
        wake.request.with(context, |request, _| {
            request.take().expect("LEND WAKE WITHOUT A REQUEST")
        })
    }
}

impl<'a, 'ipl> LendTarget<'a, 'ipl> {
    pub(in crate::sys) fn release(self, context: &mut KernelContext<'_>) {
        self.port.release(context, |_, _| {});
        crate::sys::objects::close_thread(context, self.receiver);
    }

    pub(super) fn queue(self, context: &mut KernelContext<'_, PORT_RANK>, token: u64) {
        let Self {
            receiver,
            cpu,
            port,
        } = self;
        let wake = ptr::from_ref(&receiver.get().lend_wake);
        // Moving the reference into the request keeps this entry at its
        // original address until the receiver has taken the wake.
        unsafe { &(*wake).request }.with(context, |request, _| {
            assert!(request.is_none(), "LEND CLEANUP ALREADY QUEUED");
            *request = Some(LendEnd {
                receiver,
                port,
                token,
            });
        });
        let entry = unsafe { &raw const (*wake).entry }.cast_mut();
        unsafe { cpu.wakes.push(context, cpu, entry) };
    }
}
