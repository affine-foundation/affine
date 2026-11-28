// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

use super::{
    diag,
    facility::Facility,
    inventory::{CPUS, CpuAddress},
    percpu::PerCpu,
};
use core::{
    arch::asm,
    sync::atomic::{AtomicBool, AtomicU32, Ordering, compiler_fence},
};

const POLLS_PER_YIELD: u8 = 32;
const FETCH_INTENT: u8 = 2;
const STORE_INTENT: u8 = 1;

pub(super) struct YieldSupport {
    undirected: AtomicBool,
    directed: AtomicBool,
}

impl YieldSupport {
    pub(super) fn probe(address: CpuAddress) -> Self {
        Self {
            undirected: AtomicBool::new(diag::yield_slice()),
            directed: AtomicBool::new(diag::yield_to(address)),
        }
    }

    fn yield_cpu(&self, target: Option<CpuAddress>) {
        if let Some(address) = target
            && self.directed.load(Ordering::Relaxed)
        {
            if diag::yield_to(address) {
                return;
            }
            self.directed.store(false, Ordering::Relaxed);
        }
        if self.undirected.load(Ordering::Relaxed) && !diag::yield_slice() {
            self.undirected.store(false, Ordering::Relaxed);
        }
    }
}

#[cfg(feature = "ipl-tests")]
pub fn yield_slice(cpu: &PerCpu) {
    cpu.yield_support.yield_cpu(None);
}

pub(crate) struct SpinWait<'a> {
    cpu: &'a PerCpu,
    remaining: u8,
    execution_hint: bool,
}

impl<'a> SpinWait<'a> {
    pub(crate) fn new(cpu: &'a PerCpu) -> Self {
        Self {
            cpu,
            remaining: POLLS_PER_YIELD,
            execution_hint: cpu.facilities.has(Facility::MiscInstExt1),
        }
    }

    pub(crate) fn observe(&self, word: &AtomicU32) -> u32 {
        if !self.execution_hint {
            return word.load(Ordering::Relaxed);
        }
        let observed: u32;
        unsafe {
            asm!(
                ".insn rre,0xb2fa0000,{intent},0",
                "l {observed},0({word})",
                intent = const FETCH_INTENT,
                observed = out(reg) observed,
                word = in(reg_addr) word.as_ptr(),
                options(nostack, preserves_flags, readonly),
            );
        }
        observed
    }

    pub(crate) fn claim(&self, word: &AtomicU32, expected: u32, new: u32) -> Result<u32, u32> {
        if !self.execution_hint {
            return word.compare_exchange(expected, new, Ordering::Acquire, Ordering::Relaxed);
        }
        let mut observed = expected;
        unsafe {
            asm!(
                ".insn rre,0xb2fa0000,{intent},0",
                "cs {observed},{new},0({word})",
                intent = const STORE_INTENT,
                observed = inout(reg) observed,
                new = in(reg) new,
                word = in(reg_addr) word.as_ptr(),
                options(nostack),
            );
        }
        if observed == expected {
            compiler_fence(Ordering::Acquire);
            Ok(observed)
        } else {
            Err(observed)
        }
    }

    pub(crate) fn relax(&mut self, blocker: Option<u16>) {
        self.remaining -= 1;
        if self.remaining != 0 {
            return;
        }
        self.remaining = POLLS_PER_YIELD;
        let target = blocker
            .filter(|_| self.cpu.yield_support.directed.load(Ordering::Relaxed))
            .filter(|&index| index != self.cpu.logical_id.get())
            .and_then(|index| CPUS.online_index(index))
            .map(|cpu| cpu.address);
        self.cpu.yield_support.yield_cpu(target);
    }
}
