// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

use super::super::{
    fault::{Notice, Resolution},
    signal::PendingSignal,
    wake,
};
use super::LendTarget;
use crate::{
    hal::zarch::cpu::{
        clock::{MONOTONIC_CLOCK, TimingFacilities, TodTicks},
        inventory::LogicalCpuId,
    },
    mm::lineage::{LiveUse, RetainedLineage},
    sync::KernelContext,
    sys::objects::IpcTransfers,
};
use affine_uf::{
    ipc::{MESSAGE_TRANSFERS_MAX, MessageRecord},
    status::StatusCode,
    task::TaskState,
};
use core::{
    cell::Cell,
    mem::offset_of,
    ptr::NonNull,
    sync::atomic::{AtomicBool, AtomicU8, Ordering},
};
use intrusive_collections::{
    KeyAdapter, LinkedListAtomicLink, RBTreeAtomicLink, UnsafeRef, intrusive_adapter,
};

const PORT_RANK: u8 = 4;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Delivery {
    Call { words: [u64; 3], token: u64 },
    CallRecord { token: u64 },
    Reply([u64; 3]),
    Message(Message),
    Fault { header: [u64; 3], token: u64 },
    FaultReply(Resolution),
    Signal { badge: u64, bits: u64 },
}

pub(crate) type ResultWords = Result<Delivery, StatusCode>;

pub(crate) struct RecordReceive {
    pub address: u64,
    pub capacity: u64,
    pub slots: [Option<u32>; MESSAGE_TRANSFERS_MAX],
}

pub(crate) struct CallPayload<'a, 'ipl> {
    pub message: MessageRecord,
    pub badge: u64,
    pub transfers: IpcTransfers<'a, 'ipl>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct Message {
    pub words: [u64; 2],
    pub badge: u64,
}

pub(crate) struct Buffered {
    pub(crate) sequence: u64,
    pub(crate) message: Message,
}

#[derive(Clone, Copy)]
pub(crate) enum Request<'task> {
    Call { words: [u64; 3], badge: u64 },
    CallRecord { badge: u64 },
    Fault {
        notice: Notice,
        task_phase: Option<&'task AtomicU8>,
    },
    Send(Message),
}

impl Request<'_> {
    pub(crate) fn delivery(self, token: u64) -> Delivery {
        match self {
            Self::Call { words, .. } => Delivery::Call { words, token },
            Self::CallRecord { .. } => Delivery::CallRecord { token },
            Self::Send(message) => Delivery::Message(message),
            Self::Fault { notice, .. } => Delivery::Fault {
                header: notice.header(),
                token,
            },
        }
    }
}

impl Delivery {
    pub(crate) fn token(self) -> Option<u64> {
        match self {
            Self::Call { token, .. } | Self::CallRecord { token } | Self::Fault { token, .. } => {
                Some(token)
            }
            _ => None,
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) enum Phase {
    Idle,
    Calling { token: u64, words: [u64; 3] },
    CallingRecord { token: u64 },
    Sending { sequence: u64, message: Message },
    Receiving,
    Delivered(u64),
    Complete(ResultWords),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Deadline {
    Infinite,
    At(TodTicks),
}

impl Deadline {
    pub fn decode(ns: u64) -> Result<Self, StatusCode> {
        match ns {
            0 | u64::MAX => Ok(Self::Infinite),
            ns => TodTicks::from_ns_ceil(ns)
                .filter(|ticks| ticks.0 <= i64::MAX as u64)
                .map(Self::At)
                .ok_or(StatusCode::INVALID_ARGUMENT),
        }
    }

    pub(crate) fn expired(self, now: TodTicks) -> bool {
        matches!(self, Self::At(deadline) if now.0 >= deadline.0)
    }

    pub(crate) fn check(self, timing: &TimingFacilities) -> Result<bool, StatusCode> {
        match self {
            Self::Infinite => Ok(false),
            Self::At(_) => MONOTONIC_CLOCK
                .elapsed_ticks(timing)
                .map(|now| self.expired(now))
                .map_err(|_| StatusCode::INTERNAL_FAILURE),
        }
    }
}

#[repr(C)]
pub(crate) struct Wait<'a, 'ipl> {
    pub(crate) wake: wake::Entry,
    pub(crate) link: LinkedListAtomicLink,
    pub(crate) reply_link: RBTreeAtomicLink,
    pub(crate) cpu: Cell<Option<LogicalCpuId>>,
    pub(crate) phase: Cell<Phase>,
    pub(crate) fault: Cell<Option<Notice>>,
    pub(super) fault_task: Cell<Option<NonNull<AtomicU8>>>,
    pub(crate) badge: Cell<u64>,
    pub(crate) deadline: Cell<Deadline>,
    pub(crate) revocation: LiveUse,
    pub(crate) reply_use: LiveUse,
    // Points into the owning ThreadRecord, which the active Thread pins.
    // The frame allocator's live-use index serializes each entry's link and binding.
    transfer_uses: Option<NonNull<[LiveUse; MESSAGE_TRANSFERS_MAX]>>,
    pub(crate) reply_lineage: Cell<RetainedLineage>,
    pub(crate) message: Cell<Option<MessageRecord>>,
    pub(crate) transfers: Cell<IpcTransfers<'a, 'ipl>>,
    pub(crate) record_receive: Cell<Option<RecordReceive>>,
    pub(super) lend: Cell<Option<LendTarget<'a, 'ipl>>>,
    pub(super) lend_result: Cell<Option<ResultWords>>,
    pub(crate) revoked: AtomicBool,
}

// An active wait stays in its Thread's control page. The Port lock protects
// its phase, request metadata, and Port links. The CPU inbox lock protects the
// wake link, while transfer registrations use the frame allocator's index lock.
unsafe impl Send for Wait<'_, '_> {}
unsafe impl Sync for Wait<'_, '_> {}

impl<'a, 'ipl> Wait<'a, 'ipl> {
    pub const fn new(transfer_uses: Option<NonNull<[LiveUse; MESSAGE_TRANSFERS_MAX]>>) -> Self {
        Self {
            wake: wake::Entry::new(wake::Kind::Port),
            link: LinkedListAtomicLink::new(),
            reply_link: RBTreeAtomicLink::new(),
            cpu: Cell::new(None),
            phase: Cell::new(Phase::Idle),
            fault: Cell::new(None),
            fault_task: Cell::new(None),
            badge: Cell::new(0),
            deadline: Cell::new(Deadline::Infinite),
            revocation: LiveUse::new(),
            reply_use: LiveUse::new(),
            transfer_uses,
            reply_lineage: Cell::new(RetainedLineage::empty()),
            message: Cell::new(None),
            transfers: Cell::new([const { None }; MESSAGE_TRANSFERS_MAX]),
            record_receive: Cell::new(None),
            lend: Cell::new(None),
            lend_result: Cell::new(None),
            revoked: AtomicBool::new(false),
        }
    }

    /// The entry is the Port wake embedded in a live Wait.
    pub(crate) unsafe fn from_wake(entry: *mut wake::Entry) -> *mut Self {
        unsafe { entry.byte_sub(offset_of!(Self, wake)).cast() }
    }

    pub(crate) fn begin(
        &self,
        context: &KernelContext<'_, PORT_RANK>,
        deadline: Deadline,
        phase: Phase,
    ) {
        debug_assert!(matches!(self.phase.get(), Phase::Idle));
        self.cpu.set(Some(context.cpu().logical_id));
        self.deadline.set(deadline);
        self.phase.set(phase);
    }

    pub(crate) fn sequence(&self) -> u64 {
        match self.phase.get() {
            Phase::Calling { token, .. } | Phase::CallingRecord { token } => token,
            Phase::Sending { sequence, .. } => sequence,
            _ => unreachable!("PORT SENDER QUEUE CONTAINS AN INVALID WAIT"),
        }
    }

    pub(crate) fn check_reply_authority(&self) -> Result<(), StatusCode> {
        // Access to the authority stays under the Port lock.
        unsafe { &*self.reply_lineage.as_ptr() }.check_live()
    }

    pub(super) fn fault_for_reply(&self) -> Result<Notice, StatusCode> {
        let notice = self.fault.get().ok_or(StatusCode::FAULT_CLOSED)?;
        // The Port lock pins the delivered wait. Its Thread holds Task
        // membership until the wait has been completed or cancelled.
        if let Some(task) = self.fault_task.get()
            && unsafe { task.as_ref() }.load(Ordering::Acquire) != TaskState::Open as u8
        {
            return Err(StatusCode::FAULT_CLOSED);
        }
        self.check_reply_authority()?;
        Ok(notice)
    }

    pub(crate) fn timeout_status(&self) -> StatusCode {
        if matches!(self.phase.get(), Phase::Delivered(..)) {
            StatusCode::REPLY_TIMEOUT
        } else {
            StatusCode::TIMED_OUT
        }
    }

    pub(crate) fn revoked(&self) -> bool {
        self.revoked.load(Ordering::Acquire)
    }

    pub(crate) fn transfer_use(&self, position: usize) -> Option<&LiveUse> {
        // The active Thread retains the record containing this array.
        unsafe { self.transfer_uses?.as_ref() }.get(position)
    }

    /// The Port lock or the submitting Thread owns the payload. The caller
    /// keeps the Port alive until all the registrations are removed.
    pub(crate) unsafe fn take_transfers<const RANK: u8>(
        &self,
        context: &mut KernelContext<'_, RANK>,
    ) -> IpcTransfers<'a, 'ipl> {
        let transfers = self
            .transfers
            .replace([const { None }; MESSAGE_TRANSFERS_MAX]);
        for (position, transfer) in transfers.iter().enumerate() {
            if let Some(transfer) = transfer
                && let Some(entry) = self.transfer_use(position)
            {
                unsafe { transfer.lineage().unregister_use(context, entry) };
            }
        }
        transfers
    }
}

intrusive_adapter!(pub(crate) Waits<'a, 'ipl> = UnsafeRef<Wait<'a, 'ipl>>: Wait<'a, 'ipl> { link => LinkedListAtomicLink });
intrusive_adapter!(pub(crate) Calls<'a, 'ipl> = UnsafeRef<Wait<'a, 'ipl>>: Wait<'a, 'ipl> { reply_link => RBTreeAtomicLink });

impl<'key, 'a, 'ipl> KeyAdapter<'key> for Calls<'a, 'ipl> {
    type Key = u64;

    fn get_key(&self, wait: &'key Wait<'a, 'ipl>) -> u64 {
        match wait.phase.get() {
            Phase::Delivered(token) => token,
            _ => unreachable!("REPLY TREE CONTAINS AN UNDELIVERED CALL"),
        }
    }
}

intrusive_adapter!(pub(crate) Signals = UnsafeRef<PendingSignal>: PendingSignal { link => LinkedListAtomicLink });
