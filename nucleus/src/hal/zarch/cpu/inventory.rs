// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

use super::{
    clock::{MonotonicClock, TimingFacilities},
    ctlreg, facility, interrupt, lowcore, percpu, psw, serialize_execution, sigp, types,
};
use crate::hal::zarch::config::CONFIG_NR_CPUS;
use crate::mm::boot::{BootAllocError, BootMemory, PAGE_SIZE};
#[cfg(feature = "ipl-tests")]
use crate::sync::KernelContext;
use crate::sys::logging::log;
use crate::sys::panic::terminate;
use affine_ipl::protocol::ValidatedProtocol;
use affine_messages::{Diagnostic, Record, ids};
use affine_uf::{
    address::{Hhdm, HhdmError, PhysAddr, VirtAddr, VirtRange},
    machine::{CpuPlacement, CpuSummary, CpuTopology, CpuType},
};
use core::{
    arch::global_asm,
    mem::{offset_of, size_of},
    num::{NonZeroU16, NonZeroUsize},
    ptr,
    sync::atomic::{AtomicBool, AtomicPtr, AtomicU8, AtomicU16, AtomicU32, AtomicU64, Ordering},
};

use super::percpu::PerCpu;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CpuAddress(u16);

impl CpuAddress {
    pub const fn new(address: u16) -> Self {
        Self(address)
    }

    pub const fn get(self) -> u16 {
        self.0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LogicalCpuId(u16);

impl LogicalCpuId {
    pub const fn get(self) -> u16 {
        self.0
    }
}

const STOPPED: u8 = 0;
const STARTING: u8 = 1;
const READY_FOR_CALL: u8 = 2;
const ONLINE: u8 = 3;
const CANCELLING: u8 = 4;
const SIGP_ATTEMPTS: NonZeroU16 = NonZeroU16::new(256).unwrap();
const POLL_LIMIT: usize = 4_194_304;
const STOP_POLL_LIMIT: usize = 65_536;
const START_TIMEOUT_NS: u64 = 1_000_000_000;
const LOWCORE_BYTES: usize = lowcore::LOWCORE_SIZE;
const AP_STACK_BYTES: usize = 2 * types::STACK_SIZE + types::MCCK_STACK_SIZE;
const AP_PAGES: NonZeroUsize =
    NonZeroUsize::new((LOWCORE_BYTES + AP_STACK_BYTES) / PAGE_SIZE as usize).unwrap();

#[cfg(feature = "ipl-tests")]
pub fn prefix_storage_bytes(cpu: &PerCpu) -> u64 {
    if cpu.logical_id == CPUS.bsp_id() {
        LOWCORE_BYTES as u64
    } else {
        (LOWCORE_BYTES + AP_STACK_BYTES) as u64
    }
}

const _: () = {
    assert!(CONFIG_NR_CPUS < u16::MAX as usize);
    assert!(size_of::<PerCpu>() % align_of::<PerCpu>() == 0);
    assert!(align_of::<PerCpu>() <= PAGE_SIZE as usize);
    // Consecutive reservations must meet at an 8 KiB boundary so their
    // ranges coalesce in the boot allocator's owned extents.
    assert!(AP_STACK_BYTES.is_multiple_of(LOWCORE_BYTES));
};

struct CpuSlot {
    address: AtomicU16,
    prefix: AtomicU32,
    topology_flags: AtomicU64,
    topology_placement: AtomicU64,
    record: AtomicPtr<PerCpu>,
    state: AtomicU8,
}

impl CpuSlot {
    const EMPTY: Self = Self {
        address: AtomicU16::new(0),
        prefix: AtomicU32::new(0),
        topology_flags: AtomicU64::new(0),
        topology_placement: AtomicU64::new(0),
        record: AtomicPtr::new(ptr::null_mut()),
        state: AtomicU8::new(STOPPED),
    };

    fn address(&self) -> CpuAddress {
        CpuAddress::new(self.address.load(Ordering::Relaxed))
    }
}

/// IPL initializes one permanent slot for each logical CPU in handoff order.
pub struct CpuInventory {
    initialized: AtomicBool,
    count: AtomicU16,
    bsp: AtomicU16,
    slots: [CpuSlot; CONFIG_NR_CPUS],
}

pub(crate) static CPUS: CpuInventory = CpuInventory {
    initialized: AtomicBool::new(false),
    count: AtomicU16::new(0),
    bsp: AtomicU16::new(0),
    slots: [const { CpuSlot::EMPTY }; CONFIG_NR_CPUS],
};

impl CpuInventory {
    /// Call from the IPL CPU with the validated loader prefix and DAT setup.
    pub(in crate::hal::zarch) fn initialize(
        &'static self,
        ipl: ValidatedProtocol<'_>,
        memory: &mut BootMemory<'_>,
    ) -> Result<&'static PerCpu, CpuError> {
        let discovered = ipl.cpus();
        let slots = self
            .slots
            .get(..discovered.len())
            .ok_or(CpuError::Capacity {
                discovered: discovered.len(),
            })?;
        let bsp = LogicalCpuId(ipl.bsp_index());
        let slot = &slots[usize::from(bsp.get())];
        let address = lowcore::cpu_address();
        let expected = discovered[usize::from(bsp.get())].cpu_addr;
        if address != expected {
            return Err(CpuError::BspAddress {
                expected,
                actual: address,
            });
        }
        let prefix = lowcore::prefix();
        if u64::from(prefix) != ipl.protocol().lowcore_phys {
            return Err(CpuError::BspPrefix {
                expected: ipl.protocol().lowcore_phys,
                actual: prefix,
            });
        }
        if self.initialized.swap(true, Ordering::Relaxed) {
            return Err(CpuError::AlreadyInitialized);
        }
        let record_pages = size_of::<PerCpu>() * slots.len();
        let records = memory
            .allocate(
                NonZeroUsize::new(record_pages.div_ceil(PAGE_SIZE as usize)).unwrap(),
                NonZeroUsize::MIN,
                PhysAddr::new(ipl.hhdm().physical_coverage_end()),
            )?
            .virtual_range()
            .start()
            .get() as *mut PerCpu;
        let facilities = facility::detect()?;
        ctlreg::init_facilities(&facilities);
        for (index, (slot, cpu)) in slots.iter().zip(discovered).enumerate() {
            slot.address.store(cpu.cpu_addr, Ordering::Relaxed);
            let evidence = cpu.topology_evidence;
            let placement = evidence.has_placement().then_some(CpuPlacement {
                drawer: cpu.drawer_id,
                book: cpu.book_id,
                socket: cpu.socket_id,
                core_group: cpu.core_id,
                smt: cpu.smt_id,
            });
            let [flags, placement, _] = CpuTopology {
                address: cpu.cpu_addr,
                online: false,
                engine: if placement.is_some() {
                    cpu.kind
                } else {
                    CpuType::UNKNOWN
                },
                evidence,
                placement,
            }
            .words();
            slot.topology_flags.store(flags, Ordering::Relaxed);
            slot.topology_placement.store(placement, Ordering::Relaxed);
            slot.record
                .store(records.wrapping_add(index), Ordering::Relaxed);
        }
        self.bsp.store(bsp.get(), Ordering::Relaxed);
        slot.prefix.store(prefix, Ordering::Relaxed);
        let record = slot.record.load(Ordering::Relaxed);
        // IPL owns this allocation and publishes it only after construction.
        let cpu = unsafe { percpu::bind(record, bsp, slot.address(), prefix, facilities) };
        slot.state.store(ONLINE, Ordering::Release);
        self.count.store(discovered.len() as u16, Ordering::Release);
        Ok(cpu)
    }

    pub(crate) fn count(&self) -> usize {
        usize::from(self.count.load(Ordering::Acquire))
    }

    fn slots(&self) -> &[CpuSlot] {
        &self.slots[..self.count()]
    }

    pub(crate) fn summary(&self) -> CpuSummary {
        let slots = self.slots();
        CpuSummary {
            discovered: slots.len() as u16,
            online: slots
                .iter()
                .filter(|slot| slot.state.load(Ordering::Acquire) == ONLINE)
                .count() as u16,
            bsp: self.bsp_id().get(),
        }
    }

    pub(crate) fn topology(&self, index: u16) -> Option<CpuTopology> {
        let slot = self.slots().get(usize::from(index))?;
        let flags = slot.topology_flags.load(Ordering::Relaxed);
        let placement = slot.topology_placement.load(Ordering::Relaxed);
        let mut topology = CpuTopology::from_words([flags, placement, 0])?;
        topology.online = slot.state.load(Ordering::Acquire) == ONLINE;
        Some(topology)
    }

    pub(crate) fn bsp_id(&self) -> LogicalCpuId {
        LogicalCpuId(self.bsp.load(Ordering::Relaxed))
    }

    pub(crate) fn online_index(&self, index: u16) -> Option<&PerCpu> {
        self.online(LogicalCpuId(index))
    }

    pub(crate) fn online(&self, id: LogicalCpuId) -> Option<&PerCpu> {
        let slot = self.slots().get(usize::from(id.get()))?;
        if slot.state.load(Ordering::Acquire) != ONLINE {
            return None;
        }
        // Published PerCpu records stay allocated for the kernel's lifetime.
        unsafe { slot.record.load(Ordering::Relaxed).as_ref() }
    }

    pub(crate) fn queue_node(&self, index: u16) -> &crate::sync::QueueNode {
        // Tails name online CPUs. Runtime CPU removal must drain the queue
        // before revoking the online record.
        match self.online(LogicalCpuId(index)) {
            Some(cpu) => &cpu.lock_node,
            None => terminate(Some(ids::AFNHLCP065C(index))),
        }
    }

    pub(crate) fn online_cpus(&self) -> impl Iterator<Item = &PerCpu> {
        (0..self.count()).filter_map(|index| self.online(LogicalCpuId(index as u16)))
    }

    pub(in crate::hal::zarch) fn start_secondaries(
        &self,
        memory: &mut BootMemory<'_>,
        hhdm: Hhdm,
        clock: &MonotonicClock,
        timing: &TimingFacilities,
    ) -> Result<(), CpuError> {
        let restart_address = restart_address(hhdm)?;
        let cr0 = unsafe { ctlreg::Cr0::read() };
        let restart_cr0 = ctlreg::Cr0::new()
            .with_edat_enablement_control(cr0.edat_enablement_control())
            .with_inst_exec_prot_enablement_ctl(cr0.inst_exec_prot_enablement_ctl())
            .with_ext_call_ssm(true)
            .into_bits();
        let asce = unsafe { ctlreg::Cr13::read() }.0.into_bits();

        for (index, slot) in self.slots().iter().enumerate() {
            let id = LogicalCpuId(index as u16);
            if id == self.bsp_id() || slot.state.load(Ordering::Acquire) != STOPPED {
                continue;
            }
            let address = slot.address();
            let deadline = clock
                .elapsed_ns(timing)
                .ok()
                .and_then(|now| now.checked_add(START_TIMEOUT_NS));
            let expired =
                || deadline.is_some_and(|end| clock.elapsed_ns(timing).is_ok_and(|now| now >= end));
            if let Err(error) = self.start_one(
                id,
                slot,
                memory,
                restart_address,
                restart_cr0,
                asce,
                expired,
            ) {
                let previous =
                    match slot
                        .state
                        .try_update(Ordering::AcqRel, Ordering::Acquire, |state| {
                            (state != ONLINE).then_some(CANCELLING)
                        }) {
                        Ok(previous) => previous,
                        Err(_) => continue,
                    };
                if (previous != STOPPED || matches!(error, CpuError::NotStopped(_)))
                    && !stop(address)
                {
                    return Err(CpuError::Stop(address));
                }
                slot.state.store(STOPPED, Ordering::Release);
                log!(error);
                if matches!(error, CpuError::Allocation(_)) {
                    break;
                }
            }
        }
        let online = self.online_cpus().count();
        log!(AFNHLCP046I, online as u64, self.count() as u64);
        Ok(())
    }

    fn start_one(
        &self,
        id: LogicalCpuId,
        slot: &CpuSlot,
        memory: &mut BootMemory<'_>,
        restart_address: u64,
        cr0: u64,
        asce: u64,
        expired: impl Fn() -> bool,
    ) -> Result<(), CpuError> {
        let address = slot.address();
        if !sigp::sense(address, SIGP_ATTEMPTS)?.contains(sigp::Status::STOPPED) {
            return Err(CpuError::NotStopped(address));
        }
        let reservation = memory.reserve(
            AP_PAGES,
            NonZeroUsize::new(LOWCORE_BYTES / PAGE_SIZE as usize).unwrap(),
            PhysAddr::new(1 << 31),
        )?;
        let allocation = reservation.allocation();
        let prefix = allocation.physical().start();
        let signal_prefix = sigp::Prefix::new(prefix)?;
        let base = allocation.virtual_range().start().get();
        let lowcore = base as *mut lowcore::Lowcore;
        let stack = allocation.virtual_range().end().get();
        // The AP is stopped and has yet to receive this prefix. The BSP is
        // the only accessor until it publishes the fields and issues SIGP.
        unsafe {
            ptr::write_bytes(lowcore, 0, 1);
            let irq_stack = stack - types::MCCK_STACK_SIZE as u64;
            interrupt::install(lowcore, irq_stack, stack);
            (*lowcore).ap_program_psw = (*lowcore).program_new_psw;
            (*lowcore).ap_restart_psw = (*lowcore).restart_new_psw;
            (*lowcore).program_new_psw = psw::ZPsw {
                mask: psw::PswMask::KERNEL.with_wait_state(true),
                address: 0,
            };
            (*lowcore).cpu_id = id.get();
            (*lowcore).ap_cr0 = cr0;
            (*lowcore).ap_cr13 = asce;
            (*lowcore).kernel_stack = irq_stack - types::STACK_SIZE as u64;
            (*lowcore).return_psw = psw::ZPsw {
                mask: psw::PswMask::KERNEL_DAT,
                address: ap_dat_entry as *const () as u64,
            };
            (*lowcore).restart_new_psw = psw::ZPsw {
                mask: psw::PswMask::KERNEL,
                address: restart_address,
            };
        }
        slot.prefix.store(prefix.get() as u32, Ordering::Relaxed);
        slot.state.store(STARTING, Ordering::Release);
        // The DAT-off entry reads lowcore before it can acquire slot.state.
        // Serialize the lowcore stores before the processor signal (PoP).
        serialize_execution();
        if let Err(error) = unsafe {
            sigp::issue_bounded(
                address,
                sigp::Order::SetPrefix(signal_prefix),
                SIGP_ATTEMPTS,
            )
        } {
            slot.prefix.store(0, Ordering::Relaxed);
            return Err(error.into());
        }
        // An accepted Set Prefix may expose this run even if Restart fails.
        let _allocation = reservation.commit();
        unsafe {
            sigp::issue_bounded(address, sigp::Order::Restart, SIGP_ATTEMPTS)?;
        }
        let mut sent_call = false;
        for poll in 0..POLL_LIMIT {
            match slot.state.load(Ordering::Acquire) {
                READY_FOR_CALL if !sent_call => {
                    // This external call is part of startup. The AP has
                    // installed its receiver and can now acknowledge it.
                    unsafe {
                        sigp::issue_bounded(address, sigp::Order::ExternalCall, SIGP_ATTEMPTS)?
                    };
                    sent_call = true;
                }
                ONLINE => return Ok(()),
                CANCELLING => return Err(CpuError::ApRejected(address)),
                _ => core::hint::spin_loop(),
            }
            if poll % 256 == 0 && expired() {
                break;
            }
        }
        Err(CpuError::Timeout(address))
    }

    pub(super) fn complete_start(&self, cpu: &PerCpu, sender: CpuAddress) {
        if cpu.logical_id == self.bsp_id()
            || sender != self.slots[usize::from(self.bsp_id().get())].address()
        {
            return;
        }
        let slot = &self.slots[usize::from(cpu.logical_id.get())];
        let _ = slot.state.compare_exchange(
            READY_FOR_CALL,
            ONLINE,
            Ordering::Release,
            Ordering::Relaxed,
        );
    }

    pub(crate) fn stop_other_cpus(&self) -> Option<CpuAddress> {
        let slots = self.slots();
        if slots.is_empty() {
            return None;
        }
        let current = CpuAddress::new(lowcore::cpu_address());
        // Stop the IPL CPU first if a secondary CPU took the fatal event.
        // The IPL CPU is the sole issuer of restart orders during bring-up.
        let bsp = &slots[usize::from(self.bsp_id().get())];
        let mut unconfirmed =
            (bsp.address() != current && !stop(bsp.address())).then_some(bsp.address());
        for slot in slots {
            let address = slot.address();
            if address == current
                || address == bsp.address()
                || slot.state.load(Ordering::Acquire) == STOPPED
            {
                continue;
            }
            if !stop(address) && unconfirmed.is_none() {
                unconfirmed = Some(address);
            }
        }
        unconfirmed
    }
}

fn stop(address: CpuAddress) -> bool {
    // The caller owns the startup sequence or the terminal failure path. All
    // possible target storage remains reserved throughout.
    if let Err(error) = unsafe { sigp::issue_bounded(address, sigp::Order::Stop, SIGP_ATTEMPTS) } {
        match error.failure {
            sigp::SignalFailure::NotOperational => return true,
            sigp::SignalFailure::StatusStored(status)
                if status.contains(sigp::Status::CHECK_STOP) =>
            {
                return true;
            }
            // Sense can still confirm a peer that was stopping as SIGP failed.
            _ => {}
        }
    }
    for _ in 0..STOP_POLL_LIMIT {
        match sigp::sense(address, NonZeroU16::MIN) {
            Ok(status) if status.intersects(sigp::Status::STOPPED | sigp::Status::CHECK_STOP) => {
                return true;
            }
            Err(error) if error.failure == sigp::SignalFailure::NotOperational => return true,
            _ => core::hint::spin_loop(),
        }
    }
    false
}

global_asm!(
    include_str!("../asm/ap.S"),
    cr0 = const offset_of!(lowcore::Lowcore, ap_cr0),
    asce = const offset_of!(lowcore::Lowcore, ap_cr13),
    return_psw = const offset_of!(lowcore::Lowcore, return_psw),
    stack = const offset_of!(lowcore::Lowcore, kernel_stack),
    cpu_id = const offset_of!(lowcore::Lowcore, cpu_id),
    program = const offset_of!(lowcore::Lowcore, program_new_psw),
    program_dat = const offset_of!(lowcore::Lowcore, ap_program_psw),
    restart = const offset_of!(lowcore::Lowcore, restart_new_psw),
    restart_dat = const offset_of!(lowcore::Lowcore, ap_restart_psw),
    frame = const types::STACK_FRAME_SIZE,
    ap_rust = sym ap_start,
);

unsafe extern "C" {
    fn ap_real_entry();
    fn ap_dat_entry();
}

fn restart_address(hhdm: Hhdm) -> Result<u64, CpuError> {
    let entry = VirtAddr::new(ap_real_entry as *const () as u64);
    // A z/Architecture instruction occupies at least one halfword.
    let range = VirtRange::from_start_len(entry, 2).map_err(HhdmError::InvalidRange)?;
    Ok(hhdm.virtual_to_physical(range)?.start().get())
}

fn validate_ap_translation(facilities: &facility::FacilityList) -> bool {
    // The bootstrap lowcore names the ASCE selected by the IPL CPU.
    let expected = unsafe { lowcore::ap_asce() };
    let home = unsafe { ctlreg::Cr13::read() }.0.into_bits();
    let primary = unsafe { ctlreg::Cr1::read() }.0.into_bits();
    let cr0 = unsafe { ctlreg::Cr0::read() };
    home == expected
        && primary == expected
        && (!cr0.inst_exec_prot_enablement_ctl()
            || facilities.has(facility::Facility::InstructionExecProtection))
        && (!cr0.edat_enablement_control() || facilities.has(facility::Facility::Edat1))
}

extern "C" fn ap_start(index: u16) -> ! {
    let id = LogicalCpuId(index);
    if let Some(slot) = CPUS.slots().get(usize::from(index))
        && slot.state.load(Ordering::Acquire) == STARTING
    {
        let prefix = slot.prefix.load(Ordering::Relaxed);
        if lowcore::cpu_address() == slot.address().get()
            && lowcore::prefix() == prefix
            && let Ok(facilities) = facility::detect()
            && validate_ap_translation(&facilities)
        {
            ctlreg::init_facilities(&facilities);
            // The BSP reserved this slot's allocation. Only the target AP
            // writes the record and its local binding before publication.
            let cpu = unsafe {
                percpu::bind(
                    slot.record.load(Ordering::Relaxed),
                    id,
                    slot.address(),
                    prefix,
                    facilities,
                )
            };
            if slot
                .state
                .compare_exchange(
                    STARTING,
                    READY_FOR_CALL,
                    Ordering::Release,
                    Ordering::Relaxed,
                )
                .is_ok()
            {
                #[cfg(feature = "ipl-tests")]
                unsafe {
                    interrupt::wait_for_ipl_test(|| {
                        slot.state.load(Ordering::Acquire) != READY_FOR_CALL
                    });
                    if slot.state.load(Ordering::Acquire) != ONLINE {
                        psw::disabled_wait();
                    }
                    super::irq::with_external_enabled(|| {
                        KernelContext::enter(cpu, crate::ipl_tests::secondary);
                    });
                }
                crate::sys::execution::secondary(cpu);
            }
        }
        let _ =
            slot.state
                .compare_exchange(STARTING, CANCELLING, Ordering::Release, Ordering::Relaxed);
    }
    psw::disabled_wait()
}

#[derive(Debug)]
pub(crate) enum CpuError {
    Capacity { discovered: usize },
    BspAddress { expected: u16, actual: u16 },
    BspPrefix { expected: u64, actual: u32 },
    AlreadyInitialized,
    Facility(facility::StfleError),
    Allocation(BootAllocError),
    Translation(HhdmError),
    Prefix(sigp::PrefixError),
    Signal(sigp::SignalError),
    NotStopped(CpuAddress),
    Timeout(CpuAddress),
    ApRejected(CpuAddress),
    Stop(CpuAddress),
}

impl Diagnostic for CpuError {
    fn record(&self) -> Record {
        match *self {
            Self::Capacity { discovered } => {
                ids::AFNHLCP041E(discovered as u64, CONFIG_NR_CPUS as u64)
            }
            Self::BspAddress { expected, actual } => ids::AFNHLCP035E(expected, actual),
            Self::BspPrefix { expected, actual } => ids::AFNHLCP036E(expected, actual),
            Self::AlreadyInitialized => ids::AFNHLCP037E,
            Self::Facility(ref error) => error.record(),
            Self::Allocation(error) => error.record(),
            Self::Translation(error) => error.record(),
            Self::Prefix(error) => error.record(),
            Self::Signal(error) => error.record(),
            Self::NotStopped(address) => ids::AFNHLCP048E(address.get()),
            Self::Timeout(address) => ids::AFNHLCP049E(address.get()),
            Self::ApRejected(address) => ids::AFNHLCP050E(address.get()),
            Self::Stop(address) => ids::AFNHLCP051E(address.get()),
        }
    }
}

impl From<BootAllocError> for CpuError {
    fn from(error: BootAllocError) -> Self {
        Self::Allocation(error)
    }
}

impl From<HhdmError> for CpuError {
    fn from(error: HhdmError) -> Self {
        Self::Translation(error)
    }
}

impl From<facility::StfleError> for CpuError {
    fn from(error: facility::StfleError) -> Self {
        Self::Facility(error)
    }
}

impl From<sigp::PrefixError> for CpuError {
    fn from(error: sigp::PrefixError) -> Self {
        Self::Prefix(error)
    }
}

impl From<sigp::SignalError> for CpuError {
    fn from(error: sigp::SignalError) -> Self {
        Self::Signal(error)
    }
}
