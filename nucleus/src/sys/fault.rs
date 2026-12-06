// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

use super::port::PortRef;
use crate::{
    hal::zarch::cpu::program_fault::ProgramFault,
    mm::{hhdm::KERNEL_VIRTUAL_OFFSET, lineage::Lineage},
    sync::KernelContext,
};
use affine_uf::{
    address::VirtAddr,
    fault::{self, Actions, Class, Edits, Flags},
    object::Rights,
    status::StatusCode,
};
use core::num::NonZeroU64;

pub(super) struct Binding<'a, 'ipl> {
    pub port: PortRef<'a, 'ipl>,
    pub actions: Actions,
    pub lineage: Lineage<'a, 'ipl>,
}

impl Binding<'_, '_> {
    pub fn release(self, context: &mut KernelContext<'_>) {
        self.port.release(context, |_, _| {});
        self.lineage.release(context);
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct Notice {
    instruction: u64,
    page: u64,
    syndrome: u64,
    primary_translation: Option<NonZeroU64>,
    incarnation: u64,
    generation: u64,
    class: Class,
    flags: Flags,
    actions: Actions,
}

impl Notice {
    pub(super) fn new(
        fault: ProgramFault,
        incarnation: u64,
        generation: u64,
        actions: Actions,
    ) -> Self {
        Self {
            instruction: fault.instruction,
            page: fault.page,
            syndrome: fault.syndrome,
            primary_translation: fault.primary_translation,
            incarnation,
            generation,
            class: fault.class,
            flags: fault.flags,
            actions,
        }
    }

    pub fn header(self) -> [u64; 3] {
        [
            self.class as u64
                | (u64::from(self.flags.bits()) << 8)
                | (u64::from(self.actions.bits()) << 16),
            self.incarnation,
            self.generation,
        ]
    }

    pub const fn details(self) -> [u64; 3] {
        [self.instruction, self.page, self.syndrome]
    }

    pub(super) fn mapping(self, rights: Rights) -> Result<(u64, VirtAddr), StatusCode> {
        self.resolve(fault::RETRY, [0; 3])?;
        let asce = self.primary_translation.ok_or(StatusCode::UNSUPPORTED)?;
        let address = self.page;
        if address >= KERNEL_VIRTUAL_OFFSET {
            return Err(StatusCode::INVALID_ADDRESS);
        }
        if self.flags.contains(Flags::STORE) && !rights.contains(Rights::WRITE) {
            return Err(StatusCode::MISSING_RIGHT);
        }
        Ok((asce.get(), VirtAddr::new(address)))
    }

    pub fn resolve(self, action: u64, frame: [u64; 3]) -> Result<Resolution, StatusCode> {
        let required = match action {
            fault::RETRY => Actions::RETRY,
            fault::RESUME_WITH_EDITS => Actions::EDIT,
            fault::TERMINATE => Actions::TERMINATE,
            fault::LEAVE_STOPPED => Actions::empty(),
            _ => return Err(StatusCode::INVALID_ARGUMENT),
        };
        if !self.actions.contains(required) {
            return Err(StatusCode::MISSING_RIGHT);
        }
        if action != fault::RESUME_WITH_EDITS && frame != [0; 3] {
            return Err(StatusCode::INVALID_ARGUMENT);
        }
        match action {
            fault::RETRY if self.flags.contains(Flags::RETRYABLE) => {
                Ok(Resolution::Resume(Edits {
                    instruction: Some(self.instruction),
                    stack: None,
                }))
            }
            fault::RETRY => Err(StatusCode::UNSUPPORTED),
            fault::RESUME_WITH_EDITS => {
                let edits = Edits::decode(frame).ok_or(StatusCode::INVALID_ARGUMENT)?;
                if edits.instruction.is_some_and(|address| {
                    address >= KERNEL_VIRTUAL_OFFSET || !address.is_multiple_of(2)
                }) || edits.stack.is_some_and(|address| {
                    address >= KERNEL_VIRTUAL_OFFSET || !address.is_multiple_of(8)
                }) {
                    return Err(StatusCode::INVALID_ADDRESS);
                }
                Ok(Resolution::Resume(edits))
            }
            fault::LEAVE_STOPPED => Ok(Resolution::LeaveStopped),
            fault::TERMINATE => Ok(Resolution::Terminate),
            _ => unreachable!(),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Resolution {
    Resume(Edits),
    LeaveStopped,
    Terminate,
}
