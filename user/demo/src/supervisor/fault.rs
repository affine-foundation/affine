// SPDX-License-Identifier: Apache-2.0

use affine_uf::{
    fault::Flags,
    object::Handle,
    status::StatusCode,
    syscall::{self, FAULT_INFO, OBJ_INFO, THREAD_FAULT_STATUS, THREAD_REGS},
    thread::ThreadState,
};

#[derive(Clone, Copy)]
pub(super) struct ApplicationFault {
    header: u64,
    incarnation: u64,
    generation: u64,
    instruction: u64,
    page: u64,
    syndrome: u64,
    saved_instruction: u64,
    stack: u64,
}

impl ApplicationFault {
    pub(super) fn capture(
        thread: Handle,
        [header, incarnation, generation, token]: [u64; 4],
    ) -> Result<Self, StatusCode> {
        let [_, _, expected] = syscall::call(OBJ_INFO, thread, [0; 4])?;
        let [status, current, _] = syscall::call(THREAD_FAULT_STATUS, thread, [0; 4])?;
        let [state, saved_instruction, stack] = syscall::call(THREAD_REGS, thread, [0; 4])?;
        if expected != incarnation
            || current != generation
            || status != u64::from(StatusCode::WOULD_BLOCK.raw())
            || state != ThreadState::Faulted as u64
        {
            return Err(StatusCode::FAULT_CLOSED);
        }
        // Read the generation-bound reply after sampling the stopped Thread.
        let [instruction, page, syndrome] =
            syscall::call(FAULT_INFO, Handle::from_raw(token), [0; 4])?;
        Ok(Self {
            header,
            incarnation,
            generation,
            instruction,
            page,
            syndrome,
            saved_instruction,
            stack,
        })
    }

    pub(super) fn words(self, part: u64) -> Result<[u64; 3], StatusCode> {
        let flags = Flags::from_bits_truncate((self.header >> 8) as u8);
        match part {
            0 => Ok([self.header, self.incarnation, self.generation]),
            1 => Ok([
                flags
                    .contains(Flags::INSTRUCTION_VALID)
                    .then_some(self.instruction)
                    .unwrap_or(0),
                flags
                    .contains(Flags::ADDRESS_VALID)
                    .then_some(self.page)
                    .unwrap_or(0),
                self.syndrome,
            ]),
            2 => Ok([self.saved_instruction, self.stack, 0]),
            _ => Err(StatusCode::INVALID_ARGUMENT),
        }
    }
}
