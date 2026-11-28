// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

pub(crate) struct CommandLine<'a> {
    bytes: &'a [u8],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LookupError {
    MissingValue,
    DuplicateKey,
}

pub(crate) const CMDLINE_LOG_TRACE: &[u8] = b"afn.sys.logging.trace";
pub(crate) const CMDLINE_HAL_CLOCK: &[u8] = b"afn.hal.zarch.clock";
pub(crate) const CMDLINE_HAL_IPI_SELF_TEST: &[u8] = b"afn.hal.zarch.cpu.ipi-self-test";
pub(crate) const CMDLINE_POOL_RESERVE: &[u8] = b"afn.mm.boot.pool-reserve-mib";
pub(crate) const CMDLINE_EXECUTION_DEVELOPMENT: &[u8] = b"afn.sys.execution.development";

impl<'a> CommandLine<'a> {
    pub(crate) const fn new(bytes: &'a [u8]) -> Self {
        Self { bytes }
    }

    pub(crate) fn value(&self, key: &[u8]) -> Result<Option<&'a [u8]>, LookupError> {
        let mut value = None;
        for argument in self.bytes.split(u8::is_ascii_whitespace) {
            let Some(rest) = argument.strip_prefix(key) else {
                continue;
            };
            if rest.is_empty() && !argument.is_empty() {
                return Err(LookupError::MissingValue);
            }
            let Some(candidate) = rest.strip_prefix(b"=") else {
                continue;
            };
            if value.is_some() {
                return Err(LookupError::DuplicateKey);
            }
            if candidate.is_empty() {
                return Err(LookupError::MissingValue);
            }
            value = Some(candidate);
        }
        Ok(value)
    }
}
