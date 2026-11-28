// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

use super::{inventory::CpuAddress, lowcore::LOWCORE_SIZE};
use affine_abi::address::PhysAddr;
use affine_messages::{Diagnostic, Record, ids};
use core::{arch::asm, num::NonZeroU16};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Prefix(u32);

impl Prefix {
    pub const fn new(address: PhysAddr) -> Result<Self, PrefixError> {
        if address.get() < (1 << 31) && address.get().is_multiple_of(LOWCORE_SIZE as u64) {
            Ok(Self(address.get() as u32))
        } else {
            Err(PrefixError(address))
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PrefixError(PhysAddr);

impl Diagnostic for PrefixError {
    fn record(&self) -> Record {
        ids::AFNHLCP042E(self.0.get())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Order {
    ExternalCall,
    Stop,
    Restart,
    InitialCpuReset,
    SetPrefix(Prefix),
}

#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OrderCode {
    Sense = 0x01,
    ExternalCall = 0x02,
    Stop = 0x05,
    Restart = 0x06,
    InitialCpuReset = 0x0B,
    SetPrefix = 0x0D,
}

impl Order {
    const fn encode(self) -> (OrderCode, u64) {
        match self {
            Self::ExternalCall => (OrderCode::ExternalCall, 0),
            Self::Stop => (OrderCode::Stop, 0),
            Self::Restart => (OrderCode::Restart, 0),
            Self::InitialCpuReset => (OrderCode::InitialCpuReset, 0),
            Self::SetPrefix(prefix) => (OrderCode::SetPrefix, prefix.0 as u64),
        }
    }
}

bitflags::bitflags! {
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct Status: u32 {
        const EQUIPMENT_CHECK = 0x8000_0000;
        const NOT_RUNNING = 0x0400;
        const INCORRECT_STATE = 0x0200;
        const INVALID_PARAMETER = 0x0100;
        const EXTERNAL_CALL_PENDING = 0x0080;
        const STOPPED = 0x0040;
        const OPERATOR_INTERVENING = 0x0020;
        const CHECK_STOP = 0x0010;
        const INOPERATIVE = 0x0004;
        const INVALID_ORDER = 0x0002;
        const RECEIVER_CHECK = 0x0001;
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SignalFailure {
    Busy { attempts: NonZeroU16 },
    NotOperational,
    StatusStored(Status),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SignalError {
    address: CpuAddress,
    order: OrderCode,
    pub failure: SignalFailure,
}

impl Diagnostic for SignalError {
    fn record(&self) -> Record {
        let order = self.order as u8;
        let address = self.address.get();
        match self.failure {
            SignalFailure::Busy { attempts } => ids::AFNHLCP043E(order, address, attempts.get()),
            SignalFailure::NotOperational => ids::AFNHLCP044E(order, address),
            SignalFailure::StatusStored(status) => ids::AFNHLCP045E(order, address, status.bits()),
        }
    }
}

/// Sense returns CPU status as data, including the normal stopped condition.
pub fn sense(address: CpuAddress, attempts: NonZeroU16) -> Result<Status, SignalError> {
    unsafe { signal(address, OrderCode::Sense, 0, attempts) }
}

pub unsafe fn issue_bounded(
    address: CpuAddress,
    order: Order,
    attempts: NonZeroU16,
) -> Result<(), SignalError> {
    let (code, parameter) = order.encode();
    let status = unsafe { signal(address, code, parameter, attempts)? };
    if status.is_empty()
        || (order == Order::ExternalCall && status == Status::EXTERNAL_CALL_PENDING)
    {
        return Ok(());
    }
    Err(SignalError {
        address,
        order: code,
        failure: SignalFailure::StatusStored(status),
    })
}

unsafe fn signal(
    address: CpuAddress,
    order: OrderCode,
    parameter: u64,
    attempts: NonZeroU16,
) -> Result<Status, SignalError> {
    for _ in 0..attempts.get() {
        let status: u64;
        let condition: u32;
        unsafe {
            asm!(
                "sigp %r0, {address}, 0({order})",
                "ipm {condition}",
                "srl {condition}, 28",
                address = in(reg) u64::from(address.get()),
                order = in(reg_addr) u64::from(order as u8),
                inlateout("r0") 0u64 => status,
                in("r1") parameter,
                condition = lateout(reg) condition,
                options(nostack),
            );
        }
        match condition {
            0 => return Ok(Status::empty()),
            1 => return Ok(Status::from_bits_retain(status as u32)),
            2 => core::hint::spin_loop(),
            3 => {
                return Err(SignalError {
                    address,
                    order,
                    failure: SignalFailure::NotOperational,
                });
            }
            _ => unreachable!("GOT NON 2-BIT CC FROM SIGP (??)"),
        }
    }
    Err(SignalError {
        address,
        order,
        failure: SignalFailure::Busy { attempts },
    })
}
