// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

/// Thread states reported by THREAD_REGS.
#[repr(u64)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ThreadState {
    Unconfigured = 0,
    Configured = 1,
    Runnable = 2,
    BudgetDeferred = 3,
    Stopped = 4,
    Faulted = 5,
    WaitingForControl = 6,
    WaitingForPort = 7,
    WaitingForFutex = 8,
    Closing = 9,
}

/// Terminal outcome of a Thread, retained by its capability after teardown.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ThreadExit {
    Exited(u64),
    Killed,
    FaultTerminated,
}

impl ThreadExit {
    pub const fn from_words(words: [u64; 3]) -> Option<Self> {
        match words {
            [0, code, 0] => Some(Self::Exited(code)),
            [1, 0, 0] => Some(Self::Killed),
            [2, 0, 0] => Some(Self::FaultTerminated),
            _ => None,
        }
    }

    pub const fn words(self) -> [u64; 3] {
        match self {
            Self::Exited(code) => [0, code, 0],
            Self::Killed => [1, 0, 0],
            Self::FaultTerminated => [2, 0, 0],
        }
    }
}

/// Version 1 THREAD_CONFIG input. Each word is big endian.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct InitialRegisters {
    pub entry: u64,
    pub stack: u64,
    pub priority: u8,
    pub arguments: [u64; 5],
}

impl InitialRegisters {
    pub const VERSION: u64 = 1;
    pub const LEND_VERSION: u64 = 2;
    pub const BYTES: usize = 9 * 8;

    pub fn encode(self) -> [u8; Self::BYTES] {
        self.encode_version(Self::VERSION, u64::from(self.priority))
    }

    /// Request lend slots using a bit per window slot, starting at slot zero.
    pub fn encode_with_lend_slots(self, slots: u8) -> [u8; Self::BYTES] {
        self.encode_version(
            Self::LEND_VERSION,
            u64::from(self.priority) | (u64::from(slots) << 8),
        )
    }

    fn encode_version(self, version: u64, configuration: u64) -> [u8; Self::BYTES] {
        let [r2, r3, r4, r5, r6] = self.arguments;
        let words = [
            version,
            self.entry,
            self.stack,
            configuration,
            r2,
            r3,
            r4,
            r5,
            r6,
        ];
        let mut bytes = [0; Self::BYTES];
        for (chunk, word) in bytes.chunks_exact_mut(8).zip(words) {
            chunk.copy_from_slice(&word.to_be_bytes());
        }
        bytes
    }

    pub fn decode(bytes: &[u8; Self::BYTES]) -> Option<Self> {
        let (registers, slots) = Self::decode_configuration(bytes)?;
        (slots == 0 && bytes[..8] == Self::VERSION.to_be_bytes()).then_some(registers)
    }

    pub fn decode_configuration(bytes: &[u8; Self::BYTES]) -> Option<(Self, u8)> {
        let words = core::array::from_fn(|index| {
            let start = index * 8;
            u64::from_be_bytes(core::array::from_fn(|byte| bytes[start + byte]))
        });
        let [version, entry, stack, configuration, r2, r3, r4, r5, r6] = words;
        let slots = match version {
            Self::VERSION if configuration <= u8::MAX.into() => 0,
            Self::LEND_VERSION if configuration <= u16::MAX.into() => (configuration >> 8) as u8,
            _ => return None,
        };
        Some((
            Self {
                entry,
                stack,
                priority: configuration as u8,
                arguments: [r2, r3, r4, r5, r6],
            },
            slots,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn thread_configuration_preserves_v1_and_checks_v2_reserved_bits() {
        let initial = InitialRegisters {
            entry: 0x4000,
            stack: 0x8000,
            priority: 173,
            arguments: [11, 12, 13, 14, 15],
        };
        let v1 = initial.encode();
        assert_eq!(
            InitialRegisters::decode_configuration(&v1),
            Some((initial, 0))
        );
        assert_eq!(InitialRegisters::decode(&v1), Some(initial));

        let mut v2 = initial.encode_with_lend_slots(0b1000_0010);
        assert_eq!(&v2[24..32], &0x82ad_u64.to_be_bytes());
        assert_eq!(
            InitialRegisters::decode_configuration(&v2),
            Some((initial, 0b1000_0010))
        );
        assert_eq!(InitialRegisters::decode(&v2), None);
        v2[29] = 1;
        assert_eq!(InitialRegisters::decode_configuration(&v2), None);
    }
}
