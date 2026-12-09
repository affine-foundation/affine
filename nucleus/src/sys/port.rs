// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

mod lend;
mod types;

pub(super) use lend::{LendEnd, LendTarget, LendWake};
use types::Buffered;
pub(crate) use types::{
    CallPayload, Calls, Deadline, Delivery, Message, Phase, Request, ResultWords, Signals, Wait,
    Waits,
};

use super::{
    fault::Notice,
    objects::{IpcTransfers, release_ipc_transfers},
    signal::PendingSignal,
    syscall::CallError,
};
use crate::{
    hal::zarch::cpu::{
        clock::{TimingFacilities, TodTicks, timer::TimerInterrupt},
        inventory::CPUS,
    },
    libk::object_ref::ObjectRef,
    mm::pool::{Pool, PoolError},
    mm::{
        dat::{LeafCommit, PublishedLeaf},
        frames::FrameAllocator,
        lineage::{Lineage, PublishedUse, RetainedLineage},
    },
    sync::{KernelContext, QSpinLock},
};
use affine_uf::{status::StatusCode, syscall::PORT_CAPACITY_MAX};
use core::ptr::NonNull;
use heapless::Deque;
use intrusive_collections::{LinkedList, RBTree, UnsafeRef};

const PORT_RANK: u8 = 4;

#[derive(Clone, Copy)]
pub(super) enum Admission {
    Synchronous,
    Scheduled,
}

pub type PortRef<'a, 'ipl> = ObjectRef<'a, 'ipl, Port<'a, 'ipl>>;

/// Exclusive authority for one delivered call. It lives either in the
/// receiving Thread or in one CSpace slot.
pub(crate) struct Reply<'a, 'ipl> {
    pub port: PortRef<'a, 'ipl>,
    pub token: u64,
}

impl Reply<'_, '_> {
    pub fn send(
        &self,
        context: &mut KernelContext<'_>,
        words: [u64; 3],
        timing: &TimingFacilities,
    ) -> Result<(), CallError> {
        self.port
            .get()
            .state
            .try_with(context, |state, held| {
                state.complete_call(held, self.token, Ok(Delivery::Reply(words)), timing)
            })
            .ok_or(CallError::Contended)?
            .map_err(CallError::from)
    }

    pub fn release(self, context: &mut KernelContext<'_>) {
        self.port.release(context, |_, _| {});
    }

    pub fn abandon(self, context: &mut KernelContext<'_>) {
        let timing = TimingFacilities::detect(&context.cpu().facilities);
        let _ = self
            .port
            .get()
            .reply(context, self.token, Err(StatusCode::SERVER_GONE), &timing);
        self.release(context);
    }
}

mod state;
pub(crate) use state::State;
pub(crate) use types::RecordReceive;

pub struct Port<'a, 'ipl> {
    incarnation: u64,
    state: QSpinLock<State<'a, 'ipl>, PORT_RANK>,
}

impl<'a, 'ipl> Port<'a, 'ipl> {
    pub fn allocate(
        context: &mut KernelContext<'_>,
        pool: &Pool<'a, 'ipl>,
        can_receive: bool,
        capacity: usize,
    ) -> Result<PortRef<'a, 'ipl>, PoolError> {
        let incarnation = pool.new_incarnation(context)?;
        ObjectRef::new(context, pool, Self::new(incarnation, can_receive, capacity))
            .map_err(|(error, _)| error)
    }

    pub(super) const fn new(incarnation: u64, can_receive: bool, capacity: usize) -> Self {
        Self {
            incarnation,
            state: QSpinLock::new(State {
                callers: LinkedList::new(Waits::NEW),
                receivers: LinkedList::new(Waits::NEW),
                delivered: RBTree::new(Calls::NEW),
                last_sequence: 0,
                capacity,
                buffered: Deque::new(),
                receive_caps: can_receive as usize,
                signals: LinkedList::new(Signals::NEW),
                prefer_signal: false,
            }),
        }
    }

    pub(super) fn has_receivers<const RANK: u8>(
        &self,
        context: &mut KernelContext<'_, RANK>,
    ) -> bool {
        self.state
            .with(context, |state, _| !state.receivers.is_empty())
    }

    pub(super) fn can_receive<const RANK: u8>(
        &self,
        context: &mut KernelContext<'_, RANK>,
    ) -> bool {
        self.state.with(context, |state, _| state.receive_caps != 0)
    }

    /// The index lookup must have retained the owner of this exact queue.
    pub(crate) unsafe fn revoke_wait(
        &self,
        context: &mut KernelContext<'_>,
        frames: &crate::mm::frames::FrameAllocator<'_>,
        descendant: core::num::NonZeroU64,
        entry: usize,
    ) -> bool {
        self.state.with(context, |state, held| {
            let owner = frames
                .with_wait(held, descendant, entry, |target| {
                    // The index pins the embedded Wait. The Port lock prevents
                    // completion, cancellation or reuse until unlink finishes.
                    let (crate::mm::lineage::PublishedUse::PortWait(_, wait)
                    | crate::mm::lineage::PublishedUse::SignalWait(_, wait)) = target
                    else {
                        return None;
                    };
                    let wait = wait.cast::<Wait<'a, 'ipl>>();
                    let phase = unsafe { wait.as_ref() }.phase.get();
                    if matches!(phase, Phase::Idle) {
                        unsafe { wait.as_ref() }
                            .revoked
                            .store(true, core::sync::atomic::Ordering::Release);
                        return None;
                    }
                    Some((wait, phase))
                })
                .flatten();
            match owner {
                Some((_, Phase::Delivered(token))) => {
                    state.end_delivery(held, token, Err(StatusCode::CAP_REVOKED))
                }
                Some((_, Phase::Complete(_))) | None => false,
                Some((wait, phase)) => {
                    let wait = unsafe { state.unlink(wait.as_ptr(), phase) };
                    wake(held, wait, Err(StatusCode::CAP_REVOKED));
                    true
                }
            }
        })
    }

    pub(super) fn rearm_signal(&self, context: &mut KernelContext<'_, 2>) {
        while self.state.with(context, |state, held| {
            let Some(receiver) = state.receivers.pop_front() else {
                return false;
            };
            wake(held, receiver, Err(StatusCode::REARMED));
            true
        }) {}
    }

    pub const fn incarnation(&self) -> u64 {
        self.incarnation
    }

    pub(super) fn add_receive_cap(&self, context: &mut KernelContext<'_>) {
        self.state.with(context, |state, _| {
            // Each receive capability owns one of the Port's bounded references.
            state.receive_caps += 1;
        });
    }

    pub(super) fn close_receive_cap<const HELD: u8>(
        &self,
        context: &mut KernelContext<'_, HELD>,
    ) -> bool {
        self.state.with(context, |state, _| {
            state.receive_caps -= 1;
            if state.receive_caps == 0 {
                state.buffered.clear();
            }
            state.receive_caps == 0
        })
    }

    pub(super) fn drain_closed_sender<const HELD: u8>(
        &self,
        context: &mut KernelContext<'_, HELD>,
    ) -> bool {
        self.state.with(context, |state, held| {
            if state.receive_caps != 0 {
                return false;
            }
            let Some(wait) = state.callers.pop_front() else {
                return false;
            };
            let timing = TimingFacilities::detect(&held.cpu().facilities);
            let status = if wait.fault.get().is_some() {
                StatusCode::HANDLER_UNAVAILABLE
            } else if wait.deadline.get().check(&timing) == Ok(true) {
                StatusCode::TIMED_OUT
            } else {
                StatusCode::PEER_CLOSED
            };
            wake(held, wait, Err(status));
            true
        })
    }

    // An empty step pruned one expired peer. The next attempt rechecks
    // the timer before it can commit a send, receive, or reply.
    fn admit<T, const RANK: u8>(
        &self,
        context: &mut KernelContext<'_, RANK>,
        admission: Admission,
        mut step: impl for<'scope> FnMut(
            &'scope mut State<'a, 'ipl>,
            &mut KernelContext<'scope, PORT_RANK>,
        ) -> Result<Option<T>, StatusCode>,
    ) -> Result<T, CallError> {
        loop {
            let result = match admission {
                Admission::Synchronous => self.state.with(context, &mut step),
                Admission::Scheduled => {
                    if TimerInterrupt::store_cpu_timer() <= 0 {
                        return Err(CallError::SliceExpired);
                    }
                    self.state
                        .try_with(context, &mut step)
                        .ok_or(CallError::Contended)?
                }
            };
            if let Some(value) = result? {
                return Ok(value);
            }
        }
    }

    /// The caller owns the idle wait storage until it is linked. It retains
    /// this Port and the storage until it finishes or cancels the wait.
    /// A faulting caller retains the Task containing its phase for that
    /// same interval.
    pub(super) unsafe fn submit(
        &self,
        context: &mut KernelContext<'_>,
        wait: *mut Wait<'a, 'ipl>,
        request: Request<'_>,
        deadline: Deadline,
        timing: &TimingFacilities,
        admission: Admission,
    ) -> Result<bool, CallError> {
        self.admit(context, admission, |state, held| {
            if unsafe { &*wait }.revoked() {
                return Err(StatusCode::CAP_REVOKED);
            }
            if deadline.check(timing)? {
                return Err(StatusCode::TIMED_OUT);
            }
            if state.receive_caps == 0 {
                return Err(match request {
                    Request::Call { .. } | Request::CallRecord { .. } | Request::Send(_) => {
                        StatusCode::PEER_CLOSED
                    }
                    Request::Fault { .. } => StatusCode::HANDLER_UNAVAILABLE,
                });
            }
            if prune_expired(&mut state.receivers, held, timing)? {
                return Ok(None);
            }
            if let Request::Send(message) = request {
                if let Some(receiver) = state.receivers.pop_front() {
                    state.prefer_signal = true;
                    wake(held, receiver, Ok(Delivery::Message(message)));
                    return Ok(Some(false));
                }
                if state.capacity != 0 {
                    if state.buffered.len() == state.capacity {
                        return Err(StatusCode::QUEUE_FULL);
                    }
                    let sequence = state.next_sequence()?;
                    state
                        .buffered
                        .push_back(Buffered { sequence, message })
                        .unwrap_or_else(|_| unreachable!("PORT BUFFER EXCEEDS ITS CAPACITY"));
                    return Ok(Some(false));
                }
                let sequence = state.next_sequence()?;
                let wait = unsafe { UnsafeRef::from_raw(wait) };
                wait.begin(held, deadline, Phase::Sending { sequence, message });
                state.callers.push_back(wait);
                return Ok(Some(true));
            }
            let token = state.next_sequence()?;
            let wait = unsafe { UnsafeRef::from_raw(wait) };
            match request {
                Request::Call { badge, .. } | Request::CallRecord { badge } => {
                    wait.badge.set(badge)
                }
                Request::Fault { notice, task_phase } => {
                    wait.fault.set(Some(notice));
                    wait.fault_task.set(task_phase.map(NonNull::from));
                }
                Request::Send(_) => unreachable!(),
            }
            if let Some(receiver) = state.receivers.pop_front() {
                wait.begin(held, deadline, Phase::Delivered(token));
                state.delivered.insert(wait);
                state.prefer_signal = true;
                wake(held, receiver, Ok(request.delivery(token)));
            } else {
                let words = match request {
                    Request::Call { words, .. } => words,
                    Request::CallRecord { .. } => {
                        wait.begin(held, deadline, Phase::CallingRecord { token });
                        state.callers.push_back(wait);
                        return Ok(Some(true));
                    }
                    Request::Fault { .. } => [0; 3],
                    Request::Send(_) => unreachable!(),
                };
                wait.begin(held, deadline, Phase::Calling { token, words });
                state.callers.push_back(wait);
            }
            Ok(Some(true))
        })
    }

    /// The wait has the same ownership contract as Port::submit.
    pub(super) unsafe fn receive<const RANK: u8>(
        &self,
        context: &mut KernelContext<'_, RANK>,
        wait: *mut Wait<'a, 'ipl>,
        deadline: Deadline,
        timing: &TimingFacilities,
        admission: Admission,
    ) -> Result<Option<Delivery>, CallError> {
        self.admit(context, admission, |state, held| {
            if unsafe { &*wait }.revoked() {
                return Err(StatusCode::CAP_REVOKED);
            }
            if deadline.check(timing)? {
                return Err(StatusCode::TIMED_OUT);
            }
            if !state.prepare_receive(held, timing)? {
                return Ok(None);
            }
            Ok(Some(unsafe { state.receive(held, wait, deadline) }))
        })
    }

    /// The receiver owns an idle wait, holds READ on this Port, and has the
    /// regular reply token for this same Port.
    pub(super) unsafe fn reply_receive(
        &self,
        context: &mut KernelContext<'_>,
        wait: *mut Wait<'a, 'ipl>,
        token: u64,
        words: [u64; 3],
        timing: &TimingFacilities,
    ) -> Result<Option<Delivery>, CallError> {
        self.admit(context, Admission::Scheduled, |state, held| {
            if unsafe { &*wait }.revoked() {
                return Err(StatusCode::CAP_REVOKED);
            }
            // Finish clock-dependent receive checks before consuming the
            // reply. After commit the receive can complete or queue.
            if !state.prepare_receive(held, timing)? {
                return Ok(None);
            }
            state.complete_call(held, token, Ok(Delivery::Reply(words)), timing)?;
            Ok(Some(unsafe {
                state.receive(held, wait, Deadline::Infinite)
            }))
        })
    }

    /// The entry belongs to this Port and stays pinned through final detach.
    pub(super) unsafe fn raise_signal<const RANK: u8>(
        &self,
        context: &mut KernelContext<'_, RANK>,
        signal: &PendingSignal,
        bits: u64,
        timing: &TimingFacilities,
    ) {
        loop {
            let published = self.state.with(context, |state, held| {
                if signal.link.is_linked() {
                    signal.add(bits);
                    return true;
                }
                if let Some(receiver) = state.receivers.front().get() {
                    let result = receiver.deadline.get().check(timing);
                    let receiver = state.receivers.pop_front().unwrap();
                    match result {
                        Ok(false) => {
                            signal.add(bits);
                            let (badge, bits) = signal.take();
                            state.prefer_signal = false;
                            wake(held, receiver, Ok(Delivery::Signal { badge, bits }));
                            return true;
                        }
                        Ok(true) => wake(held, receiver, Err(StatusCode::TIMED_OUT)),
                        Err(error) => wake(held, receiver, Err(error)),
                    }
                    return false;
                }
                signal.add(bits);
                // Signal finalization detaches the entry before freeing it.
                state
                    .signals
                    .push_back(unsafe { UnsafeRef::from_raw(signal) });
                true
            });
            if published {
                return;
            }
        }
    }

    /// The Signal lock associates this entry with this Port.
    pub(super) unsafe fn clear_signal<const RANK: u8>(
        &self,
        context: &mut KernelContext<'_, RANK>,
        signal: &PendingSignal,
        mask: u64,
    ) -> u64 {
        self.state.with(context, |state, _| {
            let (cleared, remaining) = signal.clear(mask);
            if remaining == 0 && signal.link.is_linked() {
                unsafe { state.signals.cursor_mut_from_ptr(signal) }
                    .remove()
                    .unwrap();
            }
            cleared
        })
    }

    pub(super) fn attach_reply_authority(
        port: &PortRef<'a, 'ipl>,
        context: &mut KernelContext<'_>,
        token: u64,
        lineage: Lineage<'a, 'ipl>,
    ) -> Result<(), StatusCode> {
        let mut authority = Some(lineage);
        let result = port.get().state.with(context, |state, held| {
            let mut caller = state.delivered.find_mut(&token);
            let Some(wait) = caller.get() else {
                return Ok(());
            };
            let lineage = authority.as_ref().unwrap();
            if lineage.descendant_identity().is_none() {
                return Ok(());
            }
            let address = NonNull::from(wait).cast::<Wait<'static, 'static>>();
            let result = unsafe {
                lineage.register_use(
                    held,
                    &wait.reply_use,
                    PublishedUse::Reply(port.published_address(), address),
                )
            };
            if let Err(status) = result {
                wake(held, caller.remove().unwrap(), Err(status));
                return Err(status);
            }
            wait.reply_lineage
                .set(authority.take().unwrap().into_retained());
            Ok(())
        });
        if let Some(authority) = authority {
            authority.release(context);
        }
        result
    }

    pub(super) fn commit_record(
        port: &PortRef<'a, 'ipl>,
        context: &mut KernelContext<'_>,
        frames: &FrameAllocator<'ipl>,
        token: u64,
        timing: &TimingFacilities,
        authority: &mut Option<Lineage<'a, 'ipl>>,
        transfers: &mut IpcTransfers<'a, 'ipl>,
        publish: impl FnOnce(&mut IpcTransfers<'a, 'ipl>),
    ) -> Result<(), StatusCode> {
        port.get().state.with(context, |state, held| {
            let caller = state.delivered.find(&token);
            let wait = caller.get().ok_or(StatusCode::CALL_CANCELLED)?;
            if wait.lend_result.get().is_some() || wait.deadline.get().check(timing)? {
                return Err(StatusCode::CALL_CANCELLED);
            }

            let lineage = authority
                .as_ref()
                .expect("RECORD DELIVERY OWNS REPLY AUTHORITY");
            let derived = lineage.descendant_identity().is_some();
            let target = PublishedUse::Reply(port.published_address(), NonNull::from(wait).cast());
            // The Port lock pins the wait and serializes reply use with
            // cancellation. The index lock orders slot installation and
            // the reply use against every lineage barrier.
            unsafe {
                frames.commit_ipc_transfers(
                    held,
                    transfers,
                    (lineage, &wait.reply_use, target),
                    publish,
                )?;
            }
            if derived {
                wait.reply_lineage
                    .set(authority.take().unwrap().into_retained());
            }
            Ok(())
        })
    }

    pub(super) fn begin_lend(
        &self,
        context: &mut KernelContext<'_>,
        token: u64,
        timing: &TimingFacilities,
        target: LendTarget<'a, 'ipl>,
    ) -> Result<(), StatusCode> {
        let mut target = Some(target);
        let result = self.state.with(context, |state, _| {
            let caller = state.delivered.find(&token);
            let wait = caller.get().ok_or(StatusCode::CALL_CANCELLED)?;
            if wait.deadline.get().check(timing)? {
                return Err(StatusCode::CALL_CANCELLED);
            }
            wait.lend.set(target.take());
            Ok(())
        });
        if let Some(target) = target {
            target.release(context);
        }
        result
    }

    /// The use index points to a caller on this Port and retains the Port.
    pub(crate) unsafe fn revoke_reply(
        &self,
        context: &mut KernelContext<'_>,
        frames: &FrameAllocator<'_>,
        descendant: core::num::NonZeroU64,
        entry: usize,
    ) -> bool {
        let authority = self.state.with(context, |state, held| {
            let wait = frames
                .with_wait(held, descendant, entry, |target| {
                    let PublishedUse::Reply(_, wait) = target else {
                        return None;
                    };
                    Some(wait.cast::<Wait<'a, 'ipl>>())
                })
                .flatten()?;
            // Unregister and release both require the same Port lock.
            let node = unsafe { wait.as_ref() };
            if let Phase::Delivered(token) = node.phase.get() {
                state.end_delivery(held, token, Err(StatusCode::CAP_REVOKED));
                if node.lend_result.get().is_some() {
                    return None;
                }
            }
            Some(Self::take_reply_authority(held, frames, node))
        });
        if let Some(authority) = authority {
            unsafe { frames.release_lineage(context, authority) };
            true
        } else {
            false
        }
    }

    fn take_reply_authority(
        context: &mut KernelContext<'_, PORT_RANK>,
        frames: &FrameAllocator<'_>,
        wait: &Wait<'a, 'ipl>,
    ) -> RetainedLineage {
        let authority = wait.reply_lineage.replace(RetainedLineage::empty());
        if authority.descendant_identity().is_some() {
            unsafe { frames.unregister_live_uses(context, core::slice::from_ref(&wait.reply_use)) };
        }
        authority
    }

    pub(super) fn reply(
        &self,
        context: &mut KernelContext<'_>,
        token: u64,
        result: ResultWords,
        timing: &TimingFacilities,
    ) -> Result<(), StatusCode> {
        self.state.with(context, |state, held| {
            state.complete_call(held, token, result, timing)
        })
    }

    pub(super) fn revoke_lend(&self, context: &mut KernelContext<'_>, token: u64) {
        self.state.with(context, |state, held| {
            state.end_delivery(held, token, Err(StatusCode::CAP_REVOKED));
        });
    }

    pub(super) fn finish_lend(&self, context: &mut KernelContext<'_>, token: u64) {
        self.state.with(context, |state, held| {
            let mut cursor = state.delivered.find_mut(&token);
            if let Some(result) = cursor.get().and_then(|wait| wait.lend_result.take()) {
                wake(held, cursor.remove().unwrap(), result);
            }
        });
    }

    pub(crate) fn take_call_record(
        &self,
        context: &mut KernelContext<'_>,
        token: u64,
    ) -> Result<CallPayload<'a, 'ipl>, StatusCode> {
        self.state.with(context, |state, held| {
            let caller = state.delivered.find(&token);
            let wait = caller.get().ok_or(StatusCode::CALL_CANCELLED)?;
            if wait.lend_result.get().is_some() {
                return Err(StatusCode::CALL_CANCELLED);
            }
            wait.check_reply_authority()?;
            if !matches!(wait.phase.get(), Phase::Delivered(_)) {
                return Err(StatusCode::CALL_CANCELLED);
            }
            let message = wait
                .message
                .replace(None)
                .ok_or(StatusCode::INVALID_ARGUMENT)?;
            Ok(CallPayload {
                message,
                badge: wait.badge.get(),
                transfers: unsafe { wait.take_transfers(held) },
            })
        })
    }

    pub(super) fn call_badge(
        &self,
        context: &mut KernelContext<'_>,
        token: u64,
        timing: &TimingFacilities,
    ) -> Result<u64, CallError> {
        self.state
            .try_with(context, |state, _| {
                let caller = state.delivered.find(&token);
                let wait = caller.get().ok_or(StatusCode::CALL_CANCELLED)?;
                wait.check_reply_authority()?;
                if wait.fault.get().is_some() {
                    return Err(StatusCode::REPLY_CLOSED.into());
                }
                if wait.deadline.get().check(timing)? {
                    return Err(StatusCode::CALL_CANCELLED.into());
                }
                Ok(wait.badge.get())
            })
            .ok_or(CallError::Contended)?
    }

    pub(super) fn inspect_fault(
        &self,
        context: &mut KernelContext<'_>,
        token: u64,
    ) -> Result<Notice, CallError> {
        self.state
            .try_with(context, |state, _| {
                let caller = state.delivered.find(&token);
                let wait = caller.get().ok_or(StatusCode::FAULT_CLOSED)?;
                Ok(wait.fault_for_reply()?)
            })
            .ok_or(CallError::Contended)?
    }

    pub(super) fn resolve_fault(
        &self,
        context: &mut KernelContext<'_>,
        frames: &FrameAllocator<'_>,
        token: u64,
        action: u64,
        edits: [u64; 3],
    ) -> Result<(), CallError> {
        self.state
            .try_with(context, |state, held| {
                let mut caller = state.delivered.find_mut(&token);
                let wait = caller.get().ok_or(StatusCode::FAULT_CLOSED)?;
                let resolution = frames
                    .try_publication_barrier(held, || {
                        wait.fault_for_reply()?.resolve(action, edits)
                    })
                    .ok_or(CallError::Contended)??;
                wake(
                    held,
                    caller.remove().unwrap(),
                    Ok(Delivery::FaultReply(resolution)),
                );
                Ok(())
            })
            .ok_or(CallError::Contended)?
    }

    pub(super) fn resolve_mapped_fault<const HELD: u8>(
        &self,
        context: &mut KernelContext<'_, HELD>,
        token: u64,
        notice: Notice,
        leaf: LeafCommit<'_, 'a, 'ipl>,
        authorize: impl FnOnce() -> Result<(), StatusCode>,
    ) -> Result<PublishedLeaf, CallError> {
        self.state
            .try_with(context, |state, held| {
                let mut caller = state.delivered.find_mut(&token);
                let wait = caller.get().ok_or(StatusCode::FAULT_CLOSED)?;
                if wait.fault.get() != Some(notice) {
                    return Err(StatusCode::FAULT_CLOSED.into());
                }
                let resolution = notice.resolve(affine_uf::fault::RETRY, [0; 3])?;
                let published = leaf.publish_if(held, || {
                    wait.fault_for_reply()?;
                    authorize().map_err(CallError::from)
                })?;
                wake(
                    held,
                    caller.remove().unwrap(),
                    Ok(Delivery::FaultReply(resolution)),
                );
                Ok(published)
            })
            .ok_or(CallError::Contended)?
    }

    /// The owning CPU has verified the generation of this parked wait.
    pub unsafe fn interrupt(
        &self,
        context: &mut KernelContext<'_>,
        wait: *mut Wait<'a, 'ipl>,
        timing: &TimingFacilities,
    ) -> Result<(), StatusCode> {
        self.state.with(context, |state, held| {
            let node = unsafe { &*wait };
            let phase = node.phase.get();
            if matches!(phase, Phase::Idle | Phase::Complete(_)) || node.lend_result.get().is_some()
            {
                return Err(StatusCode::NOT_QUIESCENT);
            }
            let expired = node.deadline.get().check(timing)?;
            let result = if expired {
                node.timeout_status()
            } else {
                StatusCode::CANCELLED
            };
            if let Phase::Delivered(token) = phase {
                state.end_delivery(held, token, Err(result));
            } else {
                let owner = unsafe { state.unlink(wait, phase) };
                wake(held, owner, Err(result));
            }
            if expired {
                Err(StatusCode::NOT_QUIESCENT)
            } else {
                Ok(())
            }
        })
    }

    /// The owning CPU read now at or beyond this wait's recorded deadline.
    pub unsafe fn expire(
        &self,
        context: &mut KernelContext<'_>,
        wait: *mut Wait<'a, 'ipl>,
        now: TodTicks,
    ) {
        self.state.with(context, |state, held| {
            let node = unsafe { &*wait };
            let phase = node.phase.get();
            if !matches!(phase, Phase::Idle | Phase::Complete(_))
                && node.lend_result.get().is_none()
            {
                debug_assert!(node.deadline.get().expired(now));
                let result = node.timeout_status();
                if let Phase::Delivered(token) = phase {
                    state.end_delivery(held, token, Err(result));
                } else {
                    let owner = unsafe { state.unlink(wait, phase) };
                    wake(held, owner, Err(result));
                }
            }
        });
    }

    /// The owning CPU has removed this wait from its wake inbox and still
    /// owns the Thread storage.
    pub(super) unsafe fn finish(
        &self,
        context: &mut KernelContext<'_>,
        wait: *mut Wait<'a, 'ipl>,
        frames: &FrameAllocator<'_>,
    ) -> ResultWords {
        let (result, authority, transfers) = self.state.with(context, |_, held| {
            let wait = unsafe { &*wait };
            let Phase::Complete(result) = wait.phase.replace(Phase::Idle) else {
                unreachable!("PORT WAKE WITHOUT A RESULT");
            };
            wait.fault.set(None);
            wait.fault_task.set(None);
            wait.message.set(None);
            (
                result,
                Self::take_reply_authority(held, frames, wait),
                unsafe { wait.take_transfers(held) },
            )
        });
        unsafe { frames.release_lineage(context, authority) };
        release_ipc_transfers(context, transfers);
        result
    }

    /// The owning CPU is retiring the Thread while its wait is active.
    pub unsafe fn cancel(
        &self,
        context: &mut KernelContext<'_>,
        wait: *mut Wait<'a, 'ipl>,
        frames: &FrameAllocator<'_>,
    ) -> bool {
        let cancelled = self.state.with(context, |state, held| {
            let node = unsafe { &*wait };
            match node.phase.get() {
                Phase::Delivered(_) if node.lend_result.get().is_some() => return None,
                Phase::Delivered(token) if unsafe { &*node.lend.as_ptr() }.is_some() => {
                    state.end_delivery(held, token, Err(StatusCode::CANCELLED));
                    return None;
                }
                phase @ (Phase::Calling { .. }
                | Phase::CallingRecord { .. }
                | Phase::Sending { .. }
                | Phase::Receiving
                | Phase::Delivered(..)) => {
                    unsafe { state.unlink(wait, phase) };
                }
                Phase::Complete(result) => {
                    unsafe { held.cpu().wakes.remove(held, &raw mut (*wait).wake) };
                    // Delivery committed, but the receiver died before it
                    // could take the reply record out of its wake result.
                    if let Some(token) = result.ok().and_then(Delivery::token) {
                        let timing = TimingFacilities::detect(&held.cpu().facilities);
                        let _ =
                            state.complete_call(held, token, Err(StatusCode::SERVER_GONE), &timing);
                    }
                }
                Phase::Idle => unreachable!("CANCELLATION WITHOUT AN ACTIVE PORT WAIT"),
            }
            node.fault.set(None);
            node.fault_task.set(None);
            node.message.set(None);
            node.phase.set(Phase::Idle);
            Some((Self::take_reply_authority(held, frames, node), unsafe {
                node.take_transfers(held)
            }))
        });
        let Some((authority, transfers)) = cancelled else {
            return false;
        };
        unsafe { frames.release_lineage(context, authority) };
        release_ipc_transfers(context, transfers);
        true
    }
}

// A failed clock sample leaves the queue unchanged. Release the Port lock
// between expired records so another CPU can finish its own wait.
fn prune_expired<'a, 'ipl>(
    queue: &mut LinkedList<Waits<'a, 'ipl>>,
    context: &mut KernelContext<'_, PORT_RANK>,
    timing: &TimingFacilities,
) -> Result<bool, StatusCode> {
    let Some(wait) = queue.front().get() else {
        return Ok(false);
    };
    if !wait.deadline.get().check(timing)? {
        return Ok(false);
    }
    wake(
        context,
        queue.pop_front().unwrap(),
        Err(StatusCode::TIMED_OUT),
    );
    Ok(true)
}

fn wake<'a, 'ipl>(
    context: &mut KernelContext<'_, PORT_RANK>,
    wait: UnsafeRef<Wait<'a, 'ipl>>,
    result: ResultWords,
) {
    wait.phase.set(Phase::Complete(result));
    let cpu = CPUS.online(wait.cpu.get().unwrap()).unwrap();
    let wait = UnsafeRef::into_raw(wait);
    unsafe { cpu.wakes.push(context, cpu, &raw mut (*wait).wake) };
}
