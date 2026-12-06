// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

use super::KernelContext;
use crate::hal::zarch::{
    config::CONFIG_NR_CPUS,
    cpu::{
        inventory::{CPUS, LogicalCpuId},
        irq,
        spin::SpinWait,
    },
};
use core::{
    cell::UnsafeCell,
    sync::atomic::{AtomicBool, AtomicU32, Ordering},
};

// Owner and tail encode logical CPU + 1. Zero denotes absence.
const OWNER_MASK: u32 = 0x7fff;
const PENDING: u32 = 1 << 15;
const FLAGS: u32 = OWNER_MASK | PENDING;
const TAIL_SHIFT: u32 = 16;
const MAX_CPUS: usize = OWNER_MASK as usize;

// Separate the fields that adjacent CPUs poll from other CPUs' nodes.
#[repr(align(256))]
pub struct QueueNode {
    next: AtomicU32,
    waiting: AtomicBool,
}

impl QueueNode {
    pub const fn new() -> Self {
        Self {
            next: AtomicU32::new(0),
            waiting: AtomicBool::new(false),
        }
    }
}

const _: () = assert!(CONFIG_NR_CPUS <= MAX_CPUS);

pub struct QSpinLock<T, const RANK: u8> {
    word: AtomicU32,
    value: UnsafeCell<T>,
}

// Only the owner may access T. Unlock publishes its writes to the next owner.
unsafe impl<T: Send, const RANK: u8> Sync for QSpinLock<T, RANK> {}

impl<T, const RANK: u8> QSpinLock<T, RANK> {
    pub const fn new(value: T) -> Self {
        const {
            assert!(RANK != 0, "RANK ZERO DENOTES AN UNLOCKED CONTEXT");
        }
        Self {
            word: AtomicU32::new(0),
            value: UnsafeCell::new(value),
        }
    }

    pub fn with<const HELD: u8, R>(
        &self,
        context: &mut KernelContext<'_, HELD>,
        operation: impl for<'scope> FnOnce(&'scope mut T, &mut KernelContext<'scope, RANK>) -> R,
    ) -> R {
        const {
            assert!(RANK > HELD, "LOCK RANK MUST INCREASE");
        }
        irq::with_disabled(|| {
            let cpu = context.cpu();
            let wait = SpinWait::new(cpu);
            // The context pins execution to this CPU. With IRQs masked, its
            // queue node is exclusively available until acquisition detaches it.
            self.acquire(cpu.logical_id, wait);
            self.with_acquired(context, operation)
        })
    }

    pub fn try_with<const HELD: u8, R>(
        &self,
        context: &mut KernelContext<'_, HELD>,
        operation: impl for<'scope> FnOnce(&'scope mut T, &mut KernelContext<'scope, RANK>) -> R,
    ) -> Option<R> {
        const {
            assert!(RANK > HELD, "LOCK RANK MUST INCREASE");
        }
        irq::with_disabled(|| {
            self.try_acquire(context.cpu().logical_id.get())
                .then(|| self.with_acquired(context, operation))
        })
    }

    fn with_acquired<const HELD: u8, R>(
        &self,
        context: &mut KernelContext<'_, HELD>,
        operation: impl for<'scope> FnOnce(&'scope mut T, &mut KernelContext<'scope, RANK>) -> R,
    ) -> R {
        let _release = Release(self);
        let value = unsafe { &mut *self.value.get() };
        context.with_rank(|held| operation(value, held))
    }

    pub fn get_mut(&mut self) -> &mut T {
        self.value.get_mut()
    }

    #[cfg(feature = "ipl-tests")]
    pub fn pending_and_queued(&self) -> bool {
        let word = self.word.load(Ordering::Relaxed);
        word & PENDING != 0 && word >> TAIL_SHIFT != 0
    }

    #[cfg(feature = "ipl-tests")]
    pub fn owner(&self) -> Option<u16> {
        owner_cpu(self.word.load(Ordering::Relaxed))
    }

    fn try_acquire(&self, cpu: u16) -> bool {
        self.word
            .compare_exchange(0, u32::from(cpu) + 1, Ordering::Acquire, Ordering::Relaxed)
            .is_ok()
    }

    fn acquire(&self, cpu: LogicalCpuId, mut wait: SpinWait<'_>) {
        if self.try_acquire(cpu.get()) {
            return;
        }
        #[cfg(feature = "ipl-tests")]
        let _wait = crate::ipl_tests::budget_timing::Probe::start(
            cpu,
            crate::ipl_tests::budget_timing::Phase::LockWait,
        );
        let cpu = cpu.get();
        let owner = u32::from(cpu) + 1;

        let mut word = wait.observe(&self.word);
        if word != 0
            && word & !OWNER_MASK == 0
            && wait.claim(&self.word, word, word | PENDING).is_ok()
        {
            loop {
                word = wait.observe(&self.word);
                if word & OWNER_MASK == 0
                    && wait
                        .claim(&self.word, word, (word & !PENDING) | owner)
                        .is_ok()
                {
                    return;
                }
                wait.relax(owner_cpu(word));
            }
        }

        let node = CPUS.queue_node(cpu);
        node.waiting.store(true, Ordering::Relaxed);
        node.next.store(0, Ordering::Relaxed);
        let tail = owner << TAIL_SHIFT;
        let mut previous = self.word.load(Ordering::Relaxed);
        while let Err(observed) = self.word.compare_exchange_weak(
            previous,
            (previous & FLAGS) | tail,
            Ordering::AcqRel,
            Ordering::Relaxed,
        ) {
            previous = observed;
            wait.relax(owner_cpu(observed));
        }
        if previous & !FLAGS != 0 {
            let predecessor = tail_cpu(previous);
            #[cfg(feature = "ipl-tests")]
            crate::ipl_tests::before_qspinlock_link(predecessor);
            CPUS.queue_node(predecessor)
                .next
                .store(tail, Ordering::Release);
            while node.waiting.load(Ordering::Acquire) {
                wait.relax(Some(predecessor));
            }
        }

        loop {
            word = wait.observe(&self.word);
            if word & FLAGS == 0 {
                let new = if word == tail { owner } else { word | owner };
                if wait.claim(&self.word, word, new).is_ok() {
                    if word == tail {
                        return;
                    }
                    break;
                }
            }
            wait.relax(owner_cpu(word));
        }

        // A successor published its tail. Its link keeps this node live
        // until the queue head grants it permission to poll the lock word.
        let successor = loop {
            let next = node.next.load(Ordering::Acquire);
            if next != 0 {
                break CPUS.queue_node(tail_cpu(next));
            }
            // The tail can name any later waiter. The direct successor is
            // unknown until it links its node.
            wait.relax(None);
        };
        successor.waiting.store(false, Ordering::Release);
    }

    fn release(&self) {
        self.word.fetch_and(!OWNER_MASK, Ordering::Release);
    }
}

fn owner_cpu(word: u32) -> Option<u16> {
    ((word & OWNER_MASK) as u16).checked_sub(1)
}

fn tail_cpu(word: u32) -> u16 {
    ((word >> TAIL_SHIFT) - 1) as u16
}

struct Release<'a, T, const RANK: u8>(&'a QSpinLock<T, RANK>);

impl<T, const RANK: u8> Drop for Release<'_, T, RANK> {
    fn drop(&mut self) {
        self.0.release();
    }
}
