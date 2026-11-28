// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

use super::{
    clock::timer::LocalTimers,
    facility::FacilityList,
    inventory::{CpuAddress, LogicalCpuId},
    ipi::Mailbox,
    lowcore,
    spin::YieldSupport,
    user::ActiveUser,
};

use crate::{
    sync::QueueNode,
    sys::{scheduler::Inbox, signal::TimerQueue, syscall::ActiveDomain, wake::WakeQueue},
};

pub struct PerCpu {
    pub logical_id: LogicalCpuId,
    pub address: CpuAddress,
    pub prefix: u32,
    pub facilities: FacilityList,
    pub(crate) active_domain: ActiveDomain,
    pub(crate) wakes: WakeQueue,
    pub(crate) signal_timers: TimerQueue,
    pub(crate) scheduler_inbox: Inbox<'static, 'static>,
    pub(super) active_user: ActiveUser,
    pub(super) ipi: Mailbox,
    pub(super) timers: LocalTimers,
    pub(super) lock_node: QueueNode,
    pub(super) yield_support: YieldSupport,
}

/// The calling CPU owns the unpublished record for its full lifetime and
/// has already installed its prefix and enabled kernel DAT.
pub(super) unsafe fn bind(
    record: *mut PerCpu,
    logical_id: LogicalCpuId,
    address: CpuAddress,
    prefix: u32,
    facilities: FacilityList,
) -> &'static PerCpu {
    unsafe {
        record.write(PerCpu {
            logical_id,
            address,
            prefix,
            facilities,
            active_domain: ActiveDomain::new(),
            wakes: WakeQueue::new(),
            signal_timers: TimerQueue::new(),
            scheduler_inbox: Inbox::new(),
            active_user: ActiveUser::new(),
            ipi: Mailbox::new(),
            timers: LocalTimers::new(),
            lock_node: QueueNode::new(),
            yield_support: YieldSupport::probe(address),
        });
        lowcore::bind_percpu(record.addr() as u64);
        &*record
    }
}

pub fn current() -> Option<&'static PerCpu> {
    let ptr = unsafe { lowcore::percpu_ptr() } as *const PerCpu;
    unsafe { ptr.as_ref() }
}
