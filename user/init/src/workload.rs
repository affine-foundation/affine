// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

#[path = "../../../tests/ipc-benchmark/workload.rs"]
mod benchmark;
pub use benchmark::*;
pub const CHILD_SUCCESS: u64 = 0xAFF1;
pub const EXIT: u64 = 0;
pub const SPIN: u64 = 1;
pub const REPLY: u64 = 2;
pub const EXIT_WITHOUT_REPLY: u64 = 3;
pub const CALL: u64 = 4;
pub const CALL_CANCEL_THEN_RETRY: u64 = 6;
pub const CALL_TIMEOUT_THEN_RETRY: u64 = 7;
pub const ECHO: u64 = 8;
pub const TWO_CALLS: u64 = 9;
pub const RECEIVE_SIGNAL: u64 = 10;
pub const ARM_SIGNAL: u64 = 11;
pub const SIGNAL_BADGE: u64 = 0xA510;
pub const SIGNAL_BITS: u64 = 0x8000_0000_0000_0040;

pub const PAGE_FAULT: u64 = 12;
pub const INSTRUCTION_FAULT: u64 = 13;
pub const DROP_FAULT: u64 = 14;
pub const PROTECTION_FAULT: u64 = 15;
pub const FAULT_PAGE: u64 = 1 << 53;
pub const SHARED_VALUE: u64 = 0x1111_2222_3333_4444;

pub const WAITER: u64 = 16;
pub const PUBLISHED: u64 = 0xaff1_0000;

pub const CALL_WITHOUT_SERVER: u64 = 17;
pub const DETACHED_SERVER: u64 = 18;
pub const CALL_WITHOUT_RECEIVER: u64 = 19;
pub const SEND_MESSAGE: u64 = 20;
pub const RECEIVE_MESSAGE: u64 = 21;
pub const MESSAGE_WORDS: [u64; 2] = [0xaff1, u64::MAX];
pub const WAIT_SIGNAL_REARM: u64 = 22;
pub const WAIT_SIGNAL_CANCEL: u64 = 23;
pub const RECEIVE_POOL_THRESHOLD: u64 = 24;
pub const CALL_REVOKED: u64 = 25;
pub const RECEIVE_RECORD: u64 = 26;
pub const RECEIVE_RECORD_BAD_SLOTS: u64 = 27;
pub const CALL_RECORD: u64 = 30;
pub const RECEIVE_LEND: u64 = 31;
pub const LEND_REPLY: u64 = 0;
pub const LEND_TIMEOUT: u64 = 1;
pub const LEND_EXIT: u64 = 2;
pub const LEND_NO_SLOT: u64 = 3;
pub const LEND_FAULT_OUTPUT: u64 = 4;
pub const LEND_REVOKE: u64 = 5;
pub const LEND_CANCEL: u64 = 6;
pub const CALL_LEND: u64 = 32;
pub const LEND_DATA: [u8; 4] = *b"LEND";
pub const DASD_READ: u64 = 33;
pub const DASD_SERVER_GONE: u64 = 34;
pub const ECHO_REPLY_RECEIVE: u64 = 35;
pub const HOLD_TASK_REPLY: u64 = 36;
pub const SECONDARY_PAGE_FAULT: u64 = 37;
pub const TASK_REPLY_HELD: u64 = 0xAFC1;
pub const DASD_RECORD_BYTES: u16 = 80;
pub const DASD_LABEL: [u8; 10] = [0xE5, 0xD6, 0xD3, 0xF1, 0xC1, 0xC6, 0xD5, 0xC4, 0xD4, 0xC1];
pub const DASD_OWNER: [u8; 8] = [0xC8, 0xC5, 0xD9, 0xC3, 0xE4, 0xD3, 0xC5, 0xE2];
