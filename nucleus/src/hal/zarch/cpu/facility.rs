// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

#![allow(dead_code)]

use spin::Once;
use core::arch::asm;

pub const STFLE_MAX_DWORDS: usize = 32;

#[repr(u32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Facility {
    N3                             = 0,   // N3 instructions installed.
    ZArchInstalled                 = 1,   // z/Architecture architectural mode installed.
    ZArchActive                    = 2,   // z/Architecture architectural mode active.
    DatEnhancement                 = 3,   // DAT-enhancement (IDTE, CSPG).
    IdteSegmentClear               = 4,   // IDTE selectively clears seg-table entries.
    IdteRegionClear                = 5,   // IDTE selectively clears region-table entries.
    AsnLxReuse                     = 6,   // ASN-and-LX-Reuse (PC/PT).
    Stfle                          = 7,   // STFLE instruction.
    Edat1                          = 8,   // Enhanced-DAT-1 (1 MiB large pages).
    SenseRunStatus                 = 9,   // Sense-Running-Status facility.
    CondSske                       = 10,  // Conditional-SSKE facility.
    ConfigurationTopology          = 11,  // Configuration-topology facility.
    ApQueryInfo                    = 12,  // AP Query Configuration Information
    IpteRange                      = 13,  // IPTE-range facility.
    NonquiescingKeySetting         = 14,  // Nonquiescing-key-setting facility.
    ApFacilityTest                 = 15,  // AP Facilities Test
    ExtendedTranslation2           = 16,  // Extended Translation facility 2
    Msa                            = 17,  // Message-Security-Assist (KIMD/KLMD/KM).
    LongDisplacement               = 18,  // Long-displacement facility.
    LongDisplacementHiPerf         = 19,  // Long-displacement facility high performance. (If )
    HfpMaddSub                     = 20,  // HFP-multiply-and-add/subtract.
    Eimm                           = 21,  // Extended-immediate facility.
    ExtendedTranslation3           = 22,  // Extended-translation facility 3.
    HfpUnnormExt                   = 23,  // HFP-unnormalized-extension facility.
    Etf2Enhancement                = 24,  // ETF2-Enhancement facility.
    StoreClockFast                 = 25,  // Store-clock-fast (STCKF).
    ParsingEnhancement             = 26,  // Parsing-Enhancement facility.
    Mvcos                          = 27,  // Move-with-Optional-Specifications.
    TodClockSteering               = 28,  // TOD-clock-steering facility.
    Etf3Enhancement                = 30,  // ETF3-Enhancement facility
    ExtractCpuTime                 = 31,  // Extract CPU Time facility.
    CmpSwapAndStore                = 32,  // Compare-and-Swap-and-Store facility.
    CmpSwapAndStore2               = 33,  // Compare-and-Swap-and-Store facility 2.
    GenInstExt                     = 34,  // General-instructions-extension facility.
    ExecuteExt                     = 35,  // Execute-extensions facility.
    EnhancedMonitor                = 36,  // Enhanced Monitor facility.
    FpExtension                    = 37,  // Floating-point-extension facility.
    OrderPreservingCompression     = 38,  // Order-Preserving-Compression facility.
    LoadProgramParams              = 40,  // Load-program-parameters facility.
    FpSupportEnh                   = 41,  // Floating-point-support-enhancement facilities.
    Dfp                            = 42,  // DFP (decimal-floating-point) facility.
    DfpHighPerformance             = 43,  // DFP facility has high performance.
    Pfpo                           = 44,  // PFPO instruction.
    DistinctOperands               = 45,  // Distinct-operands, fast-BCR, highword, popcount, interlocked-access 1, load/store-on-cond 1.
    CmpscEnhancement               = 47,  // CMPSC-Enhancement facility.
    DecimalFpZonedConversion       = 48,  // Decimal-Floating-Point Zoned-Conversion facility.
    MiscInstExt1                   = 49,  // Miscellaneous-instruction-extensions 1 (exec-hint, load-and-trap, PAI).
    ConstrTe                       = 50,  // Constrained Transactional-Execution.
    LocalTlbClearing               = 51,  // Local-TLB-clearing facility.
    InterlockedAccess2             = 52,  // Interlocked-Access facility 2.
    LoadStoreOnCond2               = 53,  // Load/store-on-condition 2 + load-and-zero-rightmost-byte.
    EntropyEncodingCompression     = 54,  // Entropy-Encoding Compression facility.
    MsaExt5                        = 57,  // MSA extension 5.
    MiscInstExt2                   = 58,  // Miscellaneous-instruction-extensions 2.
    MiscInstExt3                   = 61,  // Miscellaneous-instruction-extensions 3.
    ResetRefBitsMultiple           = 66,  // Reset-Reference-Bits-Multiple facility.
    CpuMeasCounter                 = 67,  // CPU-measurement counter facility.
    CpuMeasSampling                = 68,  // CPU-measurement sampling facility.
    TransactionalExec              = 73,  // Transactional-Execution.
    StoreHypervisorInfo            = 74,  // Store-hypervisor-information facility.
    AccessExcFetchStoreInd         = 75,  // Access-exception-fetch/store indication
    MsaExt3                        = 76,  // MSA extension 3.
    MsaExt4                        = 77,  // MSA extension 4.
    Edat2                          = 78,  // Enhanced-DAT-2 (2 GiB large pages).
    DfpPackedConversion            = 80,  // Decimal-floating-point packed-conversion facility.
    PpaInOrder                     = 81,  // PPA-in-order facility.
    MiscInstExt4                   = 84,  // Miscellaneous-instruction-extensions 4.
    SequentialInstFetching         = 85,  // Sequential-Instruction-Fetching facility.
    MsaExt12                       = 86,  // Message-Security-Assist Extension 12
    PloExt                         = 87,  // PLO-Extension facility.
    Vector                         = 129, // Vector facility for z/Architecture.
    InstructionExecProtection      = 130, // Instruction-Execution-Protection facility
    SideEffectAccess               = 131, // Side-Effect-Access facility and Enhanced-Suppression-On-Protection facility.
    GuardedStorage                 = 133, // Guarded-storage facility.
    VectorPackedDecimal            = 134, // Vector-Packed-Decimal facility (implies 129).
    VectorEnh1                     = 135, // Vector-Enhancements facility 1 (implies 129).
    ConfigZarchArchMode            = 138, // Configuration-z/Architecture-architectural-mode.
    MultipleEpoch                  = 139, // Multiple-epoch facility (implies 25, 28).
    StoreCpuCounterMultiple        = 142, // Store-CPU-counter-multiple facility.
    TestPendingExtInt              = 144, // Test-pending-external-interruption facility.
    InsertRefBitsMultiple          = 145, // Insert-Reference-Bits-Multiple facility.
    MsaExt8                        = 146, // Message-Security-Assist Extension 8.
    VectorEnh2                     = 148, // Vector-Enhancements facility 2 (implies 129, 135).
    MovePageAndSetKey              = 149, // Move-Page-and-Set-Key facility (implies bit 14).
    EnhancedSort                   = 150, // Enhanced sort facility.
    DeflateConversion              = 151, // DEFLATE-conversion facility.
    VectorPackedDecimalEnh         = 152, // Vector-Packed-Decimal-Enhancement (implies 129, 134).
    MsaExt9                        = 155, // MSA extension 9 (implies 76, 77).
    UltravisorCall                 = 158, // Ultravisor-Call facility.
    SecureExecutionUnpack          = 161, // Secure-Execution-Unpack facility.
    Nnpa                           = 165, // Neural-Network-Processing-Assist.
    Esa390CompatMode               = 168, // ESA/390-Compatibility-Mode facility.
    SkeyRemoval                    = 169, // Storage-Key Removal facility.
    IneffNonconstrainedTransaction = 170, // Ineffective-nonconstrained-transaction facility
    VectorPackedDecimal2           = 192, // Vector-Packed-Decimal Enhancement facility 2
    Bear                           = 193, // Bare enhancement facility.
    ResetDatProtection             = 194, // Reset-Dat-Protection facility.
    ProcActivityInst               = 196, // Processor-Activity-Instrumentation facility.
    ProcActivityInstExt1           = 197, // Processor-Activity-Instrumentation-Extension 1 facility.
    VectorEnhancements3            = 198, // Vector-Enhancements facility 3.
    VectorPackedDecimal3           = 199, // Vector-Packed-Decimal Enhancement facility 3
    ConcurrentFuncs                = 201, // concurrent-functions facility.
}

#[repr(transparent)]
#[derive(Clone, Copy, Debug, Default)]
pub struct FacilityList([u64; STFLE_MAX_DWORDS]);

impl FacilityList {
    pub const fn empty() -> Self {
        Self([0; STFLE_MAX_DWORDS])
    }

    pub fn from_slice(src: &[u64]) -> Self {
        let mut list = Self::empty();
        let n = src.len().min(STFLE_MAX_DWORDS);
        list.0[..n].copy_from_slice(&src[..n]);
        list
    }

    #[inline]
    pub const fn has(&self, f: Facility) -> bool {
        self.has_raw(f as u32)
    }

    #[inline]
    pub const fn has_raw(&self, bit: u32) -> bool {
        let dword = (bit / 64) as usize;
        let pos = bit % 64;
        if dword >= STFLE_MAX_DWORDS {
            return false;
        }
        (self.0[dword] & (1u64 << (63 - pos))) != 0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StfleError {
    EmptyBuffer,
    BufferTooLarge,
    BufferTooSmall { needed_dwords: usize },
}

pub fn detect(fac_list: &mut [u64]) -> Result<usize, StfleError> {
    if fac_list.is_empty() {
        return Err(StfleError::EmptyBuffer);
    }
    if fac_list.len() > 256 {
        return Err(StfleError::BufferTooLarge);
    }

    fac_list.fill(0);

    let mut r0 = (fac_list.len() - 1) as u64;
    let cc: u32;

    unsafe {
        asm!(
            "stfle   0({addr})", 
            "ipm     {cc}",
            "srl     {cc}, 28",
            addr = in(reg_addr) fac_list.as_mut_ptr(),
            inout("r0") r0,
            cc = out(reg) cc,
            options(nostack),
        );
    }

    let dwords = ((r0 & 0xFF) as usize) + 1;
    if (cc & 0x3) == 3 {
        return Err(StfleError::BufferTooSmall {
            needed_dwords: dwords,
        });
    }

    Ok(dwords)
}

static FACILITIES: Once<FacilityList> = Once::new();

pub fn init(provided: Option<&[u64]>) -> &'static FacilityList {
    FACILITIES.call_once(|| match provided {
        Some(slice) => FacilityList::from_slice(slice),
        None => {
            let mut list = FacilityList::empty();
            let _stored = detect(&mut list.0).expect("STFLE failed");
            list
        }
    })
}

#[inline]
pub fn get() -> &'static FacilityList {
    FACILITIES.get().expect("CPU facilities not initialized")
}

#[inline]
pub fn has(f: Facility) -> bool {
    get().has(f)
}