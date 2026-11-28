// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

use affine_abi::{
    ipc::{CapabilityTransfer, MessageHeader, MessageView},
    object::Handle,
    status::StatusCode,
    syscall::{PORT_CALL_RECORD, PORT_RECV_RECORD, PORT_REPLY},
};
use core::marker::PhantomData;

#[derive(Debug, Eq, PartialEq)]
pub struct ReplyToken {
    raw: u64,
    thread: PhantomData<*mut ()>,
}

impl ReplyToken {
    pub const fn from_raw(raw: u64) -> Option<Self> {
        if raw == 0 {
            None
        } else {
            Some(Self {
                raw,
                thread: PhantomData,
            })
        }
    }

    pub const fn raw(&self) -> u64 {
        self.raw
    }

    /// Borrow a window from this call's decoded receive record. The kernel
    /// can withdraw it asynchronously on cancellation, timeout or revocation.
    pub fn lend(
        &self,
        transfer: CapabilityTransfer,
    ) -> Result<crate::window::LentWindow<'_>, crate::window::WindowError> {
        crate::window::LentWindow::from_received(self, transfer)
    }
}

pub struct ReceivedRecord {
    pub length: usize,
    pub reply: ReplyToken,
}

/// Call a Port with an IPC-1 send record. The call returns after its reply.
pub fn port_call_record(port: Handle, record: &[u8], deadline_ns: u64) -> Result<(), StatusCode> {
    if MessageView::decode_send(record).is_none() {
        return Err(StatusCode::INVALID_ARGUMENT);
    }
    let result = super::syscall::call_registers(
        PORT_CALL_RECORD,
        port.raw(),
        [
            record.as_ptr().addr() as u64,
            record.len() as u64,
            deadline_ns,
            0,
        ],
    )?;
    if result == [0; 4] {
        Ok(())
    } else {
        Err(StatusCode::INTERNAL_FAILURE)
    }
}

/// Receive an IPC-1 call record into caller storage and reserve the supplied
/// destination slots for its capability transfers.
pub fn port_receive_record(
    port: Handle,
    output: &mut [u8],
    slots: Option<&[u32; 4]>,
    deadline_ns: u64,
) -> Result<ReceivedRecord, StatusCode> {
    let mut encoded_slots = [0; 16];
    if let Some(slots) = slots {
        for (position, slot) in slots.iter().enumerate() {
            let start = position * 4;
            encoded_slots[start..start + 4].copy_from_slice(&slot.to_be_bytes());
        }
    }
    let slot_address = if slots.is_some() {
        encoded_slots.as_ptr().addr() as u64
    } else {
        0
    };
    let [_, _, _, raw_reply] = super::syscall::call_registers(
        PORT_RECV_RECORD,
        port.raw(),
        [
            output.as_mut_ptr().addr() as u64,
            output.len() as u64,
            slot_address,
            deadline_ns,
        ],
    )?;
    let header = MessageHeader::decode(output).ok_or(StatusCode::INTERNAL_FAILURE)?;
    let length = header.encoded_len().ok_or(StatusCode::INTERNAL_FAILURE)?;
    let record = output.get(..length).ok_or(StatusCode::INTERNAL_FAILURE)?;
    MessageView::decode(record).ok_or(StatusCode::INTERNAL_FAILURE)?;
    let reply = ReplyToken::from_raw(raw_reply).ok_or(StatusCode::INTERNAL_FAILURE)?;
    Ok(ReceivedRecord { length, reply })
}

/// Reply to a record call with no scalar reply words.
pub fn port_reply(reply: ReplyToken) -> Result<(), StatusCode> {
    let result = super::syscall::call_registers(PORT_REPLY, reply.raw(), [0; 4])?;
    if result == [0; 4] {
        Ok(())
    } else {
        Err(StatusCode::INTERNAL_FAILURE)
    }
}
