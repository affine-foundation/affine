// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

use super::{Continuation, RETIREMENT_BATCH, Thread};
use crate::{
    hal::zarch::cpu::{clock::timer::DispatchTimer, user::Event},
    mm::lineage::{REVOCATION_BATCH, Revocation, RevocationStep},
    sync::KernelContext,
    sys::objects::RetirementProgress,
};
use affine_uf::{object::Handle, status::StatusCode};

impl<'a, 'ipl> Thread<'a, 'ipl> {
    pub(super) fn begin_capability(
        &mut self,
        context: &mut KernelContext<'_>,
        handle: Handle,
        close: bool,
    ) -> Event {
        let next = {
            let Some(mut objects) = self.domain.resources().objects.try_access() else {
                self.continuation = Some(Continuation::Capability { handle, close });
                return Event::RetryContended;
            };
            match objects.revoke(context, handle, close) {
                Ok(Some(work)) => Ok(Some(Continuation::Revoke {
                    work,
                    close: close.then_some(handle),
                })),
                Ok(None) if close => objects
                    .begin_close(context, handle)
                    .map(|work| work.map(|work| Continuation::Close(work, StatusCode::OK))),
                Ok(None) => Ok(None),
                Err(StatusCode::BUSY) => {
                    self.continuation = Some(Continuation::Capability { handle, close });
                    return Event::RetryContended;
                }
                Err(status) => Err(status),
            }
        };
        self.set_capability_result(next);
        Event::Yield
    }

    pub(super) fn continue_capability(
        &mut self,
        context: &mut KernelContext<'_>,
        timer: &DispatchTimer<'_>,
    ) -> Event {
        let next = match self.continuation.as_mut().unwrap() {
            Continuation::Capability { handle, close } => {
                let (handle, close) = (*handle, *close);
                return self.begin_capability(context, handle, close);
            }
            Continuation::CloseHandle(handle) => {
                let Some(mut objects) = self.domain.resources().objects.try_access() else {
                    return Event::RetryContended;
                };
                objects.begin_close(context, *handle)
                    .map(|work| work.map(|work| Continuation::Close(work, StatusCode::OK)))
            }
            Continuation::Revoke { work, close } => {
                match continue_revocation(context, timer, work) {
                    RevocationStep::Pending => return Event::RetryContended,
                    RevocationStep::Progress => return Event::Yield,
                    RevocationStep::Complete => {}
                }
                match *close {
                    Some(handle) => Ok(Some(Continuation::CloseHandle(handle))),
                    None => Ok(None),
                }
            }
            Continuation::Close(work, status) => {
                for _ in 0..RETIREMENT_BATCH {
                    match work.step(context) {
                        RetirementProgress::Complete => {
                            let status = *status;
                            self.continuation = None;
                            self.registers.syscall_return(status, [0; 3]);
                            return Event::Yield;
                        }
                        RetirementProgress::Contended => return Event::RetryContended,
                        RetirementProgress::Invalidated => break,
                        RetirementProgress::Pending => {}
                    }
                    if timer.expired() {
                        break;
                    }
                }
                return Event::Yield;
            }
            Continuation::Unmap(_)
            | Continuation::SpaceEdit(_)
            | Continuation::Call(_)
            | Continuation::CSpaceGrowth(_)
            | Continuation::CSpaceCreate(_) => {
                unreachable!("CONTINUATION IS HANDLED BY DISPATCH")
            }
        };
        self.set_capability_result(next);
        Event::Yield
    }

    fn set_capability_result(
        &mut self,
        result: Result<Option<Continuation<'a, 'ipl>>, StatusCode>,
    ) {
        self.continuation = match result {
            Ok(Some(work)) => Some(work),
            Ok(None) => {
                self.registers.syscall_return(StatusCode::OK, [0; 3]);
                None
            }
            Err(status) => {
                self.registers.syscall_return(status, [0; 3]);
                None
            }
        };
    }
}

fn continue_revocation(
    context: &mut KernelContext<'_>,
    timer: &DispatchTimer<'_>,
    work: &Revocation<'_, '_>,
) -> RevocationStep {
    for _ in 0..REVOCATION_BATCH {
        let step = {
            #[cfg(feature = "ipl-tests")]
            let _probe = crate::ipl_tests::budget_timing::Probe::start(
                context.cpu().logical_id,
                crate::ipl_tests::budget_timing::Phase::RevocationStep,
            );
            work.step(context)
        };
        match step {
            RevocationStep::Progress => {}
            step => return step,
        }
        if timer.expired() {
            break;
        }
    }
    RevocationStep::Progress
}
