// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

use super::{Continuation, ObjectRetirement, Thread};
use crate::{
    hal::zarch::cpu::{
        clock::timer::DispatchTimer,
        user::{self, Event},
    },
    mm::dat::{SpaceQuiesce, SpaceRef},
    sync::KernelContext,
    sys::{
        objects::{ObjectAccess, SpaceEditError},
        syscall::CallError,
    },
};
use affine_uf::{object::Handle, status::StatusCode};

pub(super) enum Progress {
    Contended,
    Pending,
    Complete,
}

pub(super) struct PendingEdit<'a, 'ipl> {
    handle: Handle,
    edit: user::SpaceEdit,
    pending: Option<SpaceQuiesce<'a, 'ipl>>,
}

impl<'a, 'ipl> PendingEdit<'a, 'ipl> {
    pub(super) const fn new(handle: Handle, edit: user::SpaceEdit) -> Self {
        Self {
            handle,
            edit,
            pending: None,
        }
    }

    pub(super) fn into_retirement(self) -> Option<ObjectRetirement<'a, 'ipl>> {
        let space: SpaceRef<'a, 'ipl> = self.pending?.release();
        ObjectRetirement::from_space(space)
    }

    fn step(
        &mut self,
        context: &mut KernelContext<'_>,
        objects: &mut ObjectAccess<'_, 'a, 'ipl>,
    ) -> Result<Progress, SpaceEditError> {
        if self.pending.is_none() {
            let pending = objects
                .begin_space_edit(context, self.handle, self.edit)
                .map_err(|error| match error {
                    CallError::Contended | CallError::SliceExpired => SpaceEditError::Contended,
                    CallError::Rejected(status) => SpaceEditError::Rejected(status),
                })?;
            let Some(pending) = pending else {
                return Ok(Progress::Contended);
            };
            self.pending = Some(pending);
        }

        let pending = self.pending.as_mut().unwrap();
        match objects.finish_space_edit(context, self.handle, self.edit, pending)? {
            Some(()) => Ok(Progress::Complete),
            None => Ok(Progress::Pending),
        }
    }

    fn pause(&mut self) {
        if let Some(pending) = &mut self.pending {
            pending.pause();
        }
    }
}

impl Thread<'_, '_> {
    pub(super) fn continue_space_edit(
        &mut self,
        context: &mut KernelContext<'_>,
        _timer: &DispatchTimer<'_>,
    ) -> Event {
        let Some(Continuation::SpaceEdit(edit)) = &mut self.continuation else {
            unreachable!("SPACE EDIT CONTINUATION REQUIRED");
        };
        let step = {
            let Some(mut objects) = self.domain.resources().objects.try_access() else {
                return Event::RetryContended;
            };
            edit.step(context, &mut objects)
        };
        let status = match step {
            Ok(Progress::Contended | Progress::Pending) => return Event::RetryContended,
            Ok(Progress::Complete) => StatusCode::OK,
            Err(SpaceEditError::Contended) => return Event::RetryContended,
            Err(SpaceEditError::Rejected(status)) => status,
        };

        let Some(Continuation::SpaceEdit(edit)) = self.continuation.take() else {
            unreachable!();
        };
        if let Some(work) = edit.into_retirement() {
            self.continuation = Some(Continuation::Close(work, status));
            return Event::Interrupted;
        }
        self.registers.syscall_return(status, [0; 3]);
        Event::Interrupted
    }

    pub(super) fn pause_address_space_work(&mut self) {
        match &mut self.continuation {
            Some(Continuation::Unmap(unmap)) => {
                if let Some(pending) = &mut unmap.pending {
                    pending.pause();
                }
            }
            Some(Continuation::SpaceEdit(edit)) => edit.pause(),
            _ => {}
        }
    }
}
