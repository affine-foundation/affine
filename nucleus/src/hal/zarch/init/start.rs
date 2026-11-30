// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

use crate::hal::zarch::cpu::{
    clock::{ClockError, MONOTONIC_CLOCK, TimingFacilities, WallClockError, host_utc_now},
    ctlreg, facility,
    inventory::{CPUS, CpuError},
    ipi::{self, IpiError},
    irq,
    percpu::PerCpu,
    sclp,
};
use crate::hal::zarch::init::protocol;
use crate::libk::cmdline::{CMDLINE_HAL_CLOCK, CommandLine, LookupError};
use crate::mm::boot::{
    BootMemory, BootMemoryError, BootMemoryLayout, PAGE_SIZE, ZXFL_LOW_STORAGE_END,
};
use crate::mm::dat::Dat;
use crate::mm::hhdm::{Hhdm, HhdmError, KERNEL_VIRTUAL_OFFSET};
use crate::sync::KernelContext;
use crate::sys::logging::{self, WallClockSource, log, trace};
use affine_abi::address::{VirtAddr, VirtRange};
use affine_messages::{Diagnostic, Record, ids};
use core::{mem::size_of, ptr, slice};

unsafe extern "C" {
    #[link_name = "ld!__affine_vma_start"]
    static IMAGE_START: u8;
    #[link_name = "ld!__affine_vma_end"]
    static IMAGE_END: u8;
}

/// Resources prepared by IPL for the execution stage. The entry frame still
/// owns the storage backing the boot memory ledger.
pub(crate) struct IplState<'a> {
    pub(crate) boot_memory: BootMemory<'a>,
    pub(crate) dat: Dat,
    pub(crate) bsp: &'static PerCpu,
    pub(crate) command_line: CommandLine<'a>,
    pub(crate) protocol: protocol::ValidatedProtocol<'a>,
    pub(crate) linked_image: VirtRange,
}

pub(super) unsafe fn initialize(
    protocol_pointer: *const protocol::Protocol,
    layout: &mut BootMemoryLayout,
) -> Result<IplState, IplError> {
    if protocol_pointer.is_null() {
        return Err(IplError::NullProtocol);
    }
    if !protocol_pointer.is_aligned() {
        return Err(IplError::MisalignedProtocol);
    }

    let handoff = VirtAddr::new(protocol_pointer.addr() as u64);
    let protocol = unsafe { &*protocol_pointer };
    let hhdm = Hhdm::new(KERNEL_VIRTUAL_OFFSET, protocol.hhdm_phys_coverage_end)
        .map_err(IplError::Hhdm)?;
    hhdm.virtual_to_physical(
        VirtRange::from_start_len(handoff, size_of::<protocol::Protocol>() as u64)
            .map_err(|error| IplError::BootMemory(BootMemoryError::Range(error)))?,
    )
    .map_err(IplError::Hhdm)?;
    let validated = protocol.validate(hhdm).map_err(IplError::Protocol)?;
    validate_dat_root(protocol)?;

    let map = validated.memory_map_virtual().start().get() as *const protocol::MemRegion;
    let map_len = validated.protocol().mem_map_count as usize;
    let memory_map = unsafe { slice::from_raw_parts(map, map_len) };
    let linked_image = VirtRange::new(
        VirtAddr::new(ptr::addr_of!(IMAGE_START).addr() as u64),
        VirtAddr::new(ptr::addr_of!(IMAGE_END).addr() as u64),
    )
    .map_err(|_| IplError::BootMemory(BootMemoryError::KernelExtent))?;
    let mut boot_memory =
        BootMemory::from_ipl(layout, validated, memory_map, handoff, linked_image)
            .map_err(IplError::BootMemory)?;
    let dat = unsafe { Dat::from_ipl(hhdm) };

    let cpu = CPUS
        .initialize(validated, &mut boot_memory)
        .map_err(IplError::Cpu)?;
    let command_line = unsafe { command_line(validated) };
    logging::configure_trace(&command_line);
    unsafe {
        KernelContext::enter(cpu, |context| match sclp::initialize(context) {
            Ok(true) => trace!(Hal, "SCLP LINE CONSOLE READY"),
            Ok(false) => trace!(Hal, "SCLP LINE OUTPUT UNAVAILABLE"),
            Err(error) => trace!(Hal, "SCLP EVENT MASK FAILED {:?}", error),
        });
    }
    trace!(
        Hal,
        "IPL CPU ADDRESS {:04X} PREFIX {:08X} DISCOVERED CPUS {}",
        cpu.address.get(),
        cpu.prefix,
        CPUS.count()
    );
    let timing = TimingFacilities::detect(&cpu.facilities);
    let clock = &MONOTONIC_CLOCK;
    let elapsed = clock
        .initialize(&timing)
        .and_then(|()| clock.elapsed_ns(&timing));
    match elapsed {
        Ok(_) => {}
        Err(error) => log!(error),
    }
    let allow_host_tod = host_tod_requested(&command_line);
    initialize_log_clock(&timing, &cpu.facilities, elapsed, allow_host_tod);
    CPUS.start_secondaries(&mut boot_memory, hhdm, clock, &timing)
        .map_err(IplError::Cpu)?;
    // APs are online and the external-call subclass has a local handler.
    unsafe {
        KernelContext::enter(cpu, |context| {
            irq::with_external_enabled(|| {
                ipi::ipl_self_test(&command_line, &CPUS, context, clock, &timing)
            })
        })
    }
    .map_err(IplError::Ipi)?;
    Ok(IplState {
        boot_memory,
        dat,
        bsp: cpu,
        command_line,
        protocol: validated,
        linked_image,
    })
}

/// The validated command line must have readable backing throughout the borrow.
unsafe fn command_line(ipl: protocol::ValidatedProtocol<'_>) -> CommandLine<'_> {
    if ipl.command_line().is_none() {
        return CommandLine::new(b"");
    }
    let protocol = ipl.protocol();
    let bytes = unsafe {
        slice::from_raw_parts(
            protocol.cmdline_addr as *const u8,
            protocol.cmdline_len as usize,
        )
    };
    CommandLine::new(bytes)
}

fn host_tod_requested(command_line: &CommandLine<'_>) -> bool {
    match command_line.value(CMDLINE_HAL_CLOCK) {
        Ok(Some(b"host-tod")) => return true,
        Ok(None) => {}
        Ok(Some(_)) => log!(AFNHLTM015W),
        Err(LookupError::MissingValue) => log!(AFNHLTM016W),
        Err(LookupError::DuplicateKey) => log!(AFNHLTM017W),
    }
    false
}

fn initialize_log_clock(
    timing: &TimingFacilities,
    facilities: &facility::FacilityList,
    elapsed: Result<u64, ClockError>,
    allow_host_tod: bool,
) {
    match timing.utc_now() {
        Ok(_) => {
            logging::set_wall_clock_source(WallClockSource::Stp);
            return;
        }
        Err(WallClockError::Clock(ClockError::PtffUnavailable))
            if elapsed == Err(ClockError::PtffUnavailable) => {}
        Err(error) => log!(error),
    }
    if allow_host_tod {
        match host_utc_now(facilities) {
            Ok(_) => {
                logging::set_wall_clock_source(WallClockSource::HostTod);
                log!(AFNHLTM014W);
            }
            Err(error) => log!(error),
        }
    }
}

fn validate_dat_root(protocol: &protocol::Protocol) -> Result<(), IplError> {
    let (primary, home) = unsafe { (ctlreg::Cr1::read(), ctlreg::Cr13::read()) };
    let root = home.origin() * PAGE_SIZE;
    let table_bytes = 4 * PAGE_SIZE;

    if primary.0 != home.0
        || primary.0.into_bits() != protocol.cr1_snapshot
        || home.0.into_bits() != protocol.cr13_snapshot
        || home.real_space_ctl()
        || home.designation_type_ctl() != 3
        || home.table_length() != 3
        || root < 8192
        || !root.is_multiple_of(table_bytes)
        || root > ZXFL_LOW_STORAGE_END - table_bytes
    {
        return Err(IplError::DatRoot);
    }
    Ok(())
}

#[derive(Debug)]
pub(super) enum IplError {
    NullProtocol,
    MisalignedProtocol,
    Hhdm(HhdmError),
    Protocol(protocol::ProtocolValidationError),
    BootMemory(BootMemoryError),
    DatRoot,
    Cpu(CpuError),
    Ipi(IpiError),
}

impl Diagnostic for IplError {
    fn record(&self) -> Record {
        match self {
            Self::NullProtocol => ids::AFNHLIN004E,
            Self::MisalignedProtocol => ids::AFNHLIN005E,
            Self::Hhdm(error) => error.record(),
            Self::Protocol(error) => error.record(),
            Self::BootMemory(error) => error.record(),
            Self::DatRoot => ids::AFNHLIN038E,
            Self::Cpu(error) => error.record(),
            Self::Ipi(error) => error.record(),
        }
    }
}
