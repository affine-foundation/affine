// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

use super::{Continuation, Thread, UnmapWork};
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

impl UnmapWork {
    fn step(
        &mut self,
        context: &mut KernelContext<'_>,
        space: Result<&mut SpaceOwner<'_, '_>, StatusCode>,
        timer: &DispatchTimer<'_>,
    ) -> Result<Progress, StatusCode> {
        match self {
            Self::Single(address) => {
                let address = *address;
                match space?.unmap_leaf(context, address).transpose()? {
                    None => Ok(Progress::Contended),
                    Some(false) => Ok(Progress::Complete(0)),
                    Some(true) => {
                        *self = Self::Prune(address);
                        Ok(Progress::Pending)
                    }
                }
            }
            Self::Range(cursor) => {
                let step = space?.unmap_batch(context, cursor, || timer.expired());
                Ok(match step.transpose()? {
                    None => Progress::Contended,
                    Some(None) => Progress::Pending,
                    Some(Some(removed)) => Progress::Complete(removed),
                })
            }
            Self::Prune(address) => {
                // Leaf removal committed. If the handle changed, another
                // unmap or Space teardown can reclaim the empty table.
                if space.is_ok_and(|space| !space.reclaim_at(context, *address)) {
                    return Ok(Progress::Contended);
                }
                Ok(Progress::Complete(0))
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
            let mut objects = self.domain.resources().objects.access();
            unmap
                .work
                .step(context, objects.managed_space(unmap.handle), timer)
        };
        let (status, removed) = match step {
            Ok(Progress::Contended) => return Event::Yield,
            Ok(Progress::Pending) => return Event::Interrupted,
            Ok(Progress::Complete(removed)) => (StatusCode::OK, removed),
            Err(status) => (status, 0),
        };
        self.continuation = None;
        self.registers.syscall_return(status, [removed, 0, 0]);
        Event::Interrupted
    }
}
