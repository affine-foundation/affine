// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

/// A syscall status value. Unknown values remain representable for forward
/// compatibility between kernels and user libraries built from different
/// revisions.
#[repr(transparent)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct StatusCode(u32);

impl StatusCode {
    pub const OK: Self = Self(0);
    pub const INVALID_ARGUMENT: Self = Self(1);
    pub const INVALID_HANDLE: Self = Self(2);
    pub const WRONG_TYPE: Self = Self(3);
    pub const MISSING_RIGHT: Self = Self(4);
    pub const OUT_OF_POOL: Self = Self(5);
    pub const OUT_OF_FRAMES: Self = Self(6);
    pub const ADDRESS_CONFLICT: Self = Self(7);
    pub const INVALID_ADDRESS: Self = Self(8);
    pub const WOULD_BLOCK: Self = Self(9);
    pub const TIMED_OUT: Self = Self(10);
    pub const CANCELLED: Self = Self(11);
    pub const PEER_CLOSED: Self = Self(12);
    pub const SERVER_GONE: Self = Self(13);
    pub const QUEUE_FULL: Self = Self(14);
    pub const FAULT: Self = Self(15);
    pub const DEVICE_ERROR: Self = Self(16);
    pub const UNKNOWN_OUTCOME: Self = Self(17);
    pub const NOT_QUIESCENT: Self = Self(18);
    pub const UNSUPPORTED: Self = Self(19);
    pub const BUSY: Self = Self(20);
    pub const REPLY_TIMEOUT: Self = Self(21);
    pub const CALL_CANCELLED: Self = Self(22);
    pub const REPLY_CLOSED: Self = Self(23);
    pub const FAULT_CLOSED: Self = Self(24);
    pub const CAP_REVOKED: Self = Self(25);
    pub const REARMED: Self = Self(26);
    pub const VALUE_CHANGED: Self = Self(27);
    pub const ABORTED: Self = Self(28);
    pub const HANDLER_UNAVAILABLE: Self = Self(29);
    pub const BUFFER_TOO_SMALL: Self = Self(30);
    pub const LIMIT_EXCEEDED: Self = Self(31);
    pub const INTERNAL_FAILURE: Self = Self(32);
    pub const NO_WINDOW_SLOT: Self = Self(33);
    pub const OUT_OF_POOL_RESERVE: Self = Self(34);

    pub const fn from_raw(raw: u32) -> Self {
        Self(raw)
    }

    pub const fn raw(self) -> u32 {
        self.0
    }

    pub const fn is_success(self) -> bool {
        self.0 == Self::OK.0
    }

    pub const fn is_known(self) -> bool {
        self.0 <= Self::OUT_OF_POOL_RESERVE.0
    }
}

#[cfg(test)]
mod tests {
    use super::StatusCode;

    #[test]
    fn unknown_codes_round_trip_without_becoming_success() {
        let status = StatusCode::from_raw(0x8000_0001);

        assert_eq!(status.raw(), 0x8000_0001);
        assert!(!status.is_known());
        assert!(!status.is_success());
    }

    #[test]
    fn success_is_the_only_success_code() {
        assert!(StatusCode::OK.is_success());
        assert!(!StatusCode::INVALID_ARGUMENT.is_success());
    }
}
