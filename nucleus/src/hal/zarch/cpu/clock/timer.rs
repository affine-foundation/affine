// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

//! CPU-local timer state and the external-interruption handlers that own it.

use super::{
    super::{ctlreg::Cr0, interrupt::IrqContext, irq, percpu::PerCpu},
    TodTicks,
};
use crate::{sync::KernelContext, sys::panic::terminate};
use affine_messages::{Diagnostic, Record, ids};
use core::{arch::asm, cell::Cell, marker::PhantomData};

/// Runs on the owning CPU with external and I/O interruptions masked.
pub type TimerHandler = fn(&IrqContext);

#[derive(Clone, Copy)]
enum TimerOwner {
    Callback(TimerHandler),
    Dispatch,
    UserSlice,
    Idle,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TimerInterrupt {
    ClockComparator,
    CpuTimer,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TimerError {
    AlreadyArmed(TimerInterrupt),
    InvalidCpuDuration,
    UnarmedInterrupt(TimerInterrupt),
}

impl Diagnostic for TimerError {
    fn record(&self) -> Record {
        match *self {
            Self::AlreadyArmed(source) => ids::AFNHLTM018E(source.code()),
            Self::InvalidCpuDuration => ids::AFNHLTM019E,
            Self::UnarmedInterrupt(source) => ids::AFNHLTM020E(source.code()),
        }
    }
}

pub(in crate::hal::zarch::cpu) struct LocalTimers {
    comparator: Cell<Option<TimerOwner>>,
    cpu_timer: Cell<Option<TimerOwner>>,
}

// The timer API reaches these cells only through the executing CPU's context.
// External interruption masking excludes its handler while a slot changes.
unsafe impl Sync for LocalTimers {}

impl LocalTimers {
    pub(in crate::hal::zarch::cpu) const fn new() -> Self {
        Self {
            comparator: Cell::new(None),
            cpu_timer: Cell::new(None),
        }
    }

    fn owner(&self, source: TimerInterrupt) -> &Cell<Option<TimerOwner>> {
        match source {
            TimerInterrupt::ClockComparator => &self.comparator,
            TimerInterrupt::CpuTimer => &self.cpu_timer,
        }
    }
}

/// One scheduler dispatch owns the CPU timer through accounting, user
/// execution, and kernel completion. Delivery is enabled only in userspace.
pub(crate) struct DispatchTimer<'cpu> {
    cpu: &'cpu PerCpu,
    allowance: TodTicks,
    _local: PhantomData<*mut ()>,
}

impl<'cpu> DispatchTimer<'cpu> {
    pub(crate) fn measure<R>(
        cpu: &'cpu PerCpu,
        allowance: TodTicks,
        dispatch: impl FnOnce(&Self) -> R,
    ) -> Result<(R, u64), TimerError> {
        if !(1..=i64::MAX as u64).contains(&allowance.0) {
            return Err(TimerError::InvalidCpuDuration);
        }
        irq::with_disabled(|| {
            let source = TimerInterrupt::CpuTimer;
            let slot = cpu.timers.owner(source);
            if slot.get().is_some() {
                return Err(TimerError::AlreadyArmed(source));
            }
            slot.set(Some(TimerOwner::Dispatch));
            source.program(allowance);
            let timer = Self {
                cpu,
                allowance,
                _local: PhantomData,
            };
            let result = dispatch(&timer);
            Ok((result, timer.elapsed()))
        })
    }

    pub(crate) fn expired(&self) -> bool {
        TimerInterrupt::store_cpu_timer() <= 0
    }

    fn elapsed(&self) -> u64 {
        (i128::from(self.allowance.0) - i128::from(TimerInterrupt::store_cpu_timer())).max(0) as u64
    }

    pub(in crate::hal::zarch::cpu) fn cpu(&self) -> &'cpu PerCpu {
        self.cpu
    }

    pub(in crate::hal::zarch::cpu) fn with_user_delivery(&self, enter: impl FnOnce()) {
        let timer = TimerInterrupt::CpuTimer;
        let slot = self.cpu.timers.owner(timer);
        assert!(matches!(slot.get(), Some(TimerOwner::Dispatch)));
        slot.set(Some(TimerOwner::UserSlice));
        timer.set_enabled(true);
        enter();
        timer.set_enabled(false);
        slot.set(Some(TimerOwner::Dispatch));
    }
}

impl Drop for DispatchTimer<'_> {
    fn drop(&mut self) {
        let slot = self.cpu.timers.owner(TimerInterrupt::CpuTimer);
        assert!(matches!(slot.take(), Some(TimerOwner::Dispatch)));
    }
}

impl TimerInterrupt {
    pub(in crate::hal::zarch::cpu) const CLOCK_COMPARATOR_CODE: u16 = 0x1004;
    pub(in crate::hal::zarch::cpu) const CPU_TIMER_CODE: u16 = 0x1005;

    const fn code(self) -> u16 {
        match self {
            Self::ClockComparator => Self::CLOCK_COMPARATOR_CODE,
            Self::CpuTimer => Self::CPU_TIMER_CODE,
        }
    }

    /// Arm a local one-shot interrupt. The comparator takes an absolute TOD
    /// deadline in the current clock ordering. The CPU timer takes a positive
    /// interval in TOD units and decrements according to the CPU's timer rules.
    pub fn arm(
        self,
        context: &mut KernelContext<'_>,
        ticks: TodTicks,
        handler: TimerHandler,
    ) -> Result<(), TimerError> {
        self.arm_owned(context.cpu(), ticks, TimerOwner::Callback(handler))
    }

    /// Wait for an external interruption, with a local relative wakeup
    /// through the CPU timer. The caller rechecks its monotonic deadline.
    pub(crate) fn wait(context: &mut KernelContext<'_>, ticks: TodTicks) -> Result<(), TimerError> {
        Self::wait_with(context, ticks, |_| {
            crate::hal::zarch::cpu::interrupt::wait_for_interrupt()
        })
    }

    pub(crate) fn wait_scheduler(context: &mut KernelContext<'_>, ticks: TodTicks) -> Result<(), TimerError> {
        Self::wait_with(context, ticks, crate::hal::zarch::cpu::interrupt::wait_for_scheduler_interrupt)
    }

    fn wait_with(
        context: &mut KernelContext<'_>,
        ticks: TodTicks,
        wait: impl FnOnce(&KernelContext<'_>),
    ) -> Result<(), TimerError> {
        irq::with_disabled(|| {
            let cpu = context.cpu();
            Self::CpuTimer.arm_owned(cpu, ticks, TimerOwner::Idle)?;
            wait(context);
            Self::CpuTimer.cancel_local(cpu);
            Ok(())
        })
    }

    fn arm_owned(
        self,
        cpu: &crate::hal::zarch::cpu::percpu::PerCpu,
        ticks: TodTicks,
        owner: TimerOwner,
    ) -> Result<(), TimerError> {
        if self == Self::CpuTimer && !(1..=i64::MAX as u64).contains(&ticks.0) {
            return Err(TimerError::InvalidCpuDuration);
        }
        irq::with_disabled(|| {
            let slot = cpu.timers.owner(self);
            if slot.get().is_some() {
                return Err(TimerError::AlreadyArmed(self));
            }
            slot.set(Some(owner));
            self.program(ticks);
            self.set_enabled(true);
            Ok(())
        })
    }

    /// Cancel pending delivery on this CPU and report whether a handler was armed.
    pub fn cancel(self, context: &mut KernelContext<'_>) -> bool {
        self.cancel_local(context.cpu())
    }

    fn cancel_local(self, cpu: &PerCpu) -> bool {
        irq::with_disabled(|| {
            let slot = cpu.timers.owner(self);
            if matches!(slot.get(), Some(TimerOwner::Callback(_) | TimerOwner::Idle)) {
                self.set_enabled(false);
                slot.set(None);
                true
            } else {
                false
            }
        })
    }

    /// Returns true when this interruption ends a hardware user slice.
    pub(in crate::hal::zarch::cpu) fn handle(self, context: &IrqContext) -> bool {
        self.set_enabled(false);
        let Some(slot) = context.cpu().map(|cpu| cpu.timers.owner(self)) else {
            terminate(Some(TimerError::UnarmedInterrupt(self).record()));
        };
        match slot.get() {
            Some(TimerOwner::Callback(handler)) => {
                slot.set(None);
                handler(context);
                false
            }
            Some(TimerOwner::UserSlice) => true,
            Some(TimerOwner::Idle) => {
                slot.set(None);
                false
            }
            Some(TimerOwner::Dispatch) | None => {
                terminate(Some(TimerError::UnarmedInterrupt(self).record()))
            }
        }
    }

    pub(crate) fn store_cpu_timer() -> i64 {
        let mut ticks = 0;
        unsafe {
            asm!("stpt 0({ptr})", ptr = in(reg_addr) &mut ticks, options(nostack));
        }
        ticks
    }

    fn program(self, ticks: TodTicks) {
        unsafe {
            match self {
                Self::ClockComparator => {
                    asm!("sckc 0({ptr})", ptr = in(reg_addr) &ticks.0, options(nostack));
                }
                Self::CpuTimer => {
                    asm!("spt 0({ptr})", ptr = in(reg_addr) &ticks.0, options(nostack));
                }
            }
        }
    }

    fn set_enabled(self, enabled: bool) {
        let mut control = unsafe { Cr0::read() };
        match self {
            Self::ClockComparator => control.set_clock_comparator_ssm(enabled),
            Self::CpuTimer => control.set_cpu_timer_ssm(enabled),
        }
        unsafe { control.write() };
    }
}
