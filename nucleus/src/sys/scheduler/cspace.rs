// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

use super::{Continuation, Thread};
use crate::{
    hal::zarch::cpu::{clock::timer::DispatchTimer, user::Event},
    sync::KernelContext,
    sys::{
        objects::{CSpaceCreation, CSpaceGrowth, ObjectRetirement, OwnedCSpace},
        syscall::CallError,
    },
};
use affine_uf::{object::Handle, status::StatusCode};

const GROWTH_BATCH: usize = 16;

pub(super) struct PendingGrowth<'a, 'ipl> {
    handle: Handle,
    target: u32,
    phase: Phase<'a, 'ipl>,
}

enum Phase<'a, 'ipl> {
    Begin,
    Reserve(CSpaceGrowth<'a, 'ipl>),
    Publish(CSpaceGrowth<'a, 'ipl>),
    Discard(CSpaceGrowth<'a, 'ipl>, Result<(), StatusCode>),
}

pub(super) struct PendingCreate<'a, 'ipl> {
    request: CSpaceCreation,
    state: Creation<'a, 'ipl>,
}

enum Creation<'a, 'ipl> {
    Begin,
    Fill(OwnedCSpace<'a, 'ipl>),
    Publish(Option<OwnedCSpace<'a, 'ipl>>),
}

impl<'a, 'ipl> PendingCreate<'a, 'ipl> {
    pub(super) fn new(request: CSpaceCreation) -> Self {
        Self {
            request,
            state: Creation::Begin,
        }
    }

    pub(super) fn into_retirement(self) -> Option<ObjectRetirement<'a, 'ipl>> {
        match self.state {
            Creation::Begin => None,
            Creation::Fill(draft) => Some(ObjectRetirement::discard_cspace(draft)),
            Creation::Publish(draft) => draft.map(ObjectRetirement::discard_cspace),
        }
    }
}

impl<'a, 'ipl> Thread<'a, 'ipl> {
    pub(super) fn continue_cspace_create(
        &mut self,
        context: &mut KernelContext<'_>,
        timer: &DispatchTimer<'_>,
    ) -> Event {
        let Some(Continuation::CSpaceCreate(pending)) = &mut self.continuation else {
            unreachable!("CSPACE CREATION CONTINUATION REQUIRED");
        };
        let objects = &self.domain.resources().objects;
        let request = pending.request;
        let result = match &mut pending.state {
            Creation::Begin => {
                let Some(access) = objects.try_access() else {
                    return Event::RetryContended;
                };
                match access.prepare_cspace(context, request) {
                    Ok(draft) => {
                        pending.state = Creation::Fill(draft);
                        return Event::Yield;
                    }
                    Err(status) => Err(status),
                }
            }
            Creation::Fill(draft) => {
                for _ in 0..GROWTH_BATCH {
                    if timer.expired() {
                        break;
                    }
                    let result = draft.grow_initial(context, request.size.initial);
                    if result == Ok(false) {
                        continue;
                    }
                    let Creation::Fill(draft) =
                        core::mem::replace(&mut pending.state, Creation::Begin)
                    else {
                        unreachable!()
                    };
                    match result {
                        Ok(_) => pending.state = Creation::Publish(Some(draft)),
                        Err(status) => {
                            self.continuation = Some(Continuation::Close(
                                ObjectRetirement::discard_cspace(draft),
                                status,
                            ))
                        }
                    }
                    break;
                }
                return Event::Yield;
            }
            Creation::Publish(draft) => {
                let Some(mut access) = objects.try_access() else {
                    return Event::RetryContended;
                };
                match access.publish_cspace(
                    context,
                    self.control.allocator(),
                    request,
                    draft,
                    || !self.domain.is_closing(),
                ) {
                    Ok(handle) => Ok(handle),
                    Err(CallError::Contended) => return Event::RetryContended,
                    Err(error) => {
                        self.continuation = Some(Continuation::Close(
                            ObjectRetirement::discard_cspace(draft.take().unwrap()),
                            error.into(),
                        ));
                        return Event::Yield;
                    }
                }
            }
        };
        self.continuation = None;
        match result {
            Ok(handle) => self
                .registers
                .syscall_return(StatusCode::OK, [handle.raw(), 0, 0]),
            Err(status) => self.registers.syscall_return(status, [0; 3]),
        }
        Event::Interrupted
    }
}

impl<'a, 'ipl> PendingGrowth<'a, 'ipl> {
    pub(super) fn new(handle: Handle, target: u32) -> Self {
        Self {
            handle,
            target,
            phase: Phase::Begin,
        }
    }

    pub(super) fn into_reservation(self) -> Option<CSpaceGrowth<'a, 'ipl>> {
        match self.phase {
            Phase::Begin => None,
            Phase::Reserve(growth) | Phase::Publish(growth) | Phase::Discard(growth, _) => {
                Some(growth)
            }
        }
    }
}

impl<'a, 'ipl> Thread<'a, 'ipl> {
    pub(super) fn continue_cspace_growth(
        &mut self,
        context: &mut KernelContext<'_>,
        timer: &DispatchTimer<'_>,
    ) -> Event {
        let Some(Continuation::CSpaceGrowth(pending)) = &mut self.continuation else {
            unreachable!("CSPACE GROWTH CONTINUATION REQUIRED");
        };
        let objects = &self.domain.resources().objects;
        let allocator = self.control.allocator();
        let mut phase = core::mem::replace(&mut pending.phase, Phase::Begin);
        let status = match phase {
            Phase::Begin => {
                let result = objects
                    .try_access()
                    .ok_or(CallError::Contended)
                    .and_then(|access| {
                        access.reserve_cspace_growth(pending.handle, pending.target)
                    });
                match result {
                    Ok(Some(growth)) => {
                        pending.phase = Phase::Reserve(growth);
                        return Event::Interrupted;
                    }
                    Ok(None) => StatusCode::OK,
                    Err(CallError::Contended) => return Event::RetryContended,
                    Err(error) => error.into(),
                }
            }
            Phase::Reserve(ref mut growth) => {
                let result = objects
                    .try_access()
                    .ok_or(CallError::Contended)
                    .and_then(|access| {
                        access.with_cspace_growth(pending.handle, growth, |slots, growth| {
                            for _ in 0..GROWTH_BATCH {
                                if timer.expired() {
                                    break;
                                }
                                if slots.reserve_growth_page(context, growth)? {
                                    return Ok(true);
                                }
                            }
                            Ok(false)
                        })
                    });
                let Phase::Reserve(growth) = phase else {
                    unreachable!()
                };
                pending.phase = match result {
                    Err(CallError::Contended) => {
                        pending.phase = Phase::Reserve(growth);
                        return Event::RetryContended;
                    }
                    Err(error) => Phase::Discard(growth, Err(error.into())),
                    Ok(None) => Phase::Discard(growth, Ok(())),
                    Ok(Some(true)) => Phase::Publish(growth),
                    Ok(Some(false)) => Phase::Reserve(growth),
                };
                return Event::Yield;
            }
            Phase::Publish(ref mut growth) => {
                let result = objects
                    .try_access()
                    .ok_or(CallError::Contended)
                    .and_then(|access| {
                        access.publish_cspace_growth(
                            context,
                            allocator,
                            pending.handle,
                            growth,
                            || !self.domain.is_closing(),
                        )
                    });
                let Phase::Publish(growth) = phase else {
                    unreachable!()
                };
                pending.phase = match result {
                    Ok(true) => {
                        self.continuation = None;
                        self.registers.syscall_return(StatusCode::OK, [0; 3]);
                        return Event::Interrupted;
                    }
                    Ok(false) => Phase::Discard(growth, Ok(())),
                    Err(CallError::Contended) => {
                        pending.phase = Phase::Publish(growth);
                        return Event::RetryContended;
                    }
                    Err(error) => Phase::Discard(growth, Err(error.into())),
                };
                return Event::Yield;
            }
            Phase::Discard(mut growth, result) => {
                for _ in 0..GROWTH_BATCH {
                    if timer.expired() {
                        break;
                    }
                    if growth.discard(context) {
                        match result {
                            Ok(()) => return Event::Yield,
                            Err(status) => {
                                self.continuation = None;
                                self.registers.syscall_return(status, [0; 3]);
                                return Event::Interrupted;
                            }
                        }
                    }
                }
                pending.phase = Phase::Discard(growth, result);
                return Event::Yield;
            }
        };
        self.continuation = None;
        self.registers.syscall_return(status, [0; 3]);
        Event::Interrupted
    }
}
