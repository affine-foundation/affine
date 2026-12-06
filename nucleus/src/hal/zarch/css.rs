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
pub(crate) use eckd::RecordAddress;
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
}

use crate::{hal::zarch::cpu::fixup, sync::KernelContext};
use affine_uf::device::CssDeviceInfo;
use core::arch::asm;
use instruction::{Condition, PMCW_DEVICE_NUMBER_VALID, PMCW_SUBCHANNEL_TYPE, Schib, SubchannelId};

const MAX_SUBCHANNEL_SET: u8 = 3;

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

#[derive(Debug)]
pub(crate) struct StoreError {
    pub(crate) set: u8,
    pub(crate) number: u16,
    pub(crate) condition: u8,
}

fn store_subchannel(id: SubchannelId, schib: &mut Schib) -> Result<bool, StoreError> {
    match instruction::store(id, schib) {
        Condition::Accepted => Ok(true),
        Condition::NotOperational => Ok(false),
        condition => Err(StoreError {
            set: id.set,
            number: id.number,
            condition: condition.code(),
        }),
    }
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

/// Discover valid I/O subchannels. Each set has a contiguous assigned range,
/// so CC 3 ends the set. An invalid device number within it is a vacant slot.
pub(crate) fn discover(
    context: &mut KernelContext<'_>,
    mut visit: impl FnMut(&mut KernelContext<'_>, CssDeviceInfo) -> bool,
) -> Result<(), StoreError> {
    let last_set = if enable_multiple_sets() {
        reports::enable_multiple_sets();
        MAX_SUBCHANNEL_SET
    } else {
        0
    };
    let mut schib = Schib::new();
    for set in 0..=last_set {
        for number in 0..=u16::MAX {
            let id = SubchannelId { set, number };
            if !store_subchannel(id, &mut schib)? {
                break;
            }
            if let Some(device) = schib.device(id)
                && !visit(context, device)
            {
                return Ok(());
            }
        }
    }
    Ok(())
}
