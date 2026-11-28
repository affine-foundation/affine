// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

use super::*;
use intrusive_collections::rbtree::CursorMut;

pub(crate) struct State<'a, 'ipl> {
    pub(super) callers: LinkedList<Waits<'a, 'ipl>>,
    pub(super) receivers: LinkedList<Waits<'a, 'ipl>>,
    pub(super) delivered: RBTree<Calls<'a, 'ipl>>,
    pub(super) last_sequence: u64,
    pub(super) capacity: usize,
    pub(super) buffered: Deque<Buffered, PORT_CAPACITY_MAX>,
    pub(super) receive_caps: usize,
    pub(super) signals: LinkedList<Signals>,
    pub(super) prefer_signal: bool,
}

impl<'a, 'ipl> State<'a, 'ipl> {
    /// The wait is active on this Port. Its links are owned by the Port lock.
    pub(super) unsafe fn unlink(
        &mut self,
        wait: *mut Wait<'a, 'ipl>,
        phase: Phase,
    ) -> UnsafeRef<Wait<'a, 'ipl>> {
        unsafe {
            match phase {
                Phase::Calling { .. } | Phase::CallingRecord { .. } | Phase::Sending { .. } => {
                    self.callers.cursor_mut_from_ptr(wait).remove()
                }
                Phase::Receiving => self.receivers.cursor_mut_from_ptr(wait).remove(),
                Phase::Delivered(..) => self.delivered.cursor_mut_from_ptr(wait).remove(),
                _ => unreachable!("PORT WAIT HAS NO ACTIVE LINK"),
            }
            .unwrap()
        }
    }

    pub(super) fn signal_ready(&self) -> bool {
        !self.signals.is_empty()
            && (self.prefer_signal || (self.callers.is_empty() && self.buffered.is_empty()))
    }

    pub(super) fn buffered_first(&self) -> bool {
        self.buffered.front().is_some_and(|message| {
            self.callers
                .front()
                .get()
                .is_none_or(|wait| message.sequence < wait.sequence())
        })
    }

    pub(super) fn next_sequence(&mut self) -> Result<u64, StatusCode> {
        let sequence = self
            .last_sequence
            .checked_add(1)
            .ok_or(StatusCode::LIMIT_EXCEEDED)?;
        self.last_sequence = sequence;
        Ok(sequence)
    }

    pub(super) fn prepare_receive(
        &mut self,
        context: &mut KernelContext<'_, PORT_RANK>,
        timing: &TimingFacilities,
    ) -> Result<bool, StatusCode> {
        Ok(self.signal_ready()
            || self.buffered_first()
            || !prune_expired(&mut self.callers, context, timing)?)
    }

    /// The receive was prepared under this lock and the wait is idle and pinned.
    pub(super) unsafe fn receive(
        &mut self,
        context: &mut KernelContext<'_, PORT_RANK>,
        wait: *mut Wait<'a, 'ipl>,
        deadline: Deadline,
    ) -> Option<Delivery> {
        if self.signal_ready() {
            let (badge, bits) = self.signals.pop_front().unwrap().take();
            self.prefer_signal = false;
            return Some(Delivery::Signal { badge, bits });
        }
        if self.buffered_first() {
            self.prefer_signal = true;
            return Some(Delivery::Message(
                self.buffered.pop_front().unwrap().message,
            ));
        }
        if let Some(caller) = self.callers.pop_front() {
            self.prefer_signal = true;
            return Some(match caller.phase.get() {
                Phase::Calling { token, words } => {
                    let request = caller.fault.get().map_or(
                        Request::Call {
                            words,
                            badge: caller.badge.get(),
                        },
                        Request::Fault,
                    );
                    caller.phase.set(Phase::Delivered(token));
                    self.delivered.insert(caller);
                    request.delivery(token)
                }
                Phase::CallingRecord { token } => {
                    caller.phase.set(Phase::Delivered(token));
                    self.delivered.insert(caller);
                    Delivery::CallRecord { token }
                }
                Phase::Sending { message, .. } => {
                    wake(context, caller, Ok(Delivery::Reply([0; 3])));
                    Delivery::Message(message)
                }
                _ => unreachable!("PORT SENDER QUEUE CONTAINS AN INVALID WAIT"),
            });
        }
        let wait = unsafe { UnsafeRef::from_raw(wait) };
        wait.begin(context, deadline, Phase::Receiving);
        self.receivers.push_back(wait);
        None
    }

    pub(super) fn complete_call(
        &mut self,
        context: &mut KernelContext<'_, PORT_RANK>,
        token: u64,
        result: ResultWords,
        timing: &TimingFacilities,
    ) -> Result<(), StatusCode> {
        let cursor = self.delivered.find_mut(&token);
        let caller = cursor.get().ok_or(StatusCode::CALL_CANCELLED)?;
        if caller.lend_result.get().is_some() {
            return Err(StatusCode::CALL_CANCELLED);
        }
        caller.check_reply_authority()?;
        if caller.fault.get().is_some() {
            if result != Err(StatusCode::SERVER_GONE) {
                return Err(StatusCode::REPLY_CLOSED);
            }
            Self::end_call(cursor, context, token, Err(StatusCode::HANDLER_UNAVAILABLE));
            return Ok(());
        }
        let expired = caller.deadline.get().check(timing);
        let expired = match expired {
            Ok(expired) => expired,
            Err(_) if result == Err(StatusCode::SERVER_GONE) => false,
            Err(error) => return Err(error),
        };
        if expired {
            Self::end_call(cursor, context, token, Err(StatusCode::REPLY_TIMEOUT));
            Err(StatusCode::CALL_CANCELLED)
        } else {
            Self::end_call(cursor, context, token, result);
            Ok(())
        }
    }

    pub(super) fn end_delivery(
        &mut self,
        context: &mut KernelContext<'_, PORT_RANK>,
        token: u64,
        result: ResultWords,
    ) -> bool {
        Self::end_call(self.delivered.find_mut(&token), context, token, result)
    }

    fn end_call(
        mut cursor: CursorMut<'_, Calls<'a, 'ipl>>,
        context: &mut KernelContext<'_, PORT_RANK>,
        token: u64,
        result: ResultWords,
    ) -> bool {
        let Some(caller) = cursor.get() else {
            return false;
        };
        if caller.lend_result.get().is_some() {
            return false;
        }
        if let Some(lend) = caller.lend.take() {
            caller.lend_result.set(Some(result));
            lend.queue(context, token);
        } else {
            wake(context, cursor.remove().unwrap(), result);
        }
        true
    }
}
