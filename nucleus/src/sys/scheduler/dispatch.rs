// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

use super::{
    Continuation, Deadline, Dispatch, Error, PendingUnmap, QUANTUM, Queue, Scheduler, Thread,
    ThreadOwner, ThreadStorage, UnmapWork,
};
use crate::{
    hal::zarch::cpu::{
        clock::{
            MONOTONIC_CLOCK, TimingFacilities, TodTicks,
            timer::{DispatchTimer, TimerInterrupt},
        },
        interrupt, irq,
        program_call::ProgramCall,
        user::{self, Event, UnmapTarget},
    },
    sync::KernelContext,
    sys::{device, objects::PublishedThread, syscall},
};
use affine_uf::{
    status::StatusCode,
    thread::{ThreadExit, ThreadState},
};
use core::pin::Pin;
use intrusive_collections::UnsafeRef;

impl<'a, 'ipl> Scheduler<'a, 'ipl> {
    pub fn wait_idle(&self, context: &KernelContext<'_>) {
        irq::with_disabled(|| {
            if !self.incoming()
                && !device::pending(context)
                && !context.cpu().wakes.pending()
                && context.cpu().signal_timers.deadline() == u64::MAX
            {
                interrupt::wait_for_scheduler_interrupt(context);
            }
        });
    }

    pub fn step(
        &mut self,
        context: &mut KernelContext<'_>,
        timing: &TimingFacilities,
    ) -> Result<Option<Dispatch>, Error> {
        if self.cpu != context.cpu().logical_id {
            return Err(Error::WrongCpu);
        }
        loop {
            self.service_inbox(context, timing);
            let task_close_progressed = self.service_task_close(context, timing);
            let retirement_pending = if !self.retirement_pending() {
                false
            } else {
                let pending = self.service_retirements(context);
                // The batch released its locks. Deliver pending interrupts
                // before sampling deadlines and choosing the next Thread.
                unsafe { irq::with_async_enabled(|| {}) };
                pending
            };
            let lineage_pending = self.resources.frames.reclaim_lineage_batch(context);
            let revocation_pending = self.resources.frames.service_revocation(context);
            let service_now = MONOTONIC_CLOCK
                .elapsed_ticks(timing)
                .map_err(Error::Clock)?
                .0;
            self.devices.service(context, timing, service_now);
            // Device completion and fencing can consume time. Base CPU slices
            // and other absolute deadlines on a sample taken after that work.
            let now = MONOTONIC_CLOCK
                .elapsed_ticks(timing)
                .map_err(Error::Clock)?
                .0;
            let signal_timers = &context.cpu().signal_timers;
            let signal_deadline = signal_timers.deadline();
            let port_deadline = self.next_port_deadline();
            if signal_deadline <= now {
                signal_timers.fire(context, self.resources.frames, TodTicks(now), timing);
                continue;
            }
            if port_deadline.is_some_and(|deadline| deadline <= now) {
                self.expire_port_waits(context, TodTicks(now));
                self.finish_waits(context);
                continue;
            }
            if context.cpu().wakes.pending() {
                self.finish_waits(context);
                continue;
            }
            let mut replenished = false;
            loop {
                let mut first = self.waiting.front_mut();
                if first
                    .get()
                    .is_none_or(|thread| thread.budget.eligible_at() > now)
                {
                    break;
                }
                let thread = first.remove().unwrap();
                thread.publish_snapshot(context, ThreadState::Runnable);
                self.enqueue(thread, false);
                replenished = true;
            }
            if replenished {
                // Ready work may have accumulated while unlinking the batch.
                // Base the slice on a fresh sample and admit any newly due peers.
                continue;
            }
            let next_deadline = self
                .waiting
                .front()
                .get()
                .map_or(u64::MAX, |thread| thread.budget.eligible_at())
                .min(port_deadline.unwrap_or(u64::MAX))
                .min(self.devices.deadline().unwrap_or(u64::MAX))
                .min(signal_deadline);
            let until_deadline = next_deadline.saturating_sub(now);
            if until_deadline == 0 {
                continue;
            }
            if let Some(thread) = self.dequeue() {
                if let Some(dispatch) =
                    self.run_thread(context, now, thread, timing, until_deadline)?
                {
                    return Ok(Some(dispatch));
                }
                continue;
            }
            if lineage_pending || retirement_pending || task_close_progressed {
                continue;
            }
            let mut delay = (next_deadline != u64::MAX).then_some(until_deadline);
            if revocation_pending
                || self.resources.frames.task_closes.pending()
                || self.controls_outstanding != 0
                || !self.port_waiters.is_empty()
                || !self.futex_waiters.is_empty()
                || self.faults_outstanding != 0
            {
                // A bounded periodic wakeup recovers a reply whose external
                // call failed. Normal completion wakes the CPU by SIGP.
                const REPLY_POLL: TodTicks = TodTicks::from_ns_ceil(1_000_000).unwrap();
                delay = Some(delay.map_or(REPLY_POLL.0, |delay| delay.min(REPLY_POLL.0)));
            }
            let Some(delay) = delay else {
                return Ok(None);
            };
            irq::with_disabled(|| {
                if self.incoming()
                    || device::pending(context)
                    || context.cpu().wakes.pending()
                    || signal_timers.deadline() < signal_deadline
                {
                    return Ok(());
                }
                TimerInterrupt::wait_scheduler(context, TodTicks(delay.min(i64::MAX as u64)))
                    .map_err(Error::IdleTimer)
            })?;
        }
    }

    fn run_thread(
        &mut self,
        context: &mut KernelContext<'_>,
        now: u64,
        thread: ThreadOwner<'a, 'ipl>,
        timing: &TimingFacilities,
        until_deadline: u64,
    ) -> Result<Option<Dispatch>, Error> {
        // The dequeued owner is sole. Its stable address outlives dispatch.
        let thread = unsafe { UnsafeRef::into_raw(Pin::into_inner_unchecked(thread)) };
        let task = unsafe { &mut *thread };
        task.queue.set(Queue::Detached);
        if task.domain.is_closing() {
            unsafe { self.release(context, thread, ThreadExit::Killed) };
            return Ok(None);
        }
        task.budget.replenish(now);
        let quota_remaining = task.budget.available();
        let slice = quota_remaining
            .min(task.turn)
            .min(until_deadline)
            .min(task.budget.deadline() - now);
        if slice == 0 {
            task.publish_snapshot(context, ThreadState::BudgetDeferred);
            self.defer(unsafe { Pin::new_unchecked(UnsafeRef::from_raw(thread)) });
            return Ok(None);
        }
        let continuing_operation = task.continuation.is_some();
        let outcome = DispatchTimer::measure(context.cpu(), TodTicks(slice), |timer| {
            #[cfg(feature = "ipl-tests")]
            let _measurement = continuing_operation.then(|| {
                crate::ipl_tests::budget_timing::Continuation::enter(context.cpu().logical_id)
            });
            if matches!(task.continuation, Some(Continuation::Unmap(_))) {
                return Ok(task.continue_unmap(context, timer));
            }
            if continuing_operation {
                task.continue_capability(context, timer);
                return Ok(Event::Yield);
            }
            let registers = core::ptr::from_mut(&mut task.registers);
            let art = core::ptr::from_mut(&mut task.art);
            // The optional linkage lives beside the ART tables. Active SVC
            // code can update the ART tables but does not move that linkage.
            let linkage = unsafe { (*art).program_call() };
            let run = syscall::with_user_art(
                context,
                task.domain.resources().space.get(),
                linkage.map(ProgramCall::callee),
                core::ptr::from_ref(&task.domain.resources().objects),
                art,
                task.identity.as_ref().map(PublishedThread::from_ref),
                || unsafe { user::Context::run_raw(registers, timer, art, linkage) },
            )
            .map_err(Error::Activation)?
            .map_err(Error::Dispatch)?;
            if let Event::SpaceUnmap { handle, target } = run.event {
                match task
                    .domain
                    .resources()
                    .objects
                    .access()
                    .managed_space(handle)
                    .and_then(|space| match target {
                        UnmapTarget::Single(address) => Ok(UnmapWork::Single(address)),
                        UnmapTarget::Range(range) => space
                            .begin_unmap(range)
                            .map(UnmapWork::Range)
                            .map_err(StatusCode::from),
                    })
                {
                    Ok(work) => {
                        task.continuation = Some(Continuation::Unmap(PendingUnmap { handle, work }));
                    }
                    Err(status) => task.registers.syscall_return(status, [0; 3]),
                }
                return Ok(Event::Interrupted);
            }
            if let Event::Capability { handle, close } = run.event {
                task.begin_capability(context, handle, close);
                return Ok(Event::Yield);
            }
            if let Event::Device { handle, operation } = run.event {
                let space = Thread::primary_space(&task.domain.resources().space, &task.art);
                let request = device::Request {
                    objects: task.domain.resources().objects.access(),
                    space,
                    handle,
                    operation,
                };
                match self.devices.request(context, timing, request) {
                    Ok(values) => task.registers.syscall_return(StatusCode::OK, values),
                    Err(status) => task.registers.syscall_return(status, [0; 3]),
                }
                return Ok(Event::Interrupted);
            }
            if let Event::Port { handle, operation } = run.event {
                let wait = unsafe { ThreadStorage::wait_address(thread) };
                let event = match unsafe { task.port(context, wait, handle, operation, timing) } {
                    Ok(None) => run.event,
                    Ok(Some(delivery)) => {
                        task.return_port(Ok(delivery));
                        Event::Interrupted
                    }
                    Err(status) => {
                        task.return_port(Err(status));
                        Event::Interrupted
                    }
                };
                return Ok(event);
            }
            if let Event::FutexWait {
                handle,
                offset,
                expected,
            } = run.event
            {
                let wait = unsafe { ThreadStorage::futex_address(thread) };
                let event =
                    match unsafe { task.futex_wait(context, wait, handle, offset, expected) } {
                        Ok(()) => run.event,
                        Err(status) => {
                            task.registers.syscall_return(status, [0; 3]);
                            Event::Interrupted
                        }
                    };
                return Ok(event);
            }
            let Event::ThreadControl { handle, operation } = run.event else {
                return Ok(run.event);
            };
            let (status, values) = match self.control(
                context,
                &task.domain.resources().objects,
                thread,
                handle,
                operation,
                timing,
            ) {
                Ok(Some(values)) => (StatusCode::OK, values),
                Ok(None) => return Ok(run.event),
                Err(status) => (status, [0; 3]),
            };
            task.registers.syscall_return(status, values);
            Ok(Event::Interrupted)
        })
        .map_err(Error::DispatchTimer)
        .and_then(|(event, consumed)| event.map(|event| (event, consumed)));
        let (event, consumed) = match outcome {
            Ok(outcome) => outcome,
            Err(error) => {
                self.enqueue(
                    unsafe { Pin::new_unchecked(UnsafeRef::from_raw(thread)) },
                    true,
                );
                return Err(error);
            }
        };
        if continuing_operation {
            // Revocation can wait on a device interrupt. Admit pending
            // asynchronous interruptions between kernel continuation slices.
            unsafe { irq::with_async_enabled(|| {}) };
        }
        task.budget.charge(consumed);
        task.turn = task.turn.saturating_sub(consumed);
        let exhausted = task.budget.available() == 0;
        let mut dispatch = Dispatch {
            thread: task.incarnation,
            event,
            exhausted,
            fault_status: None,
            #[cfg(feature = "ipl-tests")]
            budget: super::BudgetSample {
                start: TodTicks(now),
                remaining: TodTicks(quota_remaining),
                overshoot: TodTicks(consumed.saturating_sub(quota_remaining)),
            },
            #[cfg(feature = "ipl-tests")]
            continuation_charge: continuing_operation.then_some(TodTicks(consumed)),
        };
        match event {
            Event::Port { .. } => {
                task.queue.set(Queue::WaitingForPort);
                if exhausted || task.turn == 0 {
                    task.turn = QUANTUM.0;
                }
                if matches!(task.deadline, Deadline::At(_)) {
                    // Both lists borrow different links in the stable control
                    // page. The owning CPU unlinks both before mutating Thread.
                    self.deadlines
                        .insert(unsafe { Pin::new_unchecked(UnsafeRef::from_raw(thread)) });
                }
                task.publish_snapshot(context, ThreadState::WaitingForPort);
                self.port_waiters
                    .push_back(unsafe { Pin::new_unchecked(UnsafeRef::from_raw(thread)) });
            }
            Event::FutexWait { .. } => {
                task.queue.set(Queue::WaitingForFutex);
                if exhausted || task.turn == 0 {
                    task.turn = QUANTUM.0;
                }
                task.publish_snapshot(context, ThreadState::WaitingForFutex);
                self.futex_waiters
                    .push_back(unsafe { Pin::new_unchecked(UnsafeRef::from_raw(thread)) });
            }
            Event::ThreadControl { .. } => {
                task.queue.set(Queue::WaitingForControl);
                if exhausted || task.turn == 0 {
                    task.turn = QUANTUM.0;
                }
                task.publish_snapshot(context, ThreadState::WaitingForControl);
                self.controls_outstanding += 1;
                self.control_waiters
                    .push_back(unsafe { Pin::new_unchecked(UnsafeRef::from_raw(thread)) });
            }
            Event::Exit(code) => unsafe { self.release(context, thread, ThreadExit::Exited(code)) },
            Event::Fault(fault) => {
                task.queue.set(Queue::Faulted);
                if exhausted || task.turn == 0 {
                    task.turn = QUANTUM.0;
                }
                #[cfg(feature = "ipl-tests")]
                {
                    task.last_fault = Some((fault.interruption, fault.saved_address));
                }
                task.publish_snapshot(context, ThreadState::Faulted);
                let wait = unsafe { ThreadStorage::wait_address(thread) };
                let status = unsafe { task.call_fault(context, wait, fault, timing) }
                    .err()
                    .unwrap_or(StatusCode::WOULD_BLOCK);
                if status == StatusCode::WOULD_BLOCK {
                    self.faults_outstanding += 1;
                } else {
                    task.publish_fault(context, status);
                }
                dispatch.fault_status = Some(status);
                self.faulted
                    .push_back(unsafe { Pin::new_unchecked(UnsafeRef::from_raw(thread)) });
            }
            _ => {
                let round_robin = task.turn == 0 || exhausted || event == Event::Yield;
                if round_robin {
                    task.turn = QUANTUM.0;
                }
                task.publish_snapshot(
                    context,
                    if exhausted {
                        ThreadState::BudgetDeferred
                    } else {
                        ThreadState::Runnable
                    },
                );
                let owner = unsafe { Pin::new_unchecked(UnsafeRef::from_raw(thread)) };
                if exhausted {
                    self.defer(owner);
                } else {
                    self.enqueue(owner, !round_robin);
                }
            }
        }
        Ok(Some(dispatch))
    }
}
