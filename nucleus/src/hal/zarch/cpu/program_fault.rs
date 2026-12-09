// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

use super::{
    ctlreg::{Asce, Cr1, Cr7},
    facility::{Facility, FacilityList},
    lowcore,
};
use affine_uf::fault::{Class, Flags};
use core::{num::NonZeroU64, ptr};

const PROTECTION: u16 = 0x04;
const DATA: u16 = 0x07;
const VECTOR_PROCESSING: u16 = 0x1b;
const PER_EVENT: u16 = 0x0080;
const TRANSACTION_ABORT: u16 = 0x0200;
const ASCE_ID_MASK: u64 = 0b11;
const PRIMARY_ASCE: u64 = 0b00;
const ACCESS_REGISTER_ASCE: u64 = 0b01;
const SECONDARY_ASCE: u64 = 0b10;
const DAT_OR_ACCESS_LIST_PROTECTION: u64 = 1 << 2;
const ACCESS_LIST_PROTECTION: u64 = 1 << 3;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ProgramFault {
    pub interruption: u32,
    pub saved_address: u64,
    pub class: Class,
    pub flags: Flags,
    pub instruction: u64,
    pub page: u64,
    pub syndrome: u64,
    pub(crate) space_incarnation: Option<NonZeroU64>,
}

impl ProgramFault {
    /// Capture only lowcore fields defined for this interruption.
    pub(super) fn capture(
        interruption: u32,
        saved_address: u64,
        access_regs: &[u32; 16],
        facilities: &FacilityList,
        fault_space_incarnation: impl FnOnce(Asce) -> Option<NonZeroU64>,
    ) -> Self {
        let code = interruption as u16 & !(PER_EVENT | TRANSACTION_ABORT);
        let translation = matches!(code, 0x10 | 0x11 | 0x38..=0x3b);
        let mut class = match code {
            PROTECTION => Class::Page,
            _ if translation => Class::Page,
            // Access-list and access-register translation exceptions.
            0x28..=0x2d => Class::Window,
            DATA | 0x08..=0x0f | VECTOR_PROCESSING | 0x1d => Class::Arithmetic,
            0x05 | 0x3d | 0x3e => Class::Hardware,
            _ => Class::Instruction,
        };
        let lc = lowcore::current();
        let mut flags = Flags::empty();
        let mut page = 0;
        let mut detail = 0;
        let mut retry = translation;
        let mut space_incarnation = None;
        if translation || code == PROTECTION {
            let teid = unsafe { ptr::addr_of!((*lc).translation_except_id).read_volatile() };
            // PoP 3-77 through 3-80. The protection cause controls whether
            // the page field is defined and the operation was suppressing.
            let affected_page = if translation {
                true
            } else if facilities.has(Facility::SideEffectAccess) {
                let cause = (((teid >> 7) & 1) << 2) | ((teid >> 2) & 3);
                match cause {
                    1 => {
                        retry = true;
                        flags |= Flags::STORE;
                        true
                    }
                    3 => {
                        flags |= Flags::STORE;
                        true
                    }
                    5 if facilities.has(Facility::InstructionExecProtection) => {
                        retry = true;
                        flags |= Flags::EXECUTE;
                        // For an instruction fetch this TEID field can be zero.
                        false
                    }
                    _ => false,
                }
            } else if teid & DAT_OR_ACCESS_LIST_PROTECTION != 0 {
                // Basic SOP guarantees a suppressing exception and an
                // effective address when bit 61 is set. DAT was on.
                retry = teid & ACCESS_LIST_PROTECTION == 0;
                flags |= Flags::STORE;
                true
            } else {
                false
            };
            if affected_page {
                // PoP 3-76 and 3-78 through 3-79. An AR-mode instruction
                // fetch can report the AR ASCE identifier with EAID zero.
                // AR0 selects the primary ASCE. ALETs zero and one select
                // the primary and secondary ASCEs directly (PoP, Fig. 5-12).
                let asce_id = teid & ASCE_ID_MASK;
                let alet = (asce_id == ACCESS_REGISTER_ASCE).then(|| {
                    let eaid = unsafe { ptr::addr_of!((*lc).exception_address_id).read_volatile() };
                    let ar = usize::from(eaid & 0xf);
                    if ar == 0 { 0 } else { access_regs[ar] }
                });
                let access_list_protection = code == PROTECTION
                    && teid & (ACCESS_LIST_PROTECTION | DAT_OR_ACCESS_LIST_PROTECTION)
                        == ACCESS_LIST_PROTECTION | DAT_OR_ACCESS_LIST_PROTECTION;
                if access_list_protection || alet.is_some_and(|alet| alet > 1) {
                    class = Class::Window;
                }
                if translation {
                    let asce = match (asce_id, alet) {
                        (PRIMARY_ASCE, _) | (ACCESS_REGISTER_ASCE, Some(0)) => {
                            Some(unsafe { Cr1::read() }.0)
                        }
                        (SECONDARY_ASCE, _) | (ACCESS_REGISTER_ASCE, Some(1)) => {
                            Some(unsafe { Cr7::read() }.0)
                        }
                        _ => None,
                    };
                    space_incarnation = asce.and_then(fault_space_incarnation);
                }
                page = teid & !0xfff;
                flags |= Flags::ADDRESS_VALID;
                if translation && facilities.has(Facility::AccessExcFetchStoreInd) {
                    flags |= match (teid >> 10) & 3 {
                        1 => Flags::STORE,
                        2 => Flags::FETCH,
                        _ => Flags::empty(),
                    };
                }
            }
        } else if matches!(code, DATA | VECTOR_PROCESSING) {
            // DXC/VXC is the last byte of the lowcore field at 144.
            detail = unsafe { ptr::addr_of!((*lc).exception_code).read_volatile() } as u8;
        }

        let ilc = u64::from((interruption >> 17) & 3) * 2;
        let instruction = if interruption as u16 & TRANSACTION_ABORT != 0 {
            None
        } else if translation || matches!(code, 0x29..=0x2d | 0x2f | 0x3d) {
            // The old PSW already names the nullified instruction.
            Some(saved_address)
        } else if !matches!(code, 0 | 0x1c) && ilc != 0 {
            // Suppressed, terminated and completed instructions advance the
            // old PSW. A pure PER event has no such guarantee.
            Some(saved_address.wrapping_sub(ilc))
        } else {
            None
        };
        flags.set(Flags::INSTRUCTION_VALID, instruction.is_some());
        flags.set(Flags::RETRYABLE, retry && instruction.is_some());
        Self {
            interruption,
            saved_address,
            class,
            flags,
            instruction: instruction.unwrap_or(0),
            page,
            syndrome: u64::from(interruption) | (u64::from(detail) << 32),
            space_incarnation,
        }
    }
}
