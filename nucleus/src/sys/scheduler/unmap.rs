// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

use super::{Continuation, ObjectRetirement, PendingUnmap, Thread, UnmapWork};
use crate::{
    hal::zarch::cpu::{clock::timer::DispatchTimer, user::Event},
    mm::dat::SpaceOwner,
    sync::KernelContext,
};
use affine_uf::status::StatusCode;

enum Progress {
    Contended,
    Pending,
    Complete(u64),
}

impl<'a, 'ipl> PendingUnmap<'a, 'ipl> {
    pub(super) fn into_retirement(self) -> Option<ObjectRetirement<'a, 'ipl>> {
        ObjectRetirement::from_space(self.pending?.release())
    }
}

impl<'a, 'ipl> PendingUnmap<'a, 'ipl> {
    fn step(
        &mut self,
        context: &mut KernelContext<'_>,
        space: Result<&mut SpaceOwner<'a, 'ipl>, StatusCode>,
        timer: &DispatchTimer<'_>,
    ) -> Result<Progress, StatusCode> {
        let space = space?;
        if let UnmapWork::BeginRange(range) = self.work {
            self.work = UnmapWork::Range(space.begin_unmap(range)?);
        }
        let pending = match &mut self.pending {
            Some(pending) => pending,
            None => {
                let address = match self.work {
                    UnmapWork::Single(address) => Some(address),
                    _ => None,
                };
                let Some(pending) = space.begin_unmap_quiesce(context, address).transpose()? else {
                    return Ok(Progress::Contended);
                };
                self.pending.insert(pending)
            }
        };
        match &mut self.work {
            UnmapWork::BeginRange(_) => unreachable!("RANGE CURSOR ALREADY INITIALIZED"),
            UnmapWork::Single(address) => {
                if space.finish_leaf_unmap(context, *address, pending)? {
                    Ok(Progress::Complete(0))
                } else {
                    Ok(Progress::Contended)
                }
            }
            UnmapWork::Range(cursor) => {
                let step = space.finish_range_unmap(context, cursor, pending, || timer.expired());
                Ok(match step? {
                    None => Progress::Contended,
                    Some(None) => Progress::Pending,
                    Some(Some(removed)) => Progress::Complete(removed),
                })
            }
        }
    }
}

impl Thread<'_, '_> {
    pub(super) fn continue_unmap(
        &mut self,
        context: &mut KernelContext<'_>,
        timer: &DispatchTimer<'_>,
    ) -> Event {
        let Some(Continuation::Unmap(unmap)) = &mut self.continuation else {
            unreachable!("UNMAP CONTINUATION REQUIRED");
        };
        let step = {
            let Some(mut objects) = self.domain.resources().objects.try_access() else {
                return Event::RetryContended;
            };
            unmap.step(context, objects.managed_space(unmap.handle), timer)
        };
        let (status, removed) = match step {
            Ok(Progress::Contended) => return Event::RetryContended,
            Ok(Progress::Pending) => return Event::Interrupted,
            Ok(Progress::Complete(removed)) => (StatusCode::OK, removed),
            Err(status) => (status, 0),
        };
        let Some(Continuation::Unmap(unmap)) = self.continuation.take() else {
            unreachable!()
        };
        if let Some(work) = unmap.into_retirement() {
            self.continuation = Some(Continuation::Close(work, status));
            return Event::Interrupted;
        }
        self.registers.syscall_return(status, [removed, 0, 0]);
        Event::Interrupted
    }
}
