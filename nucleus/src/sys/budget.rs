// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

use crate::{
    hal::zarch::cpu::{clock::TodTicks, inventory::LogicalCpuId},
    libk::object_ref::ObjectRef,
    mm::pool::{Pool, PoolError},
    sync::{KernelContext, QSpinLock},
};
use affine_abi::status::StatusCode;
use affine_messages::{Diagnostic, Record, ids};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Allocation(PoolError),
    Invalid,
    Unconfigured,
    Configured,
    Busy,
    Priority,
}

impl From<PoolError> for Error {
    fn from(error: PoolError) -> Self {
        Self::Allocation(error)
    }
}

impl From<Error> for StatusCode {
    fn from(error: Error) -> Self {
        match error {
            Error::Allocation(error) => error.into(),
            Error::Invalid => Self::INVALID_ARGUMENT,
            Error::Unconfigured => Self::NOT_QUIESCENT,
            Error::Configured | Error::Busy => Self::BUSY,
            Error::Priority => Self::MISSING_RIGHT,
        }
    }
}

impl Diagnostic for Error {
    fn record(&self) -> Record {
        match self {
            Self::Allocation(error) => error.record(),
            _ => ids::AFNSYEX011E,
        }
    }
}

/// Fixed periodic CPU quota. Overruns remain charged across replenishment.
struct Quota {
    cpu: LogicalCpuId,
    quota: u64,
    period: u64,
    ceiling: u8,
    window: u64,
    spent: u64,
}

impl Quota {
    fn new(cpu: LogicalCpuId, quota_ns: u64, period_ns: u64, ceiling: u8) -> Result<Self, Error> {
        let quota = TodTicks::from_ns_ceil(quota_ns).ok_or(Error::Invalid)?.0;
        let period = TodTicks::from_ns_ceil(period_ns).ok_or(Error::Invalid)?.0;
        if quota_ns == 0 || quota_ns > period_ns || period > i64::MAX as u64 {
            return Err(Error::Invalid);
        }
        Ok(Self {
            cpu,
            quota,
            period,
            ceiling,
            window: 0,
            spent: 0,
        })
    }

    fn replenish(&mut self, now: u64) {
        let window = now / self.period;
        let returned = (window - self.window).saturating_mul(self.quota);
        self.spent = self.spent.saturating_sub(returned);
        self.window = window;
    }

    fn available(&self) -> u64 {
        self.quota.saturating_sub(self.spent)
    }

    fn deadline(&self) -> u64 {
        self.window.saturating_add(1).saturating_mul(self.period)
    }

    fn eligible_at(&self) -> u64 {
        self.window
            .saturating_add(self.spent / self.quota)
            .saturating_mul(self.period)
    }
}

enum State {
    Unconfigured,
    Available(Quota),
    Bound,
}

pub struct Budget {
    incarnation: u64,
    state: QSpinLock<State, 1>,
}

pub type BudgetRef<'a, 'ipl> = ObjectRef<'a, 'ipl, Budget>;

impl Budget {
    pub fn allocate<'a, 'ipl>(
        context: &mut KernelContext<'_>,
        pool: &Pool<'a, 'ipl>,
    ) -> Result<BudgetRef<'a, 'ipl>, Error> {
        let incarnation = pool.new_incarnation(context)?;
        ObjectRef::new(
            context,
            pool,
            Self {
                incarnation,
                state: QSpinLock::new(State::Unconfigured),
            },
        )
        .map_err(|(error, _)| error.into())
    }

    pub fn incarnation(&self) -> u64 {
        self.incarnation
    }

    pub fn configure(
        &self,
        context: &mut KernelContext<'_>,
        cpu: LogicalCpuId,
        quota_ns: u64,
        period_ns: u64,
        ceiling: u8,
    ) -> Result<(), Error> {
        let quota = Quota::new(cpu, quota_ns, period_ns, ceiling)?;
        self.state.with(context, |state, _| {
            if !matches!(state, State::Unconfigured) {
                return Err(Error::Configured);
            }
            *state = State::Available(quota);
            Ok(())
        })
    }

    /// Attach the accounting state to one Thread on the designated CPU.
    /// All timer and queue work runs on the owner's copy of that state.
    pub fn bind<'a, 'ipl>(
        owner: &BudgetRef<'a, 'ipl>,
        context: &mut KernelContext<'_>,
        priority: u8,
    ) -> Result<BoundBudget<'a, 'ipl>, Error> {
        let reference = owner.try_clone()?;
        let quota = owner.get().state.with(context, |state, _| {
            let available = match state {
                State::Available(quota) => quota,
                State::Unconfigured => return Err(Error::Unconfigured),
                State::Bound => return Err(Error::Busy),
            };
            if priority > available.ceiling {
                return Err(Error::Priority);
            }
            let State::Available(quota) = core::mem::replace(state, State::Bound) else {
                unreachable!()
            };
            Ok(quota)
        });
        match quota {
            Ok(quota) => Ok(BoundBudget { reference, quota }),
            Err(error) => {
                reference.release(context, |_, _| {});
                Err(error)
            }
        }
    }
}

#[must_use]
pub struct BoundBudget<'a, 'ipl> {
    reference: BudgetRef<'a, 'ipl>,
    quota: Quota,
}

impl BoundBudget<'_, '_> {
    pub fn cpu(&self) -> LogicalCpuId {
        self.quota.cpu
    }

    pub fn replenish(&mut self, now: u64) {
        self.quota.replenish(now);
    }

    pub fn permits_priority(&self, priority: u8) -> bool {
        priority <= self.quota.ceiling
    }

    pub fn charge(&mut self, consumed: u64) {
        self.quota.spent = self.quota.spent.saturating_add(consumed);
    }

    pub fn available(&self) -> u64 {
        self.quota.available()
    }

    pub fn deadline(&self) -> u64 {
        self.quota.deadline()
    }

    pub fn eligible_at(&self) -> u64 {
        self.quota.eligible_at()
    }

    pub fn release(self, context: &mut KernelContext<'_>) {
        let Self { reference, quota } = self;
        reference.get().state.with(context, |state, _| {
            *state = State::Available(quota);
        });
        reference.release(context, |_, _| {});
    }
}
