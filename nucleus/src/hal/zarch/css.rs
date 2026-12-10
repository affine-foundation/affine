// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

//! Channel subsystem discovery and command-mode I/O.

mod dma;
mod eckd;
mod instruction;
mod program;
mod reports;
mod transfer;

pub(crate) use dma::DmaBuffer;
pub(crate) use eckd::{ReadKind, RecordAddress};
pub(crate) use program::{Command, STAGED_DATA_BYTES};
pub(crate) use reports::{ChannelReports, ReportScope};
pub(crate) use transfer::{
    Completion, Error, Input, Listener, Quarantined, QuarantinedConfiguration, ROUTES, ResetError,
    StartError, Transfer, ready_routes,
};

#[cfg(feature = "ipl-tests")]
pub(crate) use transfer::ipl::run as ipl_test;

pub(crate) fn initialize(context: &mut KernelContext<'_>) {
    if transfer::initialize(context).is_err() {
        crate::sys::panic::terminate(Some(affine_messages::ids::AFNHLIO004E));
    }
    if enable_multiple_sets() {
        reports::enable_multiple_sets();
        SCAN_END.store(CssScan::END_CURSOR, Ordering::Release);
    }
}

use crate::{
    hal::zarch::cpu::{fixup, irq},
    sync::KernelContext,
    sys::logging::log,
};
use affine_uf::{
    bootstrap::IplDevice,
    device::{CssDeviceInfo, CssScan},
    status::StatusCode,
};
use core::{
    arch::asm,
    sync::atomic::{AtomicU32, AtomicU64, Ordering},
};
use instruction::{Condition, PMCW_DEVICE_NUMBER_VALID, PMCW_SUBCHANNEL_TYPE, Schib, SubchannelId};

const SCAN_STEPS: u32 = 64;
const SET_SIZE: u32 = 1 << 16;
static SCAN_END: AtomicU32 = AtomicU32::new(SET_SIZE);
static CLAIMED: [AtomicU64; CssScan::END_CURSOR as usize / 64] =
    [const { AtomicU64::new(0) }; CssScan::END_CURSOR as usize / 64];

impl Schib {
    fn device(&self, id: SubchannelId) -> Option<CssDeviceInfo> {
        let device_word = self.0[1];
        if device_word & PMCW_DEVICE_NUMBER_VALID == 0 || self.0[6] & PMCW_SUBCHANNEL_TYPE != 0 {
            return None;
        }
        let paths = self.0[3];
        Some(CssDeviceInfo {
            set: id.set,
            subchannel: id.number,
            device_number: device_word as u16,
            installed_paths: self.0[2] as u8,
            available_paths: paths as u8,
            operational_paths: (paths >> 8) as u8,
        })
    }
}

fn store_subchannel(cursor: u32, schib: &mut Schib) -> Result<Option<CssDeviceInfo>, StatusCode> {
    let id = SubchannelId {
        set: (cursor >> 16) as u8,
        number: cursor as u16,
    };
    match instruction::store(id, schib) {
        Condition::Accepted => Ok(schib.device(id)),
        Condition::NotOperational => Ok(None),
        _ => Err(StatusCode::DEVICE_ERROR),
    }
}

pub(crate) fn ipl_device(schid: u32, device_type: u16) -> IplDevice {
    if device_type != 0
        && let Some(id) = SubchannelId::from_operand(schid)
    {
        let cursor = (u32::from(id.set) << 16) | u32::from(id.number);
        if cursor < SCAN_END.load(Ordering::Acquire)
            && let Ok(Some(device)) = store_subchannel(cursor, &mut Schib::new())
        {
            if let Err(error) = irq::with_disabled(|| transfer::retire_ipl_route(id, device)) {
                log!(error.record(device));
                return IplDevice::Unavailable;
            }
            return IplDevice::Css {
                device_type,
                device,
            };
        }
    }
    IplDevice::Unavailable
}

const CHSC_SET_DYNAMIC_ACTIVATION: u16 = 0x0031;
const CHSC_ENABLE_MULTIPLE_SETS: u16 = 0x0002;
const CHSC_REQUEST_BYTES: u16 = 0x0400;
const CHSC_RESPONSE_OK: u16 = 0x0001;

#[repr(C, align(4096))]
struct ChscArea([u16; 2048]);

fn enable_multiple_sets() -> bool {
    let mut area = ChscArea([0; 2048]);
    area.0[0] = CHSC_REQUEST_BYTES;
    area.0[1] = CHSC_SET_DYNAMIC_ACTIVATION;
    area.0[3] = CHSC_ENABLE_MULTIPLE_SETS;
    let condition: u32;

    // SAFETY: CHSC uses the same page for the request and response. The BSP is the sole caller during IPL.
    unsafe {
        asm!(
            ".insn rre,0xb25f0000,{area},0",
            "2: ipm {condition}",
            "srl {condition},28",
            "j 4f",
            "3: lhi {condition},3",
            "4:",
            fixup::entry!("2b", "3b", "{operation}"),
            area = in(reg_addr) core::ptr::from_mut(&mut area),
            condition = lateout(reg) condition,
            operation = const fixup::OPERATION_EXCEPTION,
            options(nostack),
        );
    }
    let response = usize::from(CHSC_REQUEST_BYTES / 2);
    condition & 3 == 0 && area.0[response] >= 8 && area.0[response + 1] == CHSC_RESPONSE_OK
}

pub(crate) fn scan(cursor: u32) -> Result<CssScan, StatusCode> {
    if cursor > CssScan::END_CURSOR {
        return Err(StatusCode::INVALID_ARGUMENT);
    }
    let end = SCAN_END.load(Ordering::Acquire);
    let next = (cursor + SCAN_STEPS).min(end);
    let mut schib = Schib::new();
    // CC 3 describes this ID. Later IDs can still be populated.
    for id in cursor..next {
        if let Some(info) = store_subchannel(id, &mut schib)? {
            return Ok(CssScan::Device(info));
        }
    }
    Ok(if next == end {
        CssScan::End
    } else {
        CssScan::Continue(next)
    })
}

/// Held for the lifetime of the Device, including references kept by
/// active, listening, or quarantined routes.
pub(crate) struct Claim(u32);

impl Claim {
    pub(crate) fn acquire(id: u32, expected: u16) -> Result<(Self, CssDeviceInfo), StatusCode> {
        if id >= SCAN_END.load(Ordering::Acquire) {
            return Err(StatusCode::INVALID_ARGUMENT);
        }
        let (word, mask) = Self::bit(id);
        if word.fetch_or(mask, Ordering::AcqRel) & mask != 0 {
            return Err(StatusCode::BUSY);
        }
        let claim = Self(id);
        let info = store_subchannel(id, &mut Schib::new())?
            .filter(|info| info.device_number == expected)
            .ok_or(StatusCode::VALUE_CHANGED)?;
        Ok((claim, info))
    }

    fn bit(id: u32) -> (&'static AtomicU64, u64) {
        (&CLAIMED[id as usize / 64], 1 << (id % 64))
    }
}

impl Drop for Claim {
    fn drop(&mut self) {
        let (word, mask) = Self::bit(self.0);
        word.fetch_and(!mask, Ordering::Release);
    }
}
