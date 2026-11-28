// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

use crate::{
    hal::zarch::cpu::{ipi, percpu::PerCpu},
    sync::{KernelContext, QSpinLock},
};
use core::sync::atomic::{AtomicBool, Ordering};
use intrusive_collections::{LinkedList, LinkedListAtomicLink, UnsafeRef, intrusive_adapter};

#[derive(Clone, Copy)]
pub(crate) enum Kind {
    Port,
    Futex,
    Lend,
}

pub(crate) struct Entry {
    link: LinkedListAtomicLink,
    kind: Kind,
}

impl Entry {
    pub const fn new(kind: Kind) -> Self {
        Self {
            link: LinkedListAtomicLink::new(),
            kind,
        }
    }

    pub const fn kind(&self) -> Kind {
        self.kind
    }
}

intrusive_adapter!(Entries = UnsafeRef<Entry>: Entry { link => LinkedListAtomicLink });

pub(crate) struct WakeQueue {
    pending: AtomicBool,
    entries: QSpinLock<LinkedList<Entries>, 5>,
}

impl WakeQueue {
    pub const fn new() -> Self {
        Self {
            pending: AtomicBool::new(false),
            entries: QSpinLock::new(LinkedList::new(Entries::NEW)),
        }
    }

    pub fn pending(&self) -> bool {
        self.pending.load(Ordering::Acquire)
    }

    pub fn pop(&self, context: &mut KernelContext<'_>) -> Option<*mut Entry> {
        if !self.pending() {
            return None;
        }
        self.entries.with(context, |entries, _| {
            let wake = entries.pop_front().map(UnsafeRef::into_raw);
            self.pending.store(!entries.is_empty(), Ordering::Release);
            wake
        })
    }

    /// The wait's lock owns an unlinked entry that stays pinned until its CPU
    /// takes it from this queue or cancels the wait.
    pub unsafe fn push<const HELD: u8>(
        &self,
        context: &mut KernelContext<'_, HELD>,
        cpu: &PerCpu,
        entry: *mut Entry,
    ) {
        let notify = self.entries.with(context, |entries, held| {
            let notify = entries.is_empty() && held.cpu().logical_id != cpu.logical_id;
            entries.push_back(unsafe { UnsafeRef::from_raw(entry) });
            self.pending.store(true, Ordering::Release);
            notify
        });
        if notify {
            let _ = ipi::signal(cpu);
        }
    }

    /// The wait's lock guarantees that the completed wait is on this inbox.
    pub unsafe fn remove<const HELD: u8>(
        &self,
        context: &mut KernelContext<'_, HELD>,
        entry: *mut Entry,
    ) {
        self.entries.with(context, |entries, _| {
            unsafe { entries.cursor_mut_from_ptr(entry) }
                .remove()
                .unwrap();
            self.pending.store(!entries.is_empty(), Ordering::Release);
        });
    }
}
