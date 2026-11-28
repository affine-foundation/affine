// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

use crate::hal::zarch::cpu::percpu::PerCpu;
use core::marker::PhantomData;

pub struct KernelContext<'cpu, const RANK: u8 = 0> {
    cpu: &'cpu PerCpu,
    _cpu_local: PhantomData<*mut ()>,
}

impl KernelContext<'_> {
    pub unsafe fn enter<R>(
        cpu: &PerCpu,
        operation: impl for<'cpu> FnOnce(&mut KernelContext<'cpu>) -> R,
    ) -> R {
        operation(&mut KernelContext {
            cpu,
            _cpu_local: PhantomData,
        })
    }
}

impl<'cpu, const RANK: u8> KernelContext<'cpu, RANK> {
    pub fn cpu(&self) -> &'cpu PerCpu {
        self.cpu
    }

    pub(super) fn with_rank<'scope, const NEXT: u8, R>(
        &'scope mut self,
        operation: impl FnOnce(&mut KernelContext<'scope, NEXT>) -> R,
    ) -> R {
        const {
            assert!(NEXT > RANK, "LOCK RANK MUST INCREASE");
        }
        operation(&mut KernelContext {
            cpu: self.cpu,
            _cpu_local: PhantomData,
        })
    }
}
