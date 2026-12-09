// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

use super::{
    Continuation, ControlPhase, ControlRequest, ControlRequests, Queue, Scheduler, Thread,
    ThreadStorage,
};
use crate::{
    hal::zarch::cpu::percpu::PerCpu,
    mm::frames::FrameRun,
    sync::KernelContext,
    sys::{
        objects::{CSpaceGrowth, ObjectRetirement, RetirementProgress, ThreadRef, UnstartedRetirement},
        task::TaskMember,
    },
};
use affine_uf::{
    status::StatusCode,
    thread::{ThreadExit, ThreadState},
};
use core::{marker::PhantomPinned, pin::Pin, ptr, sync::atomic::Ordering};
use intrusive_collections::{LinkedList, LinkedListLink, UnsafeRef, intrusive_adapter};

pub(in crate::sys) const RETIREMENT_BATCH: u64 = 16;

pub(super) struct Retirement<'a, 'ipl> {
    link: LinkedListLink,
    close: Option<ObjectRetirement<'a, 'ipl>>,
    growth: Option<CSpaceGrowth<'a, 'ipl>>,
    work: ObjectRetirement<'a, 'ipl>,
    control: FrameRun<'a, 'ipl>,
    request: Option<*mut ControlRequest<'a, 'ipl>>,
    identity: Option<ThreadRef<'a, 'ipl>>,
    member: Option<TaskMember<'a, 'ipl>>,
    incarnation: u64,
    outcome: ThreadExit,
    kill_requests: LinkedList<ControlRequests<'a, 'ipl>>,
    _pinned: PhantomPinned,
}

intrusive_adapter!(pub(super) Retirements<'a, 'ipl> =
    Pin<UnsafeRef<Retirement<'a, 'ipl>>>: Retirement<'a, 'ipl> { link => LinkedListLink });

impl<'a, 'ipl> Scheduler<'a, 'ipl> {
    /// The Thread is detached and no CPU still references its execution domain.
    pub(super) unsafe fn release(
        &mut self,
        context: &mut KernelContext<'_>,
        thread: *mut Thread<'a, 'ipl>,
        outcome: ThreadExit,
    ) {
        let request = unsafe { ControlRequest::address(thread) };
        let wait = unsafe { ThreadStorage::wait_address(thread) };
        unsafe {
            (*thread).publish_snapshot(context, ThreadState::Closing);
            if (*thread).port_wait.is_some() {
                assert!(
                    (*thread).cancel_port_wait(context, wait, self.resources.frames),
                    "THREAD RETIRED BEFORE LEND CLEANUP"
                );
                if (*thread).queue.get() == Queue::Faulted {
                    self.faults_outstanding -= 1;
                }
            }
            if let Some(identity) = &(*thread).identity {
                identity
                    .get()
                    .active
                    .store(ptr::null_mut(), Ordering::Release);
            }
            (*thread).art.detach_all(context);
        }
        let Thread {
            continuation,
            queue,
            futex_region,
            reply,
            domain,
            control,
            art,
            budget,
            identity,
            incarnation,
            kill_requests,
            ..
        } = unsafe { thread.read() };
        let mut growth = None;
        let close = match continuation {
            Some(Continuation::Close(work, _)) => Some(work),
            Some(Continuation::Revoke { work, .. }) => {
                work.orphan(context);
                None
            }
            Some(Continuation::CSpaceGrowth(pending)) => {
                growth = pending.into_reservation();
                None
            }
            Some(Continuation::CSpaceCreate(pending)) => pending.into_retirement(),
            Some(Continuation::Unmap(pending)) => pending.into_retirement(),
            Some(Continuation::SpaceEdit(pending)) => pending.into_retirement(),
            Some(
                Continuation::Call(_)
                | Continuation::Capability { .. }
                | Continuation::CloseHandle(_),
            )
            | None => None,
        };
        if let Some((region, lineage)) = futex_region {
            unsafe {
                let wait = ThreadStorage::futex_address(thread);
                region.get().futexes.cancel(context, wait);
                lineage.unregister_use(context, &(*wait).revocation);
            };
            region.release(context, |_, _| {});
            lineage.release(context);
        }
        if let Some(reply) = reply {
            reply.abandon(context);
        }
        budget.release(context);
        unsafe { art.release(context) };
        if matches!(
            queue.get(),
            Queue::WaitingForControl | Queue::StoppedForControl
        ) {
            // The outbound request can complete while the control page
            // belongs to the retirement queue.
            unsafe { &*request }
                .state
                .with(context, |state, _| state.abandoned = true);
        }
        if let Some(identity) = &identity {
            identity.get().close_fault(context);
        }
        let mut work = ObjectRetirement::new();
        let member = domain.retire(&mut work);

        self.enqueue_retirement(Retirement {
            link: LinkedListLink::new(),
            close,
            growth,
            work,
            control,
            request: Some(request),
            identity,
            member,
            incarnation,
            outcome,
            kill_requests,
            _pinned: PhantomPinned,
        });
    }

    pub(super) fn retire_unstarted(
        &mut self,
        context: &mut KernelContext<'_>,
        identity: ThreadRef<'a, 'ipl>,
        retirement: UnstartedRetirement<'a, 'ipl>,
        caller: Option<(&'static PerCpu, *mut Thread<'a, 'ipl>)>,
    ) {
        let mut kill_requests = LinkedList::new(ControlRequests::NEW);
        if let Some((cpu, caller)) = caller {
            // The caller parks before the next retirement step can reply.
            let request = unsafe { ControlRequest::address(caller) };
            unsafe { &*request }.state.with(context, |state, _| {
                assert!(matches!(state.phase, ControlPhase::Idle));
                state.phase = ControlPhase::Running { sender: cpu };
            });
            kill_requests.push_back(unsafe { UnsafeRef::from_raw(request) });
        }
        let UnstartedRetirement { control, work, member } = retirement;
        self.enqueue_retirement(Retirement {
            link: LinkedListLink::new(),
            close: None,
            growth: None,
            work,
            control,
            request: None,
            incarnation: identity.get().incarnation,
            identity: Some(identity),
            member,
            outcome: ThreadExit::Killed,
            kill_requests,
            _pinned: PhantomPinned,
        });
    }

    fn enqueue_retirement(&mut self, retirement: Retirement<'a, 'ipl>) {
        const {
            assert!(size_of::<Retirement<'_, '_>>() <= size_of::<Thread<'_, '_>>());
            assert!(align_of::<Retirement<'_, '_>>() <= align_of::<Thread<'_, '_>>());
        }
        // The reserved page is exclusive. Reuse the Thread's storage and
        // preserve its adjacent ControlRequest if it was ever started.
        let record = retirement.control.virtual_range().start().get() as *mut Retirement<'a, 'ipl>;
        unsafe {
            record.write(retirement);
            self.retirements
                .push_back(Pin::new_unchecked(UnsafeRef::from_raw(record)));
        }
    }

    pub(super) fn retirement_pending(&self) -> bool {
        !self.retirements.is_empty() || !self.retired_kills.is_empty()
    }

    pub(super) fn service_retirements(&mut self, context: &mut KernelContext<'_>) -> bool {
        if !self.retired_kills.is_empty() {
            for _ in 0..RETIREMENT_BATCH {
                let Some(request) = self.retired_kills.pop_front() else {
                    break;
                };
                self.answer_control(context, request, StatusCode::OK);
            }
            return self.retirement_pending();
        }
        let Some(owner) = self.retirements.pop_front() else {
            return false;
        };
        let record = unsafe { UnsafeRef::into_raw(Pin::into_inner_unchecked(owner)) };
        // The local scheduler owns the record for the complete batch.
        let retirement = unsafe { &mut *record };
        let mut waiting = false;
        for _ in 0..RETIREMENT_BATCH {
            if let Some(growth) = &mut retirement.growth {
                if growth.discard(context) {
                    retirement.growth = None;
                }
                continue;
            }
            if let Some(close) = &mut retirement.close {
                match close.step(context) {
                    RetirementProgress::Pending => {}
                    RetirementProgress::Contended => {
                        waiting = true;
                        break;
                    }
                    RetirementProgress::Invalidated => break,
                    RetirementProgress::Complete => retirement.close = None,
                }
                continue;
            }
            match retirement.work.step(context) {
                RetirementProgress::Pending => {}
                RetirementProgress::Contended => {
                    waiting = true;
                    break;
                }
                RetirementProgress::Invalidated => break,
                RetirementProgress::Complete => {
                    self.finish_retirement(context, unsafe { record.read() });
                    return self.retirement_pending();
                }
            }
        }
        self.retirements
            .push_back(unsafe { Pin::new_unchecked(UnsafeRef::from_raw(record)) });
        !waiting
    }

    fn finish_retirement(
        &mut self,
        context: &mut KernelContext<'_>,
        retirement: Retirement<'a, 'ipl>,
    ) {
        let mut control = Some(retirement.control);
        if let Some(request) = retirement.request {
            unsafe { &*request }.state.with(context, |state, _| {
                if !matches!(state.phase, ControlPhase::Idle) {
                    assert!(state.abandoned);
                    state.retired = control.take();
                }
            });
        }
        if let Some(control) = control {
            unsafe { control.release(context) };
        }
        if let Some(identity) = retirement.identity {
            if let Some(inbox) = self.local_inbox {
                inbox.incoming.with(context, |_, held| {
                    identity.get().publish_exit(held, retirement.outcome);
                    if let Some(member) = retirement.member {
                        member.finish(held, identity.get());
                    }
                    identity.release(held, |_, _| {});
                });
            } else {
                identity.get().publish_exit(context, retirement.outcome);
                if let Some(member) = retirement.member {
                    member.finish(context, identity.get());
                }
                identity.release(context, |_, _| {});
            }
        }
        self.retired_kills
            .cursor_mut()
            .splice_before(retirement.kill_requests);
        if self.local_inbox.is_some()
            && let ThreadExit::Exited(code) = retirement.outcome
        {
            crate::sys::logging::log!(AFNSYEX016I, retirement.incarnation, code);
        }
    }
}
