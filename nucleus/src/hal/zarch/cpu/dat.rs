// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

use super::ctlreg::Asce;
use affine_uf::address::{PhysAddr, VirtAddr};
use core::arch::asm;
use core::sync::atomic::AtomicU64;

pub const PAGE_BYTES: u64 = 1 << 12;

const TABLE_INVALID: u64 = 0x020;
const NO_EXECUTE: u64 = 0x100;
const READ_ONLY: u64 = 0x200;
const FORMAT_CONTROL: u64 = 0x400;
const TABLE_LENGTH: u64 = 3;
// PoP, Translation Tables. Bit 63 is ignored in a PTE. Bit 50 is
// ignored in format-1 STEs and RTTEs while ACCF validity (bit 47) is zero.
const PAGE_SOFTWARE_NO_EXECUTE: u64 = 1;
const LARGE_SOFTWARE_NO_EXECUTE: u64 = 0x2000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Granule {
    Page,
    Segment,
    Region,
}

impl Granule {
    pub const fn bytes(self) -> u64 {
        1 << self.level().shift()
    }

    pub const fn level(self) -> Level {
        match self {
            Self::Page => Level::Page,
            Self::Segment => Level::Segment,
            Self::Region => Level::RegionThird,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Permissions {
    ReadOnly,
    ReadWrite,
    ReadExecute,
}

impl Permissions {
    const fn bits(self, iep: bool) -> u64 {
        match self {
            Self::ReadOnly => READ_ONLY | if iep { NO_EXECUTE } else { 0 },
            Self::ReadWrite => {
                if iep {
                    NO_EXECUTE
                } else {
                    0
                }
            }
            Self::ReadExecute => READ_ONLY,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Level {
    Segment = 0,
    RegionThird = 1,
    RegionSecond = 2,
    RegionFirst = 3,
    Page,
}

impl Level {
    pub const fn shift(self) -> u32 {
        match self {
            Self::Page => 12,
            Self::Segment => 20,
            Self::RegionThird => 31,
            Self::RegionSecond => 42,
            Self::RegionFirst => 53,
        }
    }

    pub const fn entries(self) -> usize {
        match self {
            Self::Page => 256,
            _ => 2048,
        }
    }

    pub const fn index(self, address: VirtAddr) -> usize {
        ((address.get() >> self.shift()) as usize) & (self.entries() - 1)
    }

    /// Return the table index in IDTE's architected R2 operand field.
    pub const fn invalidation_index(self, address: VirtAddr) -> u64 {
        let shift = self.shift();
        let index = (address.get() >> shift) & (self.entries() as u64 - 1);
        index << shift
    }

    pub const fn child(self) -> Option<Self> {
        match self {
            Self::RegionFirst => Some(Self::RegionSecond),
            Self::RegionSecond => Some(Self::RegionThird),
            Self::RegionThird => Some(Self::Segment),
            Self::Segment => Some(Self::Page),
            Self::Page => None,
        }
    }

    const fn table_type(self) -> u64 {
        (self as u64) << 2
    }

    pub const fn asce(self, origin: PhysAddr) -> Asce {
        Asce::from_bits(origin.get() | self.table_type() | TABLE_LENGTH)
    }

    pub const fn root_supports(self, address: VirtAddr) -> bool {
        self.shift() + 11 >= 64 || (address.get() >> (self.shift() + 11)) == 0
    }

    pub const fn invalid(self) -> Entry {
        Entry(match self {
            Self::Page => FORMAT_CONTROL,
            _ => TABLE_INVALID | self.table_type(),
        })
    }

    pub const fn is_invalid(self, entry: Entry) -> bool {
        let invalid = match self {
            Self::Page => FORMAT_CONTROL,
            _ => TABLE_INVALID,
        };
        entry.0 & invalid != 0
    }

    pub const fn table(self, child_origin: PhysAddr) -> Entry {
        let length = match self {
            Self::Segment => 0,
            _ => TABLE_LENGTH,
        };
        Entry(child_origin.get() | self.table_type() | length)
    }

    pub const fn table_origin(self, entry: Entry) -> PhysAddr {
        let mask = match self {
            Self::Segment => 0x7ff,
            _ => 0xfff,
        };
        PhysAddr::new(entry.0 & !mask)
    }

    pub const fn leaf_granule(self, entry: Entry) -> Option<Granule> {
        match self {
            Self::Page => Some(Granule::Page),
            Self::Segment if entry.0 & FORMAT_CONTROL != 0 => Some(Granule::Segment),
            Self::RegionThird if entry.0 & FORMAT_CONTROL != 0 => Some(Granule::Region),
            _ => None,
        }
    }

    pub const fn leaf(self, physical: PhysAddr, rights: Permissions, iep: bool) -> Entry {
        let format = match self {
            Self::Page => 0,
            _ => FORMAT_CONTROL | self.table_type(),
        };
        Entry(physical.get() | format | rights.bits(iep))
    }

    /// Encode an owned Space mapping, preserving its logical rights on
    /// processors without hardware instruction-execution protection.
    pub(crate) const fn space_leaf(
        self,
        physical: PhysAddr,
        rights: Permissions,
        iep: bool,
    ) -> Entry {
        let entry = self.leaf(physical, rights, iep);
        match (rights, iep) {
            (Permissions::ReadExecute, _) | (_, true) => entry,
            (_, false) => Entry(entry.0 | self.software_no_execute()),
        }
    }

    pub(crate) const fn space_executable(self, entry: Entry, iep: bool) -> bool {
        if iep {
            entry.executable()
        } else {
            entry.0 & self.software_no_execute() == 0
        }
    }

    const fn software_no_execute(self) -> u64 {
        match self {
            Self::Page => PAGE_SOFTWARE_NO_EXECUTE,
            _ => LARGE_SOFTWARE_NO_EXECUTE,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Entry(pub u64);

impl Entry {
    pub const fn physical(self, granule: Granule) -> PhysAddr {
        PhysAddr::new(self.0 & !(granule.bytes() - 1))
    }

    pub const fn writable(self) -> bool {
        self.0 & READ_ONLY == 0
    }

    pub const fn executable(self) -> bool {
        self.0 & NO_EXECUTE == 0
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum InvalidationScope {
    Configuration,
    Local,
}

/// Serialize and clear the executing CPU's TLB without signalling peers.
pub(crate) fn purge_local_tlb() {
    unsafe { asm!("ptlb", options(nostack, preserves_flags)) };
}

macro_rules! invalidate {
    ($scope:expr, $instruction:literal, $($operands:tt)*) => {
        match $scope {
            InvalidationScope::Configuration => asm!(
                $instruction,
                $($operands)*
                mask = const 0,
                options(nostack),
            ),
            InvalidationScope::Local => asm!(
                $instruction,
                $($operands)*
                mask = const 1,
                options(nostack),
            ),
        }
    };
}

/// The origin must name a live page table. Local requires facility 51
/// and a caller that excludes stale translations on other CPUs.
pub unsafe fn invalidate_page(origin: PhysAddr, address: VirtAddr, scope: InvalidationScope) {
    unsafe {
        invalidate!(
            scope,
            "ipte {origin},{address},0,{mask}",
            origin = in(reg_addr) origin.get(),
            address = in(reg_addr) address.get(),
        );
    }
}

/// Invalidate adjacent entries in one live page table. In addition to the
/// requirements of `invalidate_page`, the caller needs facility 13 and
/// must serialize page-table edits across the entire range.
pub unsafe fn invalidate_pages(
    origin: PhysAddr,
    address: VirtAddr,
    additional: u8,
    scope: InvalidationScope,
) {
    assert!(Level::Page.index(address) + usize::from(additional) < Level::Page.entries());
    unsafe {
        // If interrupted, the instruction updates the address and remaining
        // count in the saved registers so it can resume at the same PSW.
        invalidate!(
            scope,
            "ipte {origin},{address},{additional},{mask}",
            origin = in(reg_addr) origin.get(),
            address = inout(reg_addr) address.get() => _,
            additional = inout(reg_addr) u64::from(additional) => _,
        );
    }
}

/// Replace a live DAT entry and purge the TLBs of the configuration on success.
/// The CPU must support the DAT-enhancement facility. The entry must be
/// accessible as an aligned doubleword in the current address space.
pub unsafe fn replace_and_purge(word: &AtomicU64, expected: Entry, replacement: Entry) -> bool {
    // General registers 2 and 3 form the even/odd compare-and-replace pair.
    // Bit 63 of the address operand requests a TLB purge.
    let operand = (word.as_ptr() as u64) | 1;
    let cc: u32;
    unsafe {
        asm!(
            "cspg %r2,{operand}",
            "ipm {cc}",
            "srl {cc},28",
            inout("r2") expected.0 => _,
            in("r3") replacement.0,
            operand = in(reg_addr) operand,
            cc = lateout(reg) cc,
            options(nostack),
        );
    }
    cc & 3 == 0
}

pub unsafe fn invalidate_table_entry(
    level: Level,
    origin: PhysAddr,
    address: VirtAddr,
    scope: InvalidationScope,
) {
    let designation = origin.get() | level.table_type();
    let index = level.invalidation_index(address);
    unsafe {
        invalidate!(
            scope,
            "idte {designation},0,{index},{mask}",
            designation = in(reg_addr) designation,
            index = in(reg_addr) index,
        );
    }
}

pub unsafe fn clear_asce(asce: Asce, scope: InvalidationScope) {
    unsafe {
        invalidate!(
            scope,
            "idte {designation},{asce},{clear},{mask}",
            designation = in(reg) 0u64,
            asce = in(reg_addr) asce.into_bits(),
            clear = in(reg_addr) 1u64 << (63 - 52),
        );
    }
}
