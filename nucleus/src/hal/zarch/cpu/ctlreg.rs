// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

#![allow(dead_code)]

use crate::hal::zarch::cpu::facility;
use bitfield_struct::bitfield;
use core::arch::asm;
use core::ops::{Deref, DerefMut};

pub trait ControlReg: Copy + Sized {
    const REG: u8;

    fn from_bits(bits: u64) -> Self;
    fn into_bits(self) -> u64;

    unsafe fn read() -> Self;

    unsafe fn write(self);
}

macro_rules! impl_ctl_reg {
    ($ty:ty, $reg:literal) => {
        impl ControlReg for $ty {
            const REG: u8 = $reg;

            #[inline(always)]
            fn from_bits(bits: u64) -> Self {
                <$ty>::from_bits(bits)
            }

            #[inline(always)]
            fn into_bits(self) -> u64 {
                <$ty>::into_bits(self)
            }

            #[inline(always)]
            unsafe fn read() -> Self {
                unsafe { <$ty>::read() }
            }

            #[inline(always)]
            unsafe fn write(self) {
                unsafe { <$ty>::write(self) }
            }
        }

        impl $ty {
            pub const REG: u8 = $reg;

            #[inline(always)]
            pub unsafe fn read() -> Self {
                let mut val: u64 = 0;
                unsafe {
                    asm!(
                        concat!("stctg ", $reg, ",", $reg, ",0({ptr})"),
                        ptr = in(reg_addr) &mut val,
                        options(nostack),
                    );
                }
                Self::from_bits(val)
            }

            #[inline(always)]
            pub unsafe fn write(self) {
                let val = self.into_bits();
                unsafe {
                    asm!(
                        concat!("lctlg ", $reg, ",", $reg, ",0({ptr})"),
                        ptr = in(reg_addr) &val,
                        options(nostack, readonly),
                    );
                }
            }
        }
    };
}

#[inline(always)]
pub unsafe fn read_range<const LOW: u8, const HIGH: u8>(dst: &mut [u64]) {
    const {
        assert!(LOW <= HIGH && HIGH <= 15, "invalid control register range");
    }
    let count = (HIGH - LOW + 1) as usize;
    assert!(dst.len() >= count, "buffer too small for CR range");

    unsafe {
        asm!(
            "stctg {low}, {high}, 0({ptr})",
            low = const LOW,
            high = const HIGH,
            ptr = in(reg_addr) dst.as_mut_ptr(),
            options(nostack),
        );
    }
}

#[inline(always)]
pub unsafe fn write_range<const LOW: u8, const HIGH: u8>(src: &[u64]) {
    const {
        assert!(LOW <= HIGH && HIGH <= 15, "invalid control register range");
    }
    let count = (HIGH - LOW + 1) as usize;
    assert!(src.len() >= count, "buffer too small for CR range");

    unsafe {
        asm!(
            "lctlg {low}, {high}, 0({ptr})",
            low = const LOW,
            high = const HIGH,
            ptr = in(reg_addr) src.as_ptr(),
            options(nostack, readonly),
        );
    }
}

#[bitfield(u64, order = Msb)]
#[derive(PartialEq, Eq)]
pub struct Cr0 {
    #[bits(8)]  _r0: u8,
    pub transactional_exec_control: bool,              // bit 8
    pub transactional_exec_interruption_override: bool,// bit 9
    pub clock_comparator_sign_control: bool,           // bit 10
    #[bits(2)]  _r1: u8,
    pub cryptography_counter_control: bool,            // bit 13
    pub processor_activity_extension_ctl: bool,        // bit 14
    pub measurement_cnt_extr_auth_ctl: bool,           // bit 15
    #[bits(14)] _r2: u16,
    pub warning_track_ssm: bool,                       // bit 30
    #[bits(1)]  _r3: bool,
    pub trace_tod_clock_control: bool,                 // bit 32
    pub ssm_suppression_control: bool,                 // bit 33
    pub tod_clock_sync_control: bool,                  // bit 34
    pub low_address_protection_control: bool,          // bit 35
    pub extraction_auth_control: bool,                 // bit 36
    pub secondary_space_control: bool,                 // bit 37
    pub fetch_protection_override_ctl: bool,           // bit 38
    pub storage_protection_override_ctl: bool,         // bit 39
    pub edat_enablement_control: bool,                 // bit 40
    #[bits(2)]  _r4: u8,
    pub inst_exec_prot_enablement_ctl: bool,           // bit 43
    pub asn_lx_reuse_ctl: bool,                        // bit 44
    pub afp_register_control: bool,                    // bit 45
    pub vector_enablement_control: bool,               // bit 46
    #[bits(1)]  _r5: bool,
    pub malfunction_alert_ssm: bool,                   // bit 48
    pub emerg_signal_ssm: bool,                        // bit 49
    pub ext_call_ssm: bool,                            // bit 50
    #[bits(1)]  _r6: bool,
    pub clock_comparator_ssm: bool,                    // bit 52
    pub cpu_timer_ssm: bool,                           // bit 53
    pub svc_signal_ssm: bool,                          // bit 54
    #[bits(2)]  _r7: u8,
    pub interrupt_key_ssm: bool,                       // bit 57
    pub measurement_alert_ssm: bool,                   // bit 58
    pub timing_alert_ssm: bool,                        // bit 59
    #[bits(4)]  _r8: u8,
}
impl_ctl_reg!(Cr0, 0);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AsceType {
    RegionTableDesignation,
    SegmentTableDesignation,
    RealSpaceDesignation,
}

#[bitfield(u64, order = Msb)]
#[derive(PartialEq, Eq)]
pub struct Asce {
    #[bits(52)] pub origin: u64,                  // bits 0..=51
    #[bits(2)]  _r0: u8,
    pub subspace_group_ctl: bool,                 // bit 54
    pub private_space_ctl: bool,                  // bit 55
    #[bits(1)]  _r1: bool,
    pub storage_alter_event_ctl: bool,            // bit 57
    pub real_space_ctl: bool,                     // bit 58
    #[bits(1)]  _r2: bool,
    #[bits(2)]  pub designation_type_ctl: u8,     // bits 60..=61
    #[bits(2)]  pub table_length: u8,             // bits 62..=63
}

impl Asce {
    #[inline]
    pub const fn asce_type(&self) -> AsceType {
        if self.real_space_ctl() {
            AsceType::RealSpaceDesignation
        } else if self.designation_type_ctl() == 0b00 {
            AsceType::SegmentTableDesignation
        } else {
            AsceType::RegionTableDesignation
        }
    }
}

macro_rules! define_asce_cr {
    ($name:ident, $reg:literal) => {
        #[repr(transparent)]
        #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
        pub struct $name(pub Asce);

        impl $name {
            #[inline(always)]
            pub const fn from_bits(bits: u64) -> Self {
                Self(Asce::from_bits(bits))
            }

            #[inline(always)]
            pub const fn into_bits(self) -> u64 {
                self.0.into_bits()
            }
        }

        impl Deref for $name {
            type Target = Asce;
            #[inline(always)]
            fn deref(&self) -> &Self::Target {
                &self.0
            }
        }

        impl DerefMut for $name {
            #[inline(always)]
            fn deref_mut(&mut self) -> &mut Self::Target {
                &mut self.0
            }
        }

        impl From<Asce> for $name {
            #[inline(always)]
            fn from(asce: Asce) -> Self {
                Self(asce)
            }
        }

        impl_ctl_reg!($name, $reg);
    };
}

define_asce_cr!(Cr1, 1);
define_asce_cr!(Cr7, 7);
define_asce_cr!(Cr13, 13);

#[bitfield(u64, order = Msb)]
#[derive(PartialEq, Eq)]
pub struct Cr2 {
    #[bits(33)] _r0: u64,
    #[bits(25)] pub dispatch_unit_ctl_table_origin: u32, // bits 33..=57
    #[bits(1)]  _r1: bool,
    pub guarded_stor_fac_enablement_ctl: bool,           // bit 59
    #[bits(1)]  _r2: bool,
    pub transaction_diagnostic_scope: bool,              // bit 61
    #[bits(2)]  pub transaction_diagnostic_ctl: u8,      // bits 62..=63
}
impl_ctl_reg!(Cr2, 2);

#[bitfield(u64, order = Msb)]
#[derive(PartialEq, Eq)]
pub struct Cr3 {
    #[bits(32)] pub secondary_asn_instance_num: u32, // bits 0..=31
    #[bits(16)] pub psw_key_mask: u16,               // bits 32..=47
    #[bits(16)] pub secondary_asn: u16,              // bits 48..=63
}
impl_ctl_reg!(Cr3, 3);

#[bitfield(u64, order = Msb)]
#[derive(PartialEq, Eq)]
pub struct Cr4 {
    #[bits(32)] pub primary_asn_instance_num: u32,   // bits 0..=31
    #[bits(16)] pub auth_index: u16,                 // bits 32..=47
    #[bits(16)] pub primary_asn: u16,                // bits 48..=63
}
impl_ctl_reg!(Cr4, 4);

#[bitfield(u64, order = Msb)]
#[derive(PartialEq, Eq)]
pub struct Cr5 {
    #[bits(33)] _r0: u64,
    #[bits(25)] pub primary_asn_origin: u32,         // bits 33..=57
    #[bits(6)]  _r1: u8,
}
impl_ctl_reg!(Cr5, 5);

#[bitfield(u64, order = Msb)]
#[derive(PartialEq, Eq)]
pub struct Cr6 {
    #[bits(32)] _r0: u32,
    #[bits(8)]  pub io_interruption_ssm: u8,         // bits 32..=39
    #[bits(24)] _r1: u32,
}
impl_ctl_reg!(Cr6, 6);

#[bitfield(u64, order = Msb)]
#[derive(PartialEq, Eq)]
pub struct Cr8 {
    #[bits(16)] _r0: u16,
    #[bits(16)] pub enhanced_monitor_masks: u16,     // bits 16..=31
    #[bits(16)] pub extended_auth_index: u16,        // bits 32..=47
    #[bits(16)] pub monitor_masks: u16,              // bits 48..=63
}
impl_ctl_reg!(Cr8, 8);

#[bitfield(u64, order = Msb)]
#[derive(PartialEq, Eq)]
pub struct Cr9 {
    #[bits(32)] _r0: u32,
    pub successful_branching_event_mask: bool,                // bit 32
    pub instruction_fetching_event_mask: bool,                // bit 33
    pub storage_alteration_event_mask: bool,                  // bit 34
    pub storage_key_alteration_event_mask: bool,              // bit 35
    pub store_using_real_address_event_mask: bool,            // bit 36
    pub zero_address_detection_event_mask: bool,              // bit 37
    pub transaction_end_event_mask: bool,                     // bit 38
    pub instruction_fetching_nullification_event_mask: bool,  // bit 39
    pub branch_address_ctl: bool,                             // bit 40
    pub per_event_suppression_ctl: bool,                      // bit 41
    pub storage_alteration_space_ctl: bool,                   // bit 42
    #[bits(21)] _r1: u32,
}
impl_ctl_reg!(Cr9, 9);

#[repr(transparent)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Cr10(pub u64);

impl Cr10 {
    pub const fn from_bits(bits: u64) -> Self { Self(bits) }
    pub const fn into_bits(self) -> u64 { self.0 }
}
impl_ctl_reg!(Cr10, 10);

#[repr(transparent)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Cr11(pub u64);

impl Cr11 {
    pub const fn from_bits(bits: u64) -> Self { Self(bits) }
    pub const fn into_bits(self) -> u64 { self.0 }
}
impl_ctl_reg!(Cr11, 11);

#[bitfield(u64, order = Msb)]
#[derive(PartialEq, Eq)]
pub struct Cr12 {
    pub branch_trace_ctl: bool,                      // bit 0
    pub mode_trace_ctl: bool,                        // bit 1
    #[bits(60)] pub trace_entry_address: u64,        // bits 2..=61
    pub asn_trace_ctl: bool,                         // bit 62
    pub explicit_trace_ctl: bool,                    // bit 63
}
impl_ctl_reg!(Cr12, 12);

#[bitfield(u64, order = Msb)]
#[derive(PartialEq, Eq)]
pub struct Cr14 {
    #[bits(34)] _r0: u64,
    pub extended_save_area_ctl: bool,                // bit 34
    pub channel_report_pending_subclass_mask: bool,  // bit 35
    pub recovery_subclass_mask: bool,                // bit 36
    pub degradation_subclass_mask: bool,             // bit 37
    pub external_damage_subclass_mask: bool,         // bit 38
    pub warning_subclass_mask: bool,                 // bit 39
    #[bits(2)]  _r1: u8,
    pub tod_clock_control_override_ctl: bool,        // bit 42
    #[bits(1)]  _r2: bool,
    pub asn_translation_ctl: bool,                   // bit 44
    #[bits(19)] pub asn_first_table_origin: u32,     // bits 45..=63
}
impl_ctl_reg!(Cr14, 14);

#[bitfield(u64, order = Msb)]
#[derive(PartialEq, Eq)]
pub struct Cr15 {
    #[bits(61)] pub linkage_stack_entry_address: u64, // bits 0..=60
    #[bits(3)]  _r0: u8,
}
impl_ctl_reg!(Cr15, 15);

pub fn init() {
    let mut cr0 = unsafe { Cr0::read() };
    cr0.set_afp_register_control(true);
    cr0.set_secondary_space_control(true);
    cr0.set_clock_comparator_ssm(true);
    cr0.set_cpu_timer_ssm(true);
    cr0.set_measurement_cnt_extr_auth_ctl(true);
    if facility::has(facility::Facility::AsnLxReuse) {
        cr0.set_asn_lx_reuse_ctl(true);
    }
    if facility::has(facility::Facility::InstructionExecProtection) {
        cr0.set_inst_exec_prot_enablement_ctl(true);
    }
    if facility::has(facility::Facility::Vector) {
        cr0.set_vector_enablement_control(true);
    }
    if facility::has(facility::Facility::TransactionalExec) {
        cr0.set_transactional_exec_control(true);
    }
    unsafe { cr0.write() };

    unsafe {
        Cr3::new().with_psw_key_mask(0xFFFF).write();
        Cr4::new().with_auth_index(0xFFFF).write();
    }

    let mut cr6 = unsafe { Cr6::read() };
    cr6.set_io_interruption_ssm(0xFF);
    unsafe { cr6.write() };

    let mut cr14 = unsafe { Cr14::read() };
    cr14.set_channel_report_pending_subclass_mask(true);
    cr14.set_recovery_subclass_mask(true);
    cr14.set_degradation_subclass_mask(true);
    cr14.set_external_damage_subclass_mask(true);
    cr14.set_warning_subclass_mask(true);
    unsafe { cr14.write() };
}