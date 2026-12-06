// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

use super::{Continuation, RETIREMENT_BATCH, Thread};
use crate::{
    hal::zarch::cpu::clock::timer::DispatchTimer,
    mm::lineage::{REVOCATION_BATCH, Revocation, RevocationStep},
    sync::KernelContext,
    sys::objects::RetirementProgress,
};
use affine_abi::{object::Handle, status::StatusCode};

impl<'a, 'ipl> Thread<'a, 'ipl> {
    pub(super) fn begin_capability(
        &mut self,
        context: &mut KernelContext<'_>,
        handle: Handle,
        close: bool,
    ) {
        let next = {
            let mut objects = self.domain.resources().objects.access();
            match objects.revoke(context, handle, close) {
                Ok(Some(work)) => Ok(Some(Continuation::Revoke {
                    work,
                    close: close.then_some(handle),
                })),
                Ok(None) if close => objects
                    .begin_close(context, handle)
                    .map(|work| work.map(Continuation::Close)),
                Ok(None) => Ok(None),
                Err(status) => Err(status),
            }
        };
        self.set_capability_result(next);
    }

    pub(super) fn continue_capability(
        &mut self,
        context: &mut KernelContext<'_>,
        timer: &DispatchTimer<'_>,
    ) {
        let next = match self.continuation.as_mut().unwrap() {
            Continuation::Revoke { work, close } => {
                if !continue_revocation(context, timer, work) {
                    return;
                }
                match *close {
                    Some(handle) => self
                        .domain
                        .resources()
                        .objects
                        .access()
                        .begin_close(context, handle)
                        .map(|work| work.map(Continuation::Close)),
                    None => Ok(None),
                }
            }
            Continuation::Close(work) => {
                for _ in 0..RETIREMENT_BATCH {
                    match work.step(context) {
                        RetirementProgress::Complete => {
                            self.set_capability_result(Ok(None));
                            return;
                        }
                        RetirementProgress::Invalidated => break,
                        RetirementProgress::Pending => {}
                    }
                    if timer.expired() {
                        break;
                    }
                }
                return;
            }
            Continuation::Unmap(_) => unreachable!("UNMAP IS HANDLED BY DISPATCH"),
        };
        self.set_capability_result(next);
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
) -> bool {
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
            RevocationStep::Pending => break,
            RevocationStep::Complete => return true,
        }
        if timer.expired() {
            break;
        }
    }
    false
}
