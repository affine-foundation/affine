// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

use super::*;
use crate::sys::task::Task;

impl<'a, 'ipl> ObjectAccess<'_, 'a, 'ipl> {
    pub(crate) fn create_task(
        &mut self,
        context: &mut KernelContext<'_>,
        funding: Handle,
        space: Handle,
        cspace: Handle,
        index: u32,
        rights: Rights,
    ) -> Result<Handle, StatusCode> {
        if !MANAGE_QUERY.contains(rights) {
            return Err(StatusCode::INVALID_ARGUMENT);
        }
        let cspace_cap = self.slots.get(cspace)?;
        cspace_cap.require(Rights::MANAGE)?;
        if !matches!(cspace_cap.object, Object::CSpace(_)) {
            return Err(StatusCode::WRONG_TYPE);
        }
        self.slots.check_vacant(index)?;
        let pool = self.slots.get(funding)?.pool(Rights::MANAGE)?;
        let space = self.slots.get(space)?;
        space.require(Rights::MANAGE)?;
        let Object::Space { space, .. } = &space.object else {
            return Err(StatusCode::WRONG_TYPE);
        };
        let space = space.reference().try_clone()?;
        let mut task = match SharedTask::allocate(context, pool) {
            Ok(task) => task,
            Err(status) => {
                space.close(context);
                return Err(status);
            }
        };
        let Ok(Capability {
            object: Object::CSpace(table),
            ..
        }) = self.slots.remove(cspace)
        else {
            unreachable!("CHECKED CSPACE SLOT CHANGED");
        };
        task.get_mut().unwrap().install(Task::new(
            space,
            ObjectSpace {
                table,
                dat: self.dat,
            },
        ));
        let Ok(handle) = self
            .slots
            .insert(index, Capability::root(Object::Task(task), rights))
        else {
            unreachable!("CHECKED TASK DESTINATION CHANGED");
        };
        Ok(handle)
    }

    pub(super) fn task_authority(
        &self,
        handle: Handle,
        rights: Rights,
    ) -> Result<&TaskRef<'a, 'ipl>, StatusCode> {
        let cap = self.slots.get(handle)?;
        cap.require(rights)?;
        let Object::Task(task) = &cap.object else {
            return Err(StatusCode::WRONG_TYPE);
        };
        Ok(task)
    }

    pub(in crate::sys) fn close_task(
        &self,
        context: &mut KernelContext<'_>,
        handle: Handle,
    ) -> Result<(), StatusCode> {
        let task = self.task_authority(handle, Rights::MANAGE)?.try_clone()?;
        SharedTask::close(task, context);
        Ok(())
    }

    pub(in crate::sys) fn task_info(
        &self,
        context: &mut KernelContext<'_>,
        handle: Handle,
    ) -> Result<[u64; 3], StatusCode> {
        Ok(self
            .task_authority(handle, Rights::QUERY)?
            .get()
            .info(context))
    }
}
