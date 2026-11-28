// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

use super::wake;
use crate::{
    hal::zarch::cpu::inventory::{CPUS, LogicalCpuId},
    mm::lineage::LiveUse,
    sync::{KernelContext, QSpinLock},
};
use affine_abi::{address::VirtAddr, status::StatusCode, syscall::FUTEX_WAKE_MAX};
use core::{arch::asm, cell::Cell, mem::offset_of};
use intrusive_collections::{
    Bound, KeyAdapter, RBTree, RBTreeAtomicLink, UnsafeRef, intrusive_adapter,
};

#[derive(Clone, Copy)]
struct Key {
    offset: u64,
    sequence: u64,
}

#[derive(Clone, Copy)]
enum Phase {
    Idle,
    Waiting { key: Key, cpu: LogicalCpuId },
    Ready(StatusCode),
}

#[repr(C)]
pub(crate) struct Wait {
    wake: wake::Entry,
    link: RBTreeAtomicLink,
    phase: Cell<Phase>,
    pub(super) revocation: LiveUse,
}

// The associated Region's wait lock protects phase and link. The CPU inbox
// owns the embedded wake entry after unlinking from the Region.
unsafe impl Sync for Wait {}

impl Wait {
    pub const fn new() -> Self {
        Self {
            wake: wake::Entry::new(wake::Kind::Futex),
            link: RBTreeAtomicLink::new(),
            phase: Cell::new(Phase::Idle),
            revocation: LiveUse::new(),
        }
    }

    /// The entry is the futex wake embedded in a live Wait.
    pub unsafe fn from_wake(entry: *mut wake::Entry) -> *mut Self {
        unsafe { entry.byte_sub(offset_of!(Self, wake)).cast() }
    }
}

intrusive_adapter!(Waits = UnsafeRef<Wait>: Wait { link => RBTreeAtomicLink });

impl<'key> KeyAdapter<'key> for Waits {
    type Key = (u64, u64);

    fn get_key(&self, wait: &'key Wait) -> Self::Key {
        match wait.phase.get() {
            Phase::Waiting { key, .. } => (key.offset, key.sequence),
            _ => unreachable!("FUTEX TREE CONTAINS A DETACHED WAIT"),
        }
    }
}

struct State {
    waits: RBTree<Waits>,
    sequence: u64,
}

/// A Region incarnation owns its wait queues. A parked Thread's retained
/// Region reference prevents a split or merge from changing its key.
pub(crate) struct Futexes(QSpinLock<State, 3>);

impl Futexes {
    pub const fn new() -> Self {
        Self(QSpinLock::new(State {
            waits: RBTree::new(Waits::NEW),
            sequence: 0,
        }))
    }

    /// The Thread owns an idle wait and retains the Region until completion.
    /// The address names the checked, aligned word in the Region's home alias.
    pub(super) unsafe fn wait(
        &self,
        context: &mut KernelContext<'_>,
        wait: *mut Wait,
        offset: u64,
        address: VirtAddr,
        expected: u64,
    ) -> Result<(), StatusCode> {
        self.0.with(context, |state, held| {
            let actual: u64;
            // A naturally aligned LG is block-concurrent. Sample under the
            // same lock that orders the producer's wake against admission.
            unsafe {
                asm!(
                    "lg {actual},0({address})",
                    actual = out(reg) actual,
                    address = in(reg_addr) address.get(),
                    options(nostack, readonly, preserves_flags),
                );
            }
            if actual != expected {
                return Err(StatusCode::VALUE_CHANGED);
            }
            if state.waits.is_empty() {
                state.sequence = 0;
            }
            let sequence = state
                .sequence
                .checked_add(1)
                .ok_or(StatusCode::LIMIT_EXCEEDED)?;
            state.sequence = sequence;
            let node = unsafe { UnsafeRef::from_raw(wait) };
            debug_assert!(matches!(node.phase.get(), Phase::Idle));
            node.phase.set(Phase::Waiting {
                key: Key { offset, sequence },
                cpu: held.cpu().logical_id,
            });
            state.waits.insert(node);
            Ok(())
        })
    }

    pub(super) fn wake(&self, context: &mut KernelContext<'_>, offset: u64, count: u64) -> u64 {
        self.0.with(context, |state, held| {
            let mut remaining = count.min(FUTEX_WAKE_MAX);
            let mut woken = 0;
            let mut cursor = state.waits.lower_bound_mut(Bound::Included(&(offset, 0)));
            while remaining != 0 {
                let Some(node) = cursor.get() else {
                    break;
                };
                let Phase::Waiting { key, cpu } = node.phase.get() else {
                    unreachable!("FUTEX TREE CONTAINS A DETACHED WAIT");
                };
                if key.offset != offset {
                    break;
                }
                let node = UnsafeRef::into_raw(cursor.remove().unwrap());
                let target = CPUS.online(cpu).unwrap();
                unsafe {
                    (*node).phase.set(Phase::Ready(StatusCode::OK));
                    target.wakes.push(held, target, &raw mut (*node).wake);
                }
                remaining -= 1;
                woken += 1;
            }
            woken
        })
    }

    /// The owning CPU already popped this Thread's completed wake entry.
    pub(super) unsafe fn finish(
        &self,
        context: &mut KernelContext<'_>,
        wait: *mut Wait,
    ) -> StatusCode {
        self.0.with(context, |_, _| {
            let phase = unsafe { (*wait).phase.replace(Phase::Idle) };
            let Phase::Ready(status) = phase else {
                unreachable!("FUTEX WAKE WITHOUT A RESULT");
            };
            status
        })
    }

    /// The index lookup must have retained the Region owning this queue.
    pub(crate) unsafe fn revoke_wait(
        &self,
        context: &mut KernelContext<'_>,
        frames: &crate::mm::frames::FrameAllocator<'_>,
        descendant: core::num::NonZeroU64,
        entry: usize,
    ) -> bool {
        self.0.with(context, |state, held| {
            let owner = frames
                .with_wait(held, descendant, entry, |target| {
                    // The index pins the embedded Wait through removal from
                    // the Region tree. The Region lock covers its phase.
                    let crate::mm::lineage::PublishedUse::FutexWait(_, wait) = target else {
                        return None;
                    };
                    let Phase::Waiting { cpu, .. } = unsafe { wait.as_ref() }.phase.get() else {
                        return None;
                    };
                    let wait = unsafe { state.waits.cursor_mut_from_ptr(wait.as_ptr()) }
                        .remove()
                        .unwrap();
                    Some((UnsafeRef::into_raw(wait), cpu))
                })
                .flatten();
            if let Some((wait, cpu)) = owner {
                let target = CPUS.online(cpu).unwrap();
                unsafe {
                    (*wait).phase.set(Phase::Ready(StatusCode::CAP_REVOKED));
                    target.wakes.push(held, target, &raw mut (*wait).wake);
                }
                true
            } else {
                false
            }
        })
    }

    /// Only the owning CPU can retire an active wait.
    pub(super) unsafe fn cancel(&self, context: &mut KernelContext<'_>, wait: *mut Wait) {
        self.0.with(context, |state, held| unsafe {
            match (*wait).phase.get() {
                Phase::Waiting { .. } => {
                    state.waits.cursor_mut_from_ptr(wait).remove().unwrap();
                }
                Phase::Ready(_) => held.cpu().wakes.remove(held, &raw mut (*wait).wake),
                Phase::Idle => unreachable!("CANCELLATION WITHOUT AN ACTIVE FUTEX WAIT"),
            }
            (*wait).phase.set(Phase::Idle);
        });
    }
}
