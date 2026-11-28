// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

#![allow(dead_code)]

use crate::address::{Hhdm, HhdmError, PhysAddr, PhysRange, RangeError, VirtAddr, VirtRange};
use affine_messages::{Diagnostic, Record, ids};
use bitflags::bitflags;

pub const ZXFL_MAGIC: u32 = 0x5A58_464C;
pub const ZXFL_VERSION_4: u32 = 0x0000_0004;
pub const ZXFL_LOADER_MAJOR: u16 = 1;
pub const ZXFL_LOADER_MINOR: u16 = 0;
pub const ZXFL_MEM_MAP_MAX: usize = 16;
pub const ZXFL_CPU_MAP_MAX: usize = 768;
pub const ZXFL_MODULES_MAX: usize = 16;
pub const ZXFL_LOWCORE_PHYS: u64 = 0x0;

bitflags! {
    /// Protocol capability/presence flags.
    #[repr(transparent)]
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
    pub struct ProtocolFlags: u32 {
        const SMP     = 1 << 0;
        const MEM_MAP = 1 << 1;
        const CMDLINE = 1 << 2;
        const LOWCORE = 1 << 3;
        const SYSINFO = 1 << 5;
        const TOD     = 1 << 6;
        const SCLP    = 1 << 8;
        const ECAG    = 1 << 12;

        const _ = !0;
    }

    /// Sources contributing CPU topology evidence.
    #[repr(transparent)]
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
    pub struct CpuEvidence: u8 {
        const SIGP     = 0x01;
        const STSI     = 0x02;
        const FALLBACK = 0x04;

        const _ = !0;
    }

    /// SCLP feature bits for [`SclpInfo::feature_bits`].
    #[repr(transparent)]
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
    pub struct SclpFeatures: u32 {
        const SIEF2  = 1 << 0;
        const SIIF   = 1 << 1;
        const SIGPIF = 1 << 2;
        const GPERF  = 1 << 3;
        const IB     = 1 << 4;
        const CEI    = 1 << 5;
        const SKEY   = 1 << 6;

        const _ = !0;
    }
}

/// Physical memory region classification.
#[repr(transparent)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MemType(pub u32);

impl MemType {
    pub const USABLE: Self = Self(0x01);
    pub const RESERVED: Self = Self(0x02);
    pub const LOADER: Self = Self(0x03);
    pub const KERNEL: Self = Self(0x04);

    #[inline]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::USABLE => "usable",
            Self::RESERVED => "reserved",
            Self::LOADER => "loader",
            Self::KERNEL => "kernel",
            _ => "unknown",
        }
    }
}

/// Memory detection method.
#[repr(transparent)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MemProbe(pub u8);

impl MemProbe {
    pub const UNKNOWN: Self = Self(0);
    pub const SCLP: Self = Self(1);
    pub const DIAG: Self = Self(2);
    pub const TPROT: Self = Self(3);
}

/// CPU operational state.
#[repr(transparent)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CpuState(pub u8);

impl CpuState {
    pub const UNKNOWN: Self = Self(0x00);
    pub const ONLINE: Self = Self(0x01);
    pub const STOPPED: Self = Self(0x02);

    #[inline]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ONLINE => "online",
            Self::STOPPED => "stopped",
            _ => "unknown",
        }
    }
}

/// ZXFL CPU type identifier (not z/Architecture architectural CPU type).
#[repr(transparent)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CpuType(pub u8);

impl CpuType {
    pub const CP: Self = Self(1);
    pub const IFL: Self = Self(2);
    pub const ICF: Self = Self(3);
    pub const ZIIP: Self = Self(4);
    pub const ZAAP: Self = Self(5);
    pub const UNKNOWN: Self = Self(0xFF);

    #[inline]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::CP => "CP",
            Self::IFL => "IFL",
            Self::ICF => "ICF",
            Self::ZIIP => "zIIP",
            Self::ZAAP => "zAAP",
            Self::UNKNOWN => "unknown",
            _ => "?",
        }
    }
}

/// IPL device class.
#[repr(transparent)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct IplType(pub u32);

impl IplType {
    pub const CCW: Self = Self(0);
    pub const FCP: Self = Self(1);
    pub const ECKD: Self = Self(2);
    pub const NVME: Self = Self(3);
    pub const UNKNOWN: Self = Self(0xFF);
}

/// One entry in the physical memory map.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct MemRegion {
    pub base: u64,
    pub length: u64,
    pub kind: MemType,
    pub numa_node: u8,
    pub _pad: [u8; 3],
}

/// One entry in the CPU map.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct CpuInfo {
    pub cpu_addr: u16,
    pub kind: CpuType,
    pub state: CpuState,
    pub numa_node: u8,
    pub drawer_id: u8,
    pub book_id: u8,
    pub socket_id: u8,
    pub core_id: u8,
    pub smt_id: u8,
    pub topology_evidence: CpuEvidence,
    pub capacity: u8,
}

impl CpuInfo {
    pub const ZERO: Self = Self {
        cpu_addr: 0,
        kind: CpuType(0),
        state: CpuState(0),
        numa_node: 0,
        drawer_id: 0,
        book_id: 0,
        socket_id: 0,
        core_id: 0,
        smt_id: 0,
        topology_evidence: CpuEvidence::empty(),
        capacity: 0,
    };
}

/// System identification (ASCII).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct SystemInfo {
    // STSI 1.1.1
    pub manufacturer: [u8; 16],
    pub sys_type: [u8; 4],
    pub model: [u8; 16],
    pub sequence: [u8; 16],
    pub plant: [u8; 4],
    pub model_capacity: [u8; 16],
    pub model_perm_cap: [u8; 16],
    pub model_temp_cap: [u8; 16],
    pub model_var_cap: [u8; 16],
    pub model_cap_rating: u32,
    pub model_perm_cap_rating: u32,
    pub model_temp_cap_rating: u32,
    pub model_var_cap_rating: u32,
    pub ncr: u32,
    pub npr: u32,
    pub ntr: u32,
    pub nvr: u32,
    pub typepct: [u8; 5],

    // STSI 2.2.2
    pub lpar_name: [u8; 8],
    pub lpar_number: u16,
    pub lpar_characteristics: u8,
    pub lpar_cpus_dedicated: u16,
    pub lpar_cpus_shared: u16,
    pub lpar_caf: u32,
    pub lpar_mt_installed: u8,
    pub lpar_mt_stid: u8,
    pub lpar_mt_gtid: u8,
    pub lpar_vsne: u8,
    pub lpar_uuid: [u8; 16],

    // STSI 1.2.2
    pub cpus_total: u16,
    pub cpus_configured: u16,
    pub cpus_standby: u16,
    pub cpus_reserved: u16,
    pub capability: u32,
    pub nominal_cap: u32,
    pub secondary_cap: u32,
}

impl SystemInfo {
    pub const ZERO: Self = Self {
        manufacturer: [0; 16],
        sys_type: [0; 4],
        model: [0; 16],
        sequence: [0; 16],
        plant: [0; 4],
        model_capacity: [0; 16],
        model_perm_cap: [0; 16],
        model_temp_cap: [0; 16],
        model_var_cap: [0; 16],
        model_cap_rating: 0,
        model_perm_cap_rating: 0,
        model_temp_cap_rating: 0,
        model_var_cap_rating: 0,
        ncr: 0,
        npr: 0,
        ntr: 0,
        nvr: 0,
        typepct: [0; 5],
        lpar_name: [0; 8],
        lpar_number: 0,
        lpar_characteristics: 0,
        lpar_cpus_dedicated: 0,
        lpar_cpus_shared: 0,
        lpar_caf: 0,
        lpar_mt_installed: 0,
        lpar_mt_stid: 0,
        lpar_mt_gtid: 0,
        lpar_vsne: 0,
        lpar_uuid: [0; 16],
        cpus_total: 0,
        cpus_configured: 0,
        cpus_standby: 0,
        cpus_reserved: 0,
        capability: 0,
        nominal_cap: 0,
        secondary_cap: 0,
    };
}

/// SCLP facility info detected by loader.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct SclpInfo {
    pub facilities: u64,
    pub max_cores: u32,
    pub mtid: u32,
    pub mtid_cp: u32,
    pub ibc: u32,
    pub rnmax: u64,
    pub rzm: u64,
    pub hamax: u64,
    pub hsa_size: u64,
    pub hmfai: u64,
    pub feature_bits: SclpFeatures,
}

/// ECAG CPU attributes.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct EcagInfo {
    pub cache_line_size: u32,
    pub cache_total_size: u32,
    pub cache_associativity: u32,
    pub _pad0: u32,
    pub numa_node: u16,
    pub socket_id: u16,
    pub core_id: u16,
    pub smt_id: u8,
    pub _pad1: [u8; 9],
}

/// System Modules (`sysmodule=N` in parmfile).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct SysModule {
    pub name: [u8; 32],
    /// Physical start of module.
    pub phys_start: u64,
    pub size_bytes: u64,
}

impl SysModule {
    pub const ZERO: Self = Self {
        name: [0; 32],
        phys_start: 0,
        size_bytes: 0,
    };

    /// Returns the module name as UTF-8 up to the first NUL byte.
    #[inline]
    pub fn name_str(&self) -> Option<&str> {
        let len = self
            .name
            .iter()
            .position(|&b| b == 0)
            .unwrap_or(self.name.len());
        core::str::from_utf8(&self.name[..len]).ok()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProtocolValidationError {
    InvalidMagic,
    UnsupportedVersion,
    HhdmCoverageMismatch,
    InvalidKernelExtent,
    InvalidKernelEntry,
    InvalidPageTablePool,
    MissingMemoryMap,
    InvalidMemoryMapCount,
    InvalidMemoryMapAddress,
    MissingCpuMap,
    InvalidCpuCount,
    BootstrapCpuNotOnline,
    DuplicateCpuAddress(u16),
    InvalidCpuState { address: u16, state: u8 },
    InvalidModuleCount,
    InvalidModuleExtent,
    MissingLowcore,
    InvalidLowcore,
    InvalidOptionalDataAddress,
    MemoryMapLengthMismatch,
    InvalidMemoryRegion,
    OverlappingMemoryRegions,
    NoUsableMemory,
    MemoryTotalMismatch,
    Address(HhdmError),
    Range(RangeError),
}

impl Diagnostic for ProtocolValidationError {
    fn record(&self) -> Record {
        match *self {
            Self::InvalidMagic => ids::AFNHLIN006E,
            Self::UnsupportedVersion => ids::AFNHLIN007E,
            Self::HhdmCoverageMismatch => ids::AFNHLIN008E,
            Self::InvalidKernelExtent => ids::AFNHLIN009E,
            Self::InvalidKernelEntry => ids::AFNHLIN010E,
            Self::InvalidPageTablePool => ids::AFNHLIN011E,
            Self::MissingMemoryMap => ids::AFNHLIN012E,
            Self::InvalidMemoryMapCount => ids::AFNHLIN013E,
            Self::InvalidMemoryMapAddress => ids::AFNHLIN014E,
            Self::MissingCpuMap => ids::AFNHLCP015E,
            Self::InvalidCpuCount => ids::AFNHLCP016E,
            Self::BootstrapCpuNotOnline => ids::AFNHLCP017E,
            Self::DuplicateCpuAddress(address) => ids::AFNHLCP039E(address),
            Self::InvalidCpuState { address, state } => ids::AFNHLCP040E(address, state),
            Self::InvalidModuleCount => ids::AFNHLIN018E,
            Self::InvalidModuleExtent => ids::AFNHLIN019E,
            Self::MissingLowcore => ids::AFNHLIN020E,
            Self::InvalidLowcore => ids::AFNHLIN021E,
            Self::InvalidOptionalDataAddress => ids::AFNHLIN002E,
            Self::MemoryMapLengthMismatch => ids::AFNHLIN022E,
            Self::InvalidMemoryRegion => ids::AFNHLIN023E,
            Self::OverlappingMemoryRegions => ids::AFNHLIN024E,
            Self::NoUsableMemory => ids::AFNHLIN025E,
            Self::MemoryTotalMismatch => ids::AFNHLIN026E,
            Self::Address(error) => error.record(),
            Self::Range(error) => error.record(),
        }
    }
}

/// An IPL protocol whose scalar fields and referenced HHDM ranges passed
/// structural validation. Its memory-map records require separate validation.
#[derive(Clone, Copy, Debug)]
pub struct ValidatedProtocol<'a> {
    protocol: &'a Protocol,
    hhdm: Hhdm,
    kernel_image: PhysRange,
    memory_map_storage: PhysRange,
    memory_map_virtual: VirtRange,
    command_line: Option<PhysRange>,
    bsp_index: u16,
}

impl<'a> ValidatedProtocol<'a> {
    pub const fn protocol(self) -> &'a Protocol {
        self.protocol
    }

    pub const fn hhdm(self) -> Hhdm {
        self.hhdm
    }

    pub const fn kernel_image(self) -> PhysRange {
        self.kernel_image
    }

    pub const fn memory_map_storage(self) -> PhysRange {
        self.memory_map_storage
    }

    pub const fn memory_map_virtual(self) -> VirtRange {
        self.memory_map_virtual
    }

    pub const fn command_line(self) -> Option<PhysRange> {
        self.command_line
    }

    pub fn cpus(self) -> &'a [CpuInfo] {
        &self.protocol.cpu_map[..self.protocol.cpu_count as usize]
    }

    pub const fn bsp_index(self) -> u16 {
        self.bsp_index
    }

    /// Validate the loader's memory-map records before using them to seed the
    /// physical allocator.
    pub fn validate_memory_map(self, regions: &[MemRegion]) -> Result<(), ProtocolValidationError> {
        let protocol = self.protocol;
        if regions.len() != protocol.mem_map_count as usize {
            return Err(ProtocolValidationError::MemoryMapLengthMismatch);
        }

        let mut accounted_bytes = 0u64;
        let mut has_usable = false;
        for (index, region) in regions.iter().enumerate() {
            let physical_range =
                PhysRange::from_start_len(PhysAddr::new(region.base), region.length)
                    .map_err(ProtocolValidationError::Range)?;
            if physical_range.end().get() > protocol.hhdm_phys_coverage_end {
                return Err(ProtocolValidationError::Address(HhdmError::OutsideCoverage));
            }

            match region.kind {
                MemType::USABLE | MemType::KERNEL => {
                    has_usable |= region.kind == MemType::USABLE;
                    accounted_bytes = accounted_bytes
                        .checked_add(region.length)
                        .ok_or(ProtocolValidationError::MemoryTotalMismatch)?;
                }
                MemType::RESERVED | MemType::LOADER => {}
                _ => return Err(ProtocolValidationError::InvalidMemoryRegion),
            }

            for previous in &regions[..index] {
                let previous_range =
                    PhysRange::from_start_len(PhysAddr::new(previous.base), previous.length)
                        .map_err(ProtocolValidationError::Range)?;
                if physical_range.overlaps(previous_range) {
                    return Err(ProtocolValidationError::OverlappingMemoryRegions);
                }
            }
        }

        if !has_usable {
            return Err(ProtocolValidationError::NoUsableMemory);
        }
        if accounted_bytes != protocol.mem_total_bytes {
            return Err(ProtocolValidationError::MemoryTotalMismatch);
        }
        Ok(())
    }
}

/// ZXFoundationLoader IPL protocol.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct Protocol {
    pub magic: u32,
    pub version: u32,
    pub flags: ProtocolFlags,
    _pad0: u32,

    _pad_binding_token: u64,

    pub loader_major: u16,
    pub loader_minor: u16,
    pub loader_timestamp: u32,
    pub loader_build_id: u64,

    pub ipl_schid: u32,
    pub ipl_dev_type: u16,
    pub ipl_dev_model: u16,
    _pad1: u32,
    _pad2: u32,

    pub kernel_phys_start: u64,
    pub kernel_phys_end: u64,
    pub kernel_entry: u64,

    pub mem_total_bytes: u64,
    pub mem_map_addr: u64,
    pub mem_map_count: u32,
    pub mem_detect_source: MemProbe,
    _pad3: [u8; 3],
    pub hhdm_phys_coverage_end: u64,

    _pad_stfle_fac: [u64; 32],
    _pad_stfle_count: u32,
    _pad4: u32,

    pub lowcore_phys: u64,

    pub cmdline_addr: u64,
    pub cmdline_len: u32,
    _pad6: u32,

    pub cr0_snapshot: u64,
    pub cr1_snapshot: u64,
    pub cr13_snapshot: u64,

    pub pgtbl_pool_end: u64,

    pub cpu_map: [CpuInfo; ZXFL_CPU_MAP_MAX],
    pub cpu_count: u32,
    pub bsp_cpu_addr: u16,
    _pad7: u16,

    pub sysinfo: SystemInfo,

    pub tod_boot: u64,

    pub module_count: u32,
    _pad8: u32,
    pub modules: [SysModule; ZXFL_MODULES_MAX],

    _pad_cksum_table: u64,
    _pad_lock_phys: u64,
    _pad_loader_digest: [u8; 32],

    pub sclp_info_addr: u64,
    pub ecag_info_addr: u64,
}

impl Protocol {
    pub const ZERO: Self = Self {
        magic: 0,
        version: 0,
        flags: ProtocolFlags::empty(),
        _pad0: 0,
        _pad_binding_token: 0,
        loader_major: 0,
        loader_minor: 0,
        loader_timestamp: 0,
        loader_build_id: 0,
        ipl_schid: 0,
        ipl_dev_type: 0,
        ipl_dev_model: 0,
        _pad1: 0,
        _pad2: 0,
        kernel_phys_start: 0,
        kernel_phys_end: 0,
        kernel_entry: 0,
        mem_total_bytes: 0,
        mem_map_addr: 0,
        mem_map_count: 0,
        mem_detect_source: MemProbe::UNKNOWN,
        _pad3: [0; 3],
        hhdm_phys_coverage_end: 0,
        _pad_stfle_fac: [0; 32],
        _pad_stfle_count: 0,
        _pad4: 0,
        lowcore_phys: 0,
        cmdline_addr: 0,
        cmdline_len: 0,
        _pad6: 0,
        cr0_snapshot: 0,
        cr1_snapshot: 0,
        cr13_snapshot: 0,
        pgtbl_pool_end: 0,
        cpu_map: [CpuInfo::ZERO; ZXFL_CPU_MAP_MAX],
        cpu_count: 0,
        bsp_cpu_addr: 0,
        _pad7: 0,
        sysinfo: SystemInfo::ZERO,
        tod_boot: 0,
        module_count: 0,
        _pad8: 0,
        modules: [SysModule::ZERO; ZXFL_MODULES_MAX],
        _pad_cksum_table: 0,
        _pad_lock_phys: 0,
        _pad_loader_digest: [0; 32],
        sclp_info_addr: 0,
        ecag_info_addr: 0,
    };

    /// Validate protocol fields and referenced HHDM ranges before converting
    /// loader-provided addresses into Rust references.
    pub fn validate(&self, hhdm: Hhdm) -> Result<ValidatedProtocol<'_>, ProtocolValidationError> {
        if self.magic != ZXFL_MAGIC {
            return Err(ProtocolValidationError::InvalidMagic);
        }
        if self.version != ZXFL_VERSION_4 {
            return Err(ProtocolValidationError::UnsupportedVersion);
        }
        if hhdm.physical_coverage_end() != self.hhdm_phys_coverage_end {
            return Err(ProtocolValidationError::HhdmCoverageMismatch);
        }

        let kernel_length = self
            .kernel_phys_end
            .checked_sub(self.kernel_phys_start)
            .filter(|length| *length != 0)
            .ok_or(ProtocolValidationError::InvalidKernelExtent)?;
        let kernel_image =
            PhysRange::from_start_len(PhysAddr::new(self.kernel_phys_start), kernel_length)
                .map_err(ProtocolValidationError::Range)?;
        hhdm.physical_to_virtual(kernel_image)
            .map_err(ProtocolValidationError::Address)?;

        if self.kernel_entry & 1 != 0 {
            return Err(ProtocolValidationError::InvalidKernelEntry);
        }
        let entry_range = VirtRange::from_start_len(VirtAddr::new(self.kernel_entry), 2)
            .map_err(|_| ProtocolValidationError::InvalidKernelEntry)?;
        let entry_physical = hhdm
            .virtual_to_physical(entry_range)
            .map_err(|_| ProtocolValidationError::InvalidKernelEntry)?;
        if !kernel_image.contains(entry_physical) {
            return Err(ProtocolValidationError::InvalidKernelEntry);
        }

        if self.pgtbl_pool_end < self.kernel_phys_end
            || self.pgtbl_pool_end > self.hhdm_phys_coverage_end
        {
            return Err(ProtocolValidationError::InvalidPageTablePool);
        }

        if !self.flags.contains(ProtocolFlags::MEM_MAP) || self.mem_map_count == 0 {
            return Err(ProtocolValidationError::MissingMemoryMap);
        }
        if self.mem_map_count as usize > ZXFL_MEM_MAP_MAX {
            return Err(ProtocolValidationError::InvalidMemoryMapCount);
        }
        if self.mem_map_addr == 0
            || !self
                .mem_map_addr
                .is_multiple_of(core::mem::align_of::<MemRegion>() as u64)
        {
            return Err(ProtocolValidationError::InvalidMemoryMapAddress);
        }
        let map_bytes = (self.mem_map_count as u64)
            .checked_mul(core::mem::size_of::<MemRegion>() as u64)
            .ok_or(ProtocolValidationError::InvalidMemoryMapCount)?;
        let memory_map_virtual =
            VirtRange::from_start_len(VirtAddr::new(self.mem_map_addr), map_bytes)
                .map_err(|_| ProtocolValidationError::InvalidMemoryMapAddress)?;
        let memory_map_storage = hhdm
            .virtual_to_physical(memory_map_virtual)
            .map_err(|_| ProtocolValidationError::InvalidMemoryMapAddress)?;

        if !self.flags.contains(ProtocolFlags::SMP) || self.cpu_count == 0 {
            return Err(ProtocolValidationError::MissingCpuMap);
        }
        let cpus = self.cpus()?;
        let mut bsp_index = None;
        for (index, cpu) in cpus.iter().enumerate() {
            if cpus[..index].iter().any(|previous| previous.cpu_addr == cpu.cpu_addr) {
                return Err(ProtocolValidationError::DuplicateCpuAddress(cpu.cpu_addr));
            }
            if cpu.cpu_addr == self.bsp_cpu_addr {
                if cpu.state == CpuState::ONLINE {
                    bsp_index = Some(index as u16);
                }
            } else if !matches!(cpu.state, CpuState::STOPPED | CpuState::UNKNOWN) {
                return Err(ProtocolValidationError::InvalidCpuState {
                    address: cpu.cpu_addr,
                    state: cpu.state.0,
                });
            }
        }
        let bsp_index = bsp_index.ok_or(ProtocolValidationError::BootstrapCpuNotOnline)?;

        if self.module_count as usize > ZXFL_MODULES_MAX {
            return Err(ProtocolValidationError::InvalidModuleCount);
        }
        for module in &self.modules[..self.module_count as usize] {
            let module_range =
                PhysRange::from_start_len(PhysAddr::new(module.phys_start), module.size_bytes)
                    .map_err(|_| ProtocolValidationError::InvalidModuleExtent)?;
            if hhdm.physical_to_virtual(module_range).is_err() {
                return Err(ProtocolValidationError::InvalidModuleExtent);
            }
        }

        if !self.flags.contains(ProtocolFlags::LOWCORE) {
            return Err(ProtocolValidationError::MissingLowcore);
        }
        if !self.lowcore_phys.is_multiple_of(8192) {
            return Err(ProtocolValidationError::InvalidLowcore);
        }
        let lowcore = PhysRange::from_start_len(PhysAddr::new(self.lowcore_phys), 8192)
            .map_err(|_| ProtocolValidationError::InvalidLowcore)?;
        if hhdm.physical_to_virtual(lowcore).is_err() {
            return Err(ProtocolValidationError::InvalidLowcore);
        }

        let command_line = if self.flags.contains(ProtocolFlags::CMDLINE) {
            let length = (self.cmdline_len as u64)
                .checked_add(1)
                .ok_or(ProtocolValidationError::InvalidOptionalDataAddress)?;
            let virtual_range = VirtRange::from_start_len(VirtAddr::new(self.cmdline_addr), length)
                .map_err(|_| ProtocolValidationError::InvalidOptionalDataAddress)?;
            Some(
                hhdm.virtual_to_physical(virtual_range)
                    .map_err(|_| ProtocolValidationError::InvalidOptionalDataAddress)?,
            )
        } else {
            if self.cmdline_len != 0 {
                return Err(ProtocolValidationError::InvalidOptionalDataAddress);
            }
            None
        };

        if self.flags.contains(ProtocolFlags::SCLP) {
            Self::validate_optional_address::<SclpInfo>(hhdm, self.sclp_info_addr)?;
        }
        if self.flags.contains(ProtocolFlags::ECAG) {
            Self::validate_optional_address::<EcagInfo>(hhdm, self.ecag_info_addr)?;
        }

        Ok(ValidatedProtocol {
            protocol: self,
            hhdm,
            kernel_image,
            memory_map_storage,
            memory_map_virtual,
            command_line,
            bsp_index,
        })
    }

    fn validate_optional_address<T>(
        hhdm: Hhdm,
        address: u64,
    ) -> Result<(), ProtocolValidationError> {
        if address == 0 || !address.is_multiple_of(core::mem::align_of::<T>() as u64) {
            return Err(ProtocolValidationError::InvalidOptionalDataAddress);
        }
        let range =
            VirtRange::from_start_len(VirtAddr::new(address), core::mem::size_of::<T>() as u64)
                .map_err(|_| ProtocolValidationError::InvalidOptionalDataAddress)?;
        hhdm.virtual_to_physical(range)
            .map_err(|_| ProtocolValidationError::InvalidOptionalDataAddress)?;
        Ok(())
    }

    #[inline]
    pub fn cpus(&self) -> Result<&[CpuInfo], ProtocolValidationError> {
        if self.cpu_count as usize > ZXFL_CPU_MAP_MAX {
            return Err(ProtocolValidationError::InvalidCpuCount);
        }
        Ok(&self.cpu_map[..self.cpu_count as usize])
    }

    #[inline]
    pub fn modules(&self) -> Result<&[SysModule], ProtocolValidationError> {
        if self.module_count as usize > ZXFL_MODULES_MAX {
            return Err(ProtocolValidationError::InvalidModuleCount);
        }
        Ok(&self.modules[..self.module_count as usize])
    }
}

impl Default for Protocol {
    fn default() -> Self {
        Self::ZERO
    }
}

const _: () = {
    assert!(core::mem::size_of::<MemRegion>() == 24);
    assert!(core::mem::size_of::<CpuInfo>() == 12);
    assert!(core::mem::size_of::<SystemInfo>() == 220);
    assert!(core::mem::size_of::<SclpInfo>() == 72);
    assert!(core::mem::size_of::<EcagInfo>() == 32);
    assert!(core::mem::size_of::<SysModule>() == 48);
    assert!(core::mem::size_of::<Protocol>() == 10_728);
    assert!(core::mem::offset_of!(Protocol, kernel_phys_start) == 56);
    assert!(core::mem::offset_of!(Protocol, kernel_phys_end) == 64);
    assert!(core::mem::offset_of!(Protocol, mem_total_bytes) == 80);
    assert!(core::mem::offset_of!(Protocol, mem_map_addr) == 88);
    assert!(core::mem::offset_of!(Protocol, hhdm_phys_coverage_end) == 104);
    assert!(core::mem::offset_of!(Protocol, cpu_map) == 432);
    assert!(core::mem::offset_of!(Protocol, cpu_count) == 9_648);
    assert!(core::mem::offset_of!(Protocol, sysinfo) == 9_656);
    assert!(core::mem::offset_of!(Protocol, tod_boot) == 9_880);
    assert!(core::mem::offset_of!(Protocol, modules) == 9_896);
    assert!(core::mem::offset_of!(Protocol, sclp_info_addr) == 10_712);
    assert!(core::mem::offset_of!(Protocol, ecag_info_addr) == 10_720);
};

#[cfg(test)]
mod tests {
    use super::{
        CpuInfo, CpuState, MemRegion, MemType, Protocol, ProtocolFlags, ProtocolValidationError,
        ZXFL_CPU_MAP_MAX, ZXFL_MAGIC, ZXFL_VERSION_4,
    };
    use crate::address::{Hhdm, PhysAddr, PhysRange, VirtAddr};

    const HHDM_OFFSET: u64 = 0xFFFF_8000_0000_0000;
    const HHDM_COVERAGE: u64 = 0x0100_0000;

    fn valid_protocol() -> Protocol {
        let mut protocol = Protocol::ZERO;
        protocol.magic = ZXFL_MAGIC;
        protocol.version = ZXFL_VERSION_4;
        protocol.flags = ProtocolFlags::SMP
            | ProtocolFlags::MEM_MAP
            | ProtocolFlags::CMDLINE
            | ProtocolFlags::LOWCORE;
        protocol.kernel_phys_start = 0x0080_0000;
        protocol.kernel_phys_end = 0x0090_0000;
        protocol.kernel_entry = HHDM_OFFSET + 0x0080_0100;
        protocol.mem_total_bytes = 0x00E0_0000;
        protocol.mem_map_addr = HHDM_OFFSET + 0x4000;
        protocol.mem_map_count = 5;
        protocol.hhdm_phys_coverage_end = HHDM_COVERAGE;
        protocol.pgtbl_pool_end = 0x00A0_0000;
        protocol.cpu_map[0] = CpuInfo {
            cpu_addr: 0,
            state: CpuState::ONLINE,
            ..CpuInfo::ZERO
        };
        protocol.cpu_count = 1;
        protocol.bsp_cpu_addr = 0;
        protocol.lowcore_phys = 0x0090_0000;
        protocol.cmdline_addr = HHDM_OFFSET + 0x5000;
        protocol
    }

    fn valid_memory_map() -> [MemRegion; 5] {
        [
            MemRegion {
                base: 0,
                length: 0x0010_0000,
                kind: MemType::RESERVED,
                ..MemRegion::default()
            },
            MemRegion {
                base: 0x0010_0000,
                length: 0x0010_0000,
                kind: MemType::LOADER,
                ..MemRegion::default()
            },
            MemRegion {
                base: 0x0020_0000,
                length: 0x0060_0000,
                kind: MemType::USABLE,
                ..MemRegion::default()
            },
            MemRegion {
                base: 0x0080_0000,
                length: 0x0010_0000,
                kind: MemType::KERNEL,
                ..MemRegion::default()
            },
            MemRegion {
                base: 0x0090_0000,
                length: 0x0070_0000,
                kind: MemType::USABLE,
                ..MemRegion::default()
            },
        ]
    }

    fn hhdm() -> Hhdm {
        Hhdm::new(HHDM_OFFSET, HHDM_COVERAGE).unwrap()
    }

    #[test]
    fn fixed_cpu_capacity_matches_the_loader_wire_layout() {
        assert_eq!(ZXFL_CPU_MAP_MAX, 768);
        assert_eq!(core::mem::size_of::<Protocol>(), 10_728);
    }

    #[test]
    fn validates_protocol_and_memory_records_before_use() {
        let protocol = valid_protocol();
        let validated = protocol.validate(hhdm()).unwrap();
        let memory_map = valid_memory_map();

        assert_eq!(
            validated.kernel_image(),
            PhysRange::new(PhysAddr::new(0x0080_0000), PhysAddr::new(0x0090_0000)).unwrap()
        );
        assert_eq!(
            validated.memory_map_virtual().start(),
            VirtAddr::new(HHDM_OFFSET + 0x4000)
        );
        assert_eq!(validated.validate_memory_map(&memory_map), Ok(()));
    }

    #[test]
    fn rejects_cpu_count_above_the_fixed_protocol_capacity() {
        let mut protocol = valid_protocol();
        protocol.cpu_count = (ZXFL_CPU_MAP_MAX + 1) as u32;

        assert_eq!(
            protocol.validate(hhdm()).unwrap_err(),
            ProtocolValidationError::InvalidCpuCount
        );
    }

    #[test]
    fn finds_bsp_index_in_sparse_cpu_map() {
        let mut protocol = valid_protocol();
        protocol.cpu_count = 3;
        protocol.bsp_cpu_addr = u16::MAX;
        protocol.cpu_map[0].cpu_addr = 0x1234;
        protocol.cpu_map[0].state = CpuState::STOPPED;
        protocol.cpu_map[1].cpu_addr = u16::MAX;
        protocol.cpu_map[1].state = CpuState::ONLINE;
        protocol.cpu_map[2].cpu_addr = 3;
        protocol.cpu_map[2].state = CpuState::UNKNOWN;

        let validated = protocol.validate(hhdm()).unwrap();
        assert_eq!(validated.bsp_index(), 1);
        assert_eq!(validated.cpus()[1].cpu_addr, u16::MAX);
        assert_eq!(validated.cpus().len(), 3);
    }

    #[test]
    fn rejects_duplicate_cpu_addresses_even_if_states_differ() {
        let mut protocol = valid_protocol();
        protocol.cpu_count = 2;
        protocol.cpu_map[1].state = CpuState::STOPPED;
        assert_eq!(
            protocol.validate(hhdm()).unwrap_err(),
            ProtocolValidationError::DuplicateCpuAddress(0)
        );
    }

    #[test]
    fn rejects_invalid_secondary_state_and_requires_online_bsp() {
        let mut protocol = valid_protocol();
        protocol.cpu_count = 2;
        protocol.cpu_map[1].cpu_addr = 1;
        protocol.cpu_map[1].state = CpuState::ONLINE;
        assert_eq!(
            protocol.validate(hhdm()).unwrap_err(),
            ProtocolValidationError::InvalidCpuState { address: 1, state: 1 }
        );
        protocol.cpu_map[0].state = CpuState::STOPPED;
        protocol.cpu_map[1].state = CpuState::STOPPED;
        assert_eq!(
            protocol.validate(hhdm()).unwrap_err(),
            ProtocolValidationError::BootstrapCpuNotOnline
        );
    }

    #[test]
    fn rejects_unmapped_record_arrays_before_reference_creation() {
        let mut protocol = valid_protocol();
        protocol.mem_map_addr = HHDM_OFFSET + HHDM_COVERAGE - 8;

        assert_eq!(
            protocol.validate(hhdm()).unwrap_err(),
            ProtocolValidationError::InvalidMemoryMapAddress
        );
    }

    #[test]
    fn rejects_overlapping_memory_regions() {
        let protocol = valid_protocol();
        let validated = protocol.validate(hhdm()).unwrap();
        let mut memory_map = valid_memory_map();
        memory_map[4].base = memory_map[3].base;

        assert_eq!(
            validated.validate_memory_map(&memory_map),
            Err(ProtocolValidationError::OverlappingMemoryRegions)
        );
    }

    #[test]
    fn rejects_memory_total_that_disagrees_with_region_records() {
        let protocol = valid_protocol();
        let validated = protocol.validate(hhdm()).unwrap();
        let mut memory_map = valid_memory_map();
        memory_map[4].length -= 0x1000;

        assert_eq!(
            validated.validate_memory_map(&memory_map),
            Err(ProtocolValidationError::MemoryTotalMismatch)
        );
    }
}
