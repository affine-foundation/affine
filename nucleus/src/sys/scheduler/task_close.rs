// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

use super::{Inbox, RETIREMENT_BATCH, Scheduler};
use crate::{
    hal::zarch::cpu::{
        clock::TimingFacilities, inventory::CPUS, percpu::PerCpu, user::ThreadOperation,
    },
    sync::KernelContext,
    sys::{
        objects::{RetirementProgress, ThreadRef},
        task::{CloseQueue, CloseStep, SharedTask},
    },
};
use core::sync::atomic::Ordering;
use intrusive_collections::UnsafeRef;

impl<'a, 'ipl> Scheduler<'a, 'ipl> {
    pub(super) fn service_task_close(
        &mut self,
        context: &mut KernelContext<'_>,
        timing: &TimingFacilities,
    ) -> bool {
        for _ in 0..RETIREMENT_BATCH {
            let Some(record) = self.task_kills.pop_front() else {
                break;
            };
            let thread = unsafe { ThreadRef::from_raw(UnsafeRef::into_raw(record)) };
            self.kill_task_member(context, thread, timing);
        }
        let local_pending = !self.task_kills.is_empty();
        let Some(task) = CloseQueue::pop(self.resources.frames, context) else {
            return local_pending;
        };
        let mut retirement = task.get().take_retirement(context);
        let mut progressed = false;
        for _ in 0..RETIREMENT_BATCH {
            if let Some(work) = &mut retirement {
                match work.step(context) {
                    RetirementProgress::Contended => break,
                    RetirementProgress::Pending => {
                        progressed = true;
                        continue;
                    }
                    RetirementProgress::Invalidated => {
                        progressed = true;
                        break;
                    }
                    RetirementProgress::Complete => {
                        SharedTask::complete(task, context);
                        return true;
                    }
                }
            }
            match task.get().next(context) {
                CloseStep::Waiting => break,
                CloseStep::Resources(resources) => {
                    retirement = Some(resources.into_retirement());
                    progressed = true;
                }
                CloseStep::Member(thread) => {
                    if let Err(thread) = self.close_member(context, thread, timing) {
                        task.get().retry(context, thread);
                        break;
                    }
                    progressed = true;
                }
            }
        }
        if let Some(retirement) = retirement {
            task.get().save_retirement(context, retirement);
        }
        CloseQueue::push(context, task);
        progressed || local_pending
    }

    fn close_member(
        &mut self,
        context: &mut KernelContext<'_>,
        thread: ThreadRef<'a, 'ipl>,
        timing: &TimingFacilities,
    ) -> Result<(), ThreadRef<'a, 'ipl>> {
        if let Some(retired) = thread.get().retire_before_start(context) {
            self.retire_unstarted(context, thread, retired, None);
            return Ok(());
        }
        if thread.get().exit_info(context).is_ok() {
            thread.release(context, |_, _| {});
            return Ok(());
        }
        let cpu = thread
            .get()
            .cpu(context)
            .expect("ADMITTED TASK MEMBER WITHOUT A CPU");
        let Some(target) = CPUS.online(cpu) else {
            return Err(thread);
        };
        if let Some(inbox) = (self.locate_inbox)(target) {
            // Remote start takes this same inbox lock across configuration
            // transfer and queue insertion. Its owner drains starts first.
            inbox.close_member(context, target, thread)
        } else {
            assert_eq!(cpu, self.cpu);
            self.kill_task_member(context, thread, timing);
            Ok(())
        }
    }

    pub(super) fn kill_task_member(
        &mut self,
        context: &mut KernelContext<'_>,
        thread: ThreadRef<'a, 'ipl>,
        timing: &TimingFacilities,
    ) {
        let target = thread.get().active.load(Ordering::Acquire);
        if !target.is_null() && !unsafe { self.defer_port_kill(context, target, &mut None) } {
            // A concurrent individual kill may already own the retirement.
            let _ = self.apply_control(context, target, ThreadOperation::Kill, timing, &mut None);
        }
        thread.release(context, |_, _| {});
    }
}

impl<'a, 'ipl> Inbox<'a, 'ipl> {
    fn close_member(
        &self,
        context: &mut KernelContext<'_>,
        cpu: &PerCpu,
        thread: ThreadRef<'a, 'ipl>,
    ) -> Result<(), ThreadRef<'a, 'ipl>> {
        self.incoming.with(context, |incoming, _| {
            if let Err(error) = self.notify(cpu) {
                crate::sys::logging::log!(error);
                return Err(thread);
            }
            incoming
                .work
                .task_kills
                .push_back(unsafe { UnsafeRef::from_raw(thread.into_raw()) });
            Ok(())
        })
    }
}
