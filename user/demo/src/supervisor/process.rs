// SPDX-License-Identifier: Apache-2.0

use super::{
    close, create,
    image::{self, Image},
    slots::Slots,
};
use affine_uf::syscall;
use affine_uf::{
    fault::Actions,
    object::{CSpaceSize, Handle, ObjectType, Rights},
    status::StatusCode,
    syscall::{
        BUDGET_CONFIG, THREAD_CONFIG, THREAD_EXIT_INFO, THREAD_KILL, THREAD_SET_FAULT, THREAD_START,
    },
    thread::{InitialRegisters, ThreadExit},
};

const PRIORITY: u8 = 210;

pub(super) struct Process {
    thread: Handle,
    space: Handle,
    budget: Handle,
}

impl Process {
    pub(super) fn start(
        pool: Handle,
        image: &Image,
        slots: &mut Slots,
        cpu: u16,
        fault_port: Option<Handle>,
        arguments: impl FnOnce(Handle, &mut Slots) -> Result<[u64; 5], StatusCode>,
    ) -> Result<Self, StatusCode> {
        let manage = Rights::MANAGE | Rights::QUERY;
        let space = create(pool, slots, ObjectType::Space, manage, 0)?;
        image.map(space)?;
        let budget = create(pool, slots, ObjectType::Budget, manage, 0)?;
        syscall::call(
            BUDGET_CONFIG,
            budget,
            [u64::from(cpu), 4_000_000, 10_000_000, u64::from(PRIORITY)],
        )?;
        let size = CSpaceSize {
            initial: 8,
            maximum: 8,
        };
        let cspace = create(pool, slots, ObjectType::CSpace, manage, size.raw())?;
        let initial = InitialRegisters {
            entry: image::ENTRY,
            stack: image::STACK,
            priority: PRIORITY,
            arguments: arguments(cspace, slots)?,
        }
        .encode();
        let thread = create(pool, slots, ObjectType::Thread, manage, 0)?;
        syscall::call(
            THREAD_CONFIG,
            thread,
            [
                space.raw(),
                cspace.raw(),
                budget.raw(),
                initial.as_ptr().addr() as u64,
            ],
        )?;
        slots.put(cspace.index())?;
        if let Some(port) = fault_port {
            let binding = [port.raw(), u64::from(Actions::empty().bits()), 0, 0];
            if let Err(status) = syscall::call(THREAD_SET_FAULT, thread, binding) {
                Self {
                    thread,
                    space,
                    budget,
                }
                .close(slots)?;
                return Err(status);
            }
        }
        syscall::call(THREAD_START, thread, [0; 4])?;
        Ok(Self {
            thread,
            space,
            budget,
        })
    }

    pub(super) fn thread(&self) -> Handle {
        self.thread
    }

    pub(super) fn exit(&self) -> Result<Option<ThreadExit>, StatusCode> {
        match syscall::call(THREAD_EXIT_INFO, self.thread, [0; 4]) {
            Ok(words) => ThreadExit::from_words(words)
                .map(Some)
                .ok_or(StatusCode::INTERNAL_FAILURE),
            Err(StatusCode::WOULD_BLOCK) => Ok(None),
            Err(status) => Err(status),
        }
    }

    pub(super) fn stop(&self) -> Result<(), StatusCode> {
        if self.exit()?.is_none() {
            syscall::call(THREAD_KILL, self.thread, [0; 4])?;
            if self.exit()? != Some(ThreadExit::Killed) {
                return Err(StatusCode::INTERNAL_FAILURE);
            }
        }
        Ok(())
    }

    pub(super) fn close(self, slots: &mut Slots) -> Result<(), StatusCode> {
        for cap in [self.thread, self.space, self.budget] {
            close(cap, slots)?;
        }
        Ok(())
    }
}
