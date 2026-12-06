// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

use crate::{Diagnostic, Record, ids};
use affine_ipl::protocol::ProtocolValidationError;
use affine_uf::address::{HhdmError, RangeError};

impl Diagnostic for RangeError {
    fn record(&self) -> Record {
        match *self {
            Self::Empty => ids::AFNMMHD005E,
            Self::Reversed => ids::AFNMMHD006E,
            Self::Overflow => ids::AFNMMHD007E,
        }
    }
}

impl Diagnostic for HhdmError {
    fn record(&self) -> Record {
        match *self {
            Self::InvalidCoverage => ids::AFNMMHD001E,
            Self::OutsideCoverage => ids::AFNMMHD002E,
            Self::OutsideWindow => ids::AFNMMHD003E,
            Self::AddressOverflow => ids::AFNMMHD004E,
            Self::InvalidRange(error) => error.record(),
        }
    }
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
