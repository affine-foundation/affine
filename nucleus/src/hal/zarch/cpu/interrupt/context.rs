// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

use super::super::{percpu, percpu::PerCpu};
use core::marker::PhantomData;

pub(crate) struct IrqContext {
    cpu: Option<&'static PerCpu>,
    _cpu_local: PhantomData<*mut ()>,
}

impl IrqContext {
    pub(super) fn enter() -> Self {
        Self {
            cpu: percpu::current(),
            _cpu_local: PhantomData,
        }
    }

    pub(crate) fn cpu(&self) -> Option<&PerCpu> {
        self.cpu
    }
}
