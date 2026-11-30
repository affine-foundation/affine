// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

use crate::hal::zarch::cpu::{diag, sclp};
use crate::libk::charconv;
use crate::mm::boot::PAGE_SIZE;

const PREFIX: &[u8; 9] = b"\xD4\xE2\xC7\xD5\xD6\xC8\x40\x5C\x40";
const MAX_COMMAND_LEN: usize = diag::MAX_CONSOLE_COMMAND_LEN;
pub const MAX_RECORD_LEN: usize = MAX_COMMAND_LEN - PREFIX.len();

#[repr(align(256))]
struct CommandBuffer([u8; MAX_COMMAND_LEN]);

const _: () = assert!(
    size_of::<CommandBuffer>() == align_of::<CommandBuffer>()
        && (PAGE_SIZE as usize).is_multiple_of(align_of::<CommandBuffer>())
);

/// Write an ASCII record to the configured console.
pub fn write_ascii(ascii: &[u8]) {
    if !sclp::write_ascii(ascii) {
        write_emergency_ascii(ascii);
    }
}

/// The DIAG 8 buffer fits within one DAT page and needs no lock.
pub(crate) fn write_emergency_ascii(ascii: &[u8]) {
    let mut command = CommandBuffer([0; MAX_COMMAND_LEN]);
    command.0[..PREFIX.len()].copy_from_slice(PREFIX);
    let payload = &ascii[..ascii.len().min(MAX_RECORD_LEN)];
    let count = charconv::ascii_to_ebcdic_copy(payload, &mut command.0[PREFIX.len()..]);
    unsafe {
        // The command occupies one mapped page of the current stack.
        diag::console_command(&command.0[..PREFIX.len() + count]);
    }
}
