// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

use super::psw::ZPsw;
use crate::mm::hhdm::KERNEL_VIRTUAL_OFFSET;
use affine_abi::crash;
use core::arch::asm;
use core::mem::{offset_of, size_of};

pub const LOWCORE_SIZE: usize = 8192;

#[repr(C, align(8192))]
pub struct Lowcore {
    pub ipl_psw: [u8; 8],
    pub ipl_ccw1: [u8; 8],
    pub ipl_ccw2: [u8; 8],
    _pad_0018: [u8; 104],
    pub external_int_parameter: u32,
    pub cpu_addr: u16,
    pub external_interruption_code: u16,
    pub svc_instruction_length: u16,
    pub svc_interruption_code: u16,
    pub pgm_interruption_id: u32,
    pub exception_code: u32,
    pub monitor_class_number: u16,
    pub per_code: u16,
    pub per_address: u64,
    pub exception_address_id: u8,
    pub per_access_id: u8,
    pub operation_access_id: u8,
    pub arch_mode_id: u8,
    _pad_00a4: [u8; 4],
    pub translation_except_id: u64,
    pub monitor_code: u64,
    pub io_interruption_code: [u8; 12],
    _pad_00c4: [u8; 4],
    pub facility_list: u32,
    _pad_00cc: [u8; 28],
    pub mcck_interruption_code: u64,
    _pad_00f0: [u8; 4],
    pub external_damage_code: u32,
    pub failing_storage_address: u64,
    pub monitor_counter_array_origin: u64,
    pub monitor_ctr_array_size: u32,
    pub monitor_exception_count: u32,
    pub breaking_event_address: u64,
    _pad_0118: [u8; 8],
    pub restart_old_psw: ZPsw,
    pub external_old_psw: ZPsw,
    pub svc_old_psw: ZPsw,
    pub program_old_psw: ZPsw,
    pub mcck_old_psw: ZPsw,
    pub io_old_psw: ZPsw,
    _pad_0180: [u8; 32],
    pub restart_new_psw: ZPsw,
    pub external_new_psw: ZPsw,
    pub svc_new_psw: ZPsw,
    pub program_new_psw: ZPsw,
    pub mcck_new_psw: ZPsw,
    pub io_new_psw: ZPsw,
    pub save_area_sync: [u64; 8],
    pub stack_canary: u64,
    pub return_psw_temp: ZPsw,
    _pad_0258: [u8; 40],
    pub save_area_restart: u64,
    pub pcpu: u64,
    pub return_psw: ZPsw,
    pub return_mcck_psw: ZPsw,
    pub last_break: u64,
    pub sys_enter_timer: u64,
    pub mcck_enter_timer: u64,
    pub exit_timer: u64,
    pub user_timer: u64,
    pub guest_timer: u64,
    pub system_timer: u64,
    pub hardirq_timer: u64,
    pub softirq_timer: u64,
    pub steal_timer: u64,
    pub avg_steal_timer: u64,
    pub last_update_timer: u64,
    pub last_update_clock: u64,
    pub int_clock: [u8; 16],
    pub clock_comparator: u64,
    pub ap_cr0: u64,
    pub ap_cr13: u64,
    pub current_domain: u64,
    pub kernel_stack: u64,
    pub async_stack: u64,
    pub nodat_stack: u64,
    pub restart_stack: u64,
    pub mcck_stack: u64,
    pub restart_fn: u64,
    pub restart_data: u64,
    pub restart_source: u32,
    pub restart_flags: u32,
    pub kernel_asce: u64,
    pub user_asce: u64,
    pub lpp: u32,
    pub current_pid: u32,
    pub cpu_id: u16,
    _pad_03a2: [u8; 10],
    pub spinlock_lockval: u32,
    pub spinlock_index: u32,
    _pad_03b4: [u8; 76],
    pub percpu_ptr: u64,
    pub irq_gprs: [u64; 16],
    pub ap_program_psw: ZPsw,
    pub ap_restart_psw: ZPsw,
    pub program_gprs: [u64; 16],
    _pad_0528: [u8; 3208],
    pub mcck_save_area_designation: u64,
    _pad_11b8: [u8; 72],
    pub floating_pt_save_area: [u64; 16],
    pub gpregs_save_area: [u64; 16],
    /// Shares storage with the fixed logout area (PoP 4864..4879).
    pub psw_save_area: ZPsw,
    _pad_1310: [u8; 8],
    pub prefixreg_save_area: u32,
    pub fpt_creg_save_area: u32,
    _pad_1320: [u8; 4],
    pub tod_progreg_save_area: u32,
    pub cpu_timer_save_area: [u32; 2],
    pub clock_comp_save_area: [u32; 2],
    pub last_break_save_area: u64,
    pub access_regs_save_area: [u32; 16],
    pub cregs_save_area: [u64; 16],
    pub crash_record: [u8; crash::SIZE],
    pub crypto_counter_designation: u64,
    pub aic_designation: u64,
    _pad_1510: [u8; 752],
    pub transactional_diagnostic_block: [u8; 256],
    _pad_1900: [u8; 1792],
}
macro_rules! assert_layout {
    ($($field:ident = $offset:expr),+ $(,)?) => {
        const _: () = {
            assert!(size_of::<Lowcore>() == LOWCORE_SIZE);
            assert!(align_of::<Lowcore>() == LOWCORE_SIZE);
            $(assert!(offset_of!(Lowcore, $field) == $offset);)+
        };
    };
}

assert_layout! {
    ipl_psw = 0, ipl_ccw1 = 8, ipl_ccw2 = 16,
    external_int_parameter = 128, cpu_addr = 132, external_interruption_code = 134,
    svc_instruction_length = 136, svc_interruption_code = 138,
    pgm_interruption_id = 140, exception_code = 144,
    monitor_class_number = 148, per_code = 150, per_address = 152,
    exception_address_id = 160, per_access_id = 161, operation_access_id = 162,
    arch_mode_id = 163, translation_except_id = 168, monitor_code = 176,
    io_interruption_code = 184, facility_list = 200,
    mcck_interruption_code = 232, external_damage_code = 244,
    failing_storage_address = 248, monitor_counter_array_origin = 256,
    monitor_ctr_array_size = 264, monitor_exception_count = 268,
    breaking_event_address = 272,
    restart_old_psw = 288, external_old_psw = 304, svc_old_psw = 320,
    program_old_psw = 336, mcck_old_psw = 352, io_old_psw = 368,
    restart_new_psw = 416, external_new_psw = 432, svc_new_psw = 448,
    program_new_psw = 464, mcck_new_psw = 480, io_new_psw = 496,
    save_area_sync = 512, stack_canary = 576, return_psw_temp = 584,
    save_area_restart = 640, pcpu = 648, return_psw = 656, return_mcck_psw = 672,
    last_break = 688, sys_enter_timer = 696, mcck_enter_timer = 704,
    exit_timer = 712, user_timer = 720, guest_timer = 728, system_timer = 736,
    hardirq_timer = 744, softirq_timer = 752, steal_timer = 760,
    avg_steal_timer = 768, last_update_timer = 776, last_update_clock = 784,
    int_clock = 792, clock_comparator = 808, ap_cr0 = 816, ap_cr13 = 824,
    current_domain = 832, kernel_stack = 840, async_stack = 848,
    nodat_stack = 856, restart_stack = 864, mcck_stack = 872,
    restart_fn = 880, restart_data = 888, restart_source = 896,
    restart_flags = 900, kernel_asce = 904, user_asce = 912, lpp = 920,
    current_pid = 924, cpu_id = 928, spinlock_lockval = 940,
    spinlock_index = 944, percpu_ptr = 1024, irq_gprs = 1032,
    ap_program_psw = 1160, ap_restart_psw = 1176, program_gprs = 1192,
    mcck_save_area_designation = 4528, floating_pt_save_area = 4608,
    gpregs_save_area = 4736, psw_save_area = 4864, prefixreg_save_area = 4888,
    fpt_creg_save_area = 4892, tod_progreg_save_area = 4900,
    cpu_timer_save_area = 4904, clock_comp_save_area = 4912,
    last_break_save_area = 4920, access_regs_save_area = 4928,
    cregs_save_area = 4992, crash_record = crash::OFFSET,
    crypto_counter_designation = 5376, aic_designation = 5384,
    transactional_diagnostic_block = 6144,
}

pub(super) const fn current() -> *mut Lowcore {
    KERNEL_VIRTUAL_OFFSET as *mut Lowcore
}

pub(super) fn prefix() -> u32 {
    let mut prefix = 0u32;
    // STPX stores one word to the aligned stack operand.
    unsafe {
        asm!("stpx 0({dst})", dst = in(reg_addr) &mut prefix, options(nostack, preserves_flags));
    }
    prefix
}

pub(super) fn cpu_address() -> u16 {
    let mut address = 0u16;
    // STAP stores one halfword to the aligned stack operand.
    unsafe {
        asm!("stap 0({dst})", dst = in(reg_addr) &mut address, options(nostack, preserves_flags));
    }
    address
}

pub(super) unsafe fn percpu_ptr() -> u64 {
    unsafe { core::ptr::addr_of!((*current()).percpu_ptr).read_volatile() }
}

pub(super) unsafe fn bind_percpu(ptr: u64) {
    // see above. Only Affine's programming slot is written.
    unsafe { core::ptr::addr_of_mut!((*current()).percpu_ptr).write_volatile(ptr) }
}

pub(super) unsafe fn ap_asce() -> u64 {
    unsafe { core::ptr::addr_of!((*current()).ap_cr13).read_volatile() }
}

pub(crate) fn save_crash_record(bytes: [u8; crash::SIZE]) {
    // The terminal owner writes its own lowcore. The record stays available
    // through the operator's storage inspection after disabled wait.
    let mut unpublished = bytes;
    unpublished[..crash::MAGIC.len()].fill(0);
    let slot = unsafe { &raw mut (*current()).crash_record };
    unsafe {
        slot.cast::<u64>().write_volatile(0);
        slot.write_volatile(unpublished);
        super::serialize_execution();
        slot.cast::<u64>()
            .write_volatile(u64::from_be_bytes(crash::MAGIC));
    }
    super::serialize_execution();
}

pub(crate) fn crash_record_saved() -> bool {
    let slot = unsafe { &raw const (*current()).crash_record };
    unsafe { slot.cast::<u64>().read_volatile() == u64::from_be_bytes(crash::MAGIC) }
}
