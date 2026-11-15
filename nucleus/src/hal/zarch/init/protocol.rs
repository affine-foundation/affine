// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

#![allow(dead_code)]

use crate::hal::zarch::config::CONFIG_NR_CPUS;
use bitflags::bitflags;
use core::fmt;

pub const ZXFL_MAGIC: u32 = 0x5A58_464C;
pub const ZXFL_VERSION_4: u32 = 0x0000_0004;
pub const ZXFL_LOADER_MAJOR: u16 = 1;
pub const ZXFL_LOADER_MINOR: u16 = 0;
pub const ZXFL_MEM_MAP_MAX: usize = 16;
pub const ZXFL_CPU_MAP_MAX: usize = CONFIG_NR_CPUS;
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

impl fmt::Display for MemType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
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

impl fmt::Display for CpuState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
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

impl fmt::Display for CpuType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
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
    pub const ZERO: Self = unsafe { core::mem::zeroed() };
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
        let len = self.name.iter().position(|&b| b == 0).unwrap_or(self.name.len());
        core::str::from_utf8(&self.name[..len]).ok()
    }
}

/// ZXFoundationLoader boot protocol.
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

    #[inline]
    pub const fn is_valid(&self) -> bool {
        self.magic == ZXFL_MAGIC && self.version == ZXFL_VERSION_4
    }

    #[inline]
    pub fn cpus(&self) -> &[CpuInfo] {
        let count = (self.cpu_count as usize).min(ZXFL_CPU_MAP_MAX);
        &self.cpu_map[..count]
    }

    #[inline]
    pub fn modules(&self) -> &[SysModule] {
        let count = (self.module_count as usize).min(ZXFL_MODULES_MAX);
        &self.modules[..count]
    }
}

impl Default for Protocol {
    fn default() -> Self {
        Self::ZERO
    }
}