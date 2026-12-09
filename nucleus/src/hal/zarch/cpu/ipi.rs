// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

use super::{
    clock::{MonotonicClock, TimingFacilities},
    dat,
    interrupt::IrqContext,
    inventory::{CPUS, CpuAddress, CpuInventory, LogicalCpuId},
    irq,
    percpu::PerCpu,
    sigp,
};
use crate::libk::cmdline::{CMDLINE_HAL_IPI_SELF_TEST, CommandLine};
use crate::sync::KernelContext;
use crate::sys::logging::log;
use affine_messages::{Diagnostic, Record, ids};
use core::{
    arch::asm,
    num::NonZeroU16,
    sync::atomic::{AtomicU64, Ordering},
};

const PURGE_PENDING: u64 = 1;
const SIGNAL_ATTEMPTS: NonZeroU16 = NonZeroU16::new(256).unwrap();
const ACK_TIMEOUT_NS: u64 = 1_000_000_000;
const ACK_POLL_LIMIT: usize = 4_194_304;

pub(super) struct Mailbox {
    alb: PurgeQueue,
    tlb: PurgeQueue,
}

struct PurgeQueue {
    requested: AtomicU64,
    completed: AtomicU64,
}

impl Mailbox {
    pub(super) const fn new() -> Self {
        Self {
            alb: PurgeQueue::new(),
            tlb: PurgeQueue::new(),
        }
    }
}

impl PurgeQueue {
    const fn new() -> Self {
        Self {
            requested: AtomicU64::new(0),
            completed: AtomicU64::new(0),
        }
    }

    fn queue_purge(&self, target: LogicalCpuId) -> Result<u64, IpiError> {
        loop {
            if let Some(generation) = self.try_queue(target)? {
                return Ok(generation);
            }
        }
    }

    fn try_queue(&self, target: LogicalCpuId) -> Result<Option<u64>, IpiError> {
        let previous = self.requested.load(Ordering::Relaxed);
        let next = (previous & !PURGE_PENDING)
            .checked_add(2)
            .ok_or(IpiError::GenerationExhausted(target))?;
        let result = self.requested.compare_exchange(
            previous,
            next | PURGE_PENDING,
            Ordering::AcqRel,
            Ordering::Relaxed,
        );
        Ok(result.ok().map(|_| next >> 1))
    }

    fn receive(&self, purge: impl FnOnce()) {
        let requests = self.requested.fetch_and(!PURGE_PENDING, Ordering::AcqRel);
        if requests & PURGE_PENDING != 0 {
            purge();
            self.completed.store(requests >> 1, Ordering::Release);
        }
    }
}

pub(super) fn handle_external_call(context: &IrqContext, sender: CpuAddress) {
    if let Some(cpu) = context.cpu() {
        cpu.ipi.alb.receive(purge_local_alb);
        cpu.ipi.tlb.receive(dat::purge_local_tlb);
        CPUS.complete_start(cpu, sender);
    }
}

pub(crate) fn purge_local_alb() {
    unsafe { asm!("palb", options(nostack, preserves_flags)) }
}

#[must_use = "wait for the target's purge before releasing window references"]
pub(crate) struct AlbPurge<'a> {
    cpu: &'a PerCpu,
    generation: u64,
}

impl AlbPurge<'_> {
    fn completed(&self) -> bool {
        self.cpu.ipi.alb.completed.load(Ordering::Acquire) >= self.generation
    }

    pub(crate) fn wait(
        &self,
        _context: &mut KernelContext<'_>,
        clock: &MonotonicClock,
        timing: &TimingFacilities,
    ) -> Result<(), IpiError> {
        if !irq::external_enabled() {
            return Err(IpiError::WaitInterruptsMasked);
        }
        let deadline = clock
            .elapsed_ns(timing)
            .ok()
            .and_then(|now| now.checked_add(ACK_TIMEOUT_NS));
        for poll in 0..ACK_POLL_LIMIT {
            if self.completed() {
                return Ok(());
            }
            if poll % 256 == 0
                && deadline.is_some_and(|end| clock.elapsed_ns(timing).is_ok_and(|now| now >= end))
            {
                break;
            }
            core::hint::spin_loop();
        }
        if self.completed() {
            return Ok(());
        }
        Err(IpiError::Timeout(self.cpu.logical_id))
    }
}

pub(crate) fn request_alb_purge<'cpus, const RANK: u8>(
    cpus: &'cpus CpuInventory,
    sender: &KernelContext<'_, RANK>,
    target: LogicalCpuId,
) -> Result<AlbPurge<'cpus>, IpiError> {
    if sender.cpu().logical_id == target {
        return Err(IpiError::LocalTarget(target));
    }
    let cpu = cpus.online(target).ok_or(IpiError::Offline(target))?;
    let generation = cpu.ipi.alb.queue_purge(target)?;
    signal(cpu).map_err(IpiError::Signal)?;
    Ok(AlbPurge { cpu, generation })
}

#[must_use = "retain retired backing until the remote TLB purge completes"]
pub(crate) struct TlbPurge {
    cpu: &'static PerCpu,
    generation: u64,
    notified: bool,
}

impl TlbPurge {
    pub(crate) fn try_request(cpu: &'static PerCpu) -> Result<Option<Self>, IpiError> {
        let Some(generation) = cpu.ipi.tlb.try_queue(cpu.logical_id)? else {
            return Ok(None);
        };
        let mut purge = Self {
            cpu,
            generation,
            notified: false,
        };
        purge.notify();
        Ok(Some(purge))
    }

    pub(crate) fn poll(&mut self) -> bool {
        if self.cpu.ipi.tlb.completed.load(Ordering::Acquire) >= self.generation {
            return true;
        }
        self.notify();
        false
    }

    fn notify(&mut self) {
        if !self.notified {
            // Retry a busy signal on the next scheduler pass.
            self.notified = unsafe {
                sigp::issue_bounded(self.cpu.address, sigp::Order::ExternalCall, NonZeroU16::MIN)
            }
            .is_ok();
        }
    }
}

pub(crate) fn signal(cpu: &PerCpu) -> Result<(), sigp::SignalError> {
    unsafe { sigp::issue_bounded(cpu.address, sigp::Order::ExternalCall, SIGNAL_ATTEMPTS) }
}

/// A busy CPU can be kicked again on the next continuation step.
pub(crate) fn try_signal(cpu: &PerCpu) {
    let _ = unsafe { sigp::issue_bounded(cpu.address, sigp::Order::ExternalCall, NonZeroU16::MIN) };
}

pub(in crate::hal::zarch) fn ipl_self_test(
    command_line: &CommandLine<'_>,
    cpus: &CpuInventory,
    context: &mut KernelContext<'_>,
    clock: &MonotonicClock,
    timing: &TimingFacilities,
) -> Result<(), IpiError> {
    match command_line.value(CMDLINE_HAL_IPI_SELF_TEST) {
        Ok(None | Some(b"off")) => return Ok(()),
        Ok(Some(b"on")) => {}
        _ => return Err(IpiError::InvalidSelfTestOption),
    }

    purge_local_alb();
    let mut peers = 0;
    for cpu in cpus
        .online_cpus()
        .filter(|cpu| cpu.logical_id != cpus.bsp_id())
    {
        let first = cpu.ipi.alb.queue_purge(cpu.logical_id)?;
        let second = request_alb_purge(cpus, context, cpu.logical_id)?;
        second.wait(context, clock, timing)?;
        AlbPurge {
            cpu,
            generation: first,
        }
        .wait(context, clock, timing)?;
        peers += 1;
    }
    log!(AFNHLCP063I, peers);
    Ok(())
}

#[derive(Debug)]
pub(crate) enum IpiError {
    Offline(LogicalCpuId),
    LocalTarget(LogicalCpuId),
    GenerationExhausted(LogicalCpuId),
    Signal(sigp::SignalError),
    Timeout(LogicalCpuId),
    InvalidSelfTestOption,
    WaitInterruptsMasked,
}

impl Diagnostic for IpiError {
    fn record(&self) -> Record {
        match *self {
            Self::Offline(cpu) => ids::AFNHLCP058E(cpu.get()),
            Self::LocalTarget(cpu) => ids::AFNHLCP059E(cpu.get()),
            Self::GenerationExhausted(cpu) => ids::AFNHLCP060E(cpu.get()),
            Self::Signal(error) => error.record(),
            Self::Timeout(cpu) => ids::AFNHLCP061E(cpu.get()),
            Self::InvalidSelfTestOption => ids::AFNHLCP062E,
            Self::WaitInterruptsMasked => ids::AFNHLCP064E,
        }
    }
}
