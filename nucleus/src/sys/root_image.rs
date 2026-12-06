// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

use crate::mm::{
    boot::{BootAllocError, BootMemory, PAGE_SIZE},
    dat::Permissions,
    hhdm::KERNEL_VIRTUAL_OFFSET,
    region::Region,
};
use affine_ipl::protocol::{SysModule, ValidatedProtocol};
use affine_messages::{Diagnostic, Record, ids};
use affine_uf::{
    address::{PhysAddr, PhysRange, VirtAddr, VirtRange},
    bootstrap::{ROOT_SIGNATURE_BYTES, SIGNED_ROOT_MAGIC},
};
use core::{num::NonZeroUsize, ptr, slice};
use elf::{ElfBytes, abi, endian::BigEndian, file::Class, segment::ProgramHeader};

const DATASET: &str = "ZXF.INIT";
const MAX_PROGRAM_HEADERS: usize = 64;
const PUBLIC_KEY: Option<[u8; 32]> = include!(concat!(env!("OUT_DIR"), "/root_public_key.rs"));

pub(super) fn check_development_mode(requested: bool) -> Result<(), RootImageError> {
    if requested && PUBLIC_KEY.is_some() {
        return Err(RootImageError::DevelopmentWithTrustedKey);
    }
    Ok(())
}

pub(super) enum StagedImage<'image> {
    Unsigned(&'image [u8]),
    Verified(&'image [u8]),
}

impl<'image> StagedImage<'image> {
    pub(super) fn authenticate(bytes: &'image [u8]) -> Result<Self, RootImageError> {
        let Some(signed) = bytes.strip_prefix(SIGNED_ROOT_MAGIC) else {
            if PUBLIC_KEY.is_some() {
                return Err(RootImageError::SignatureRequired);
            }
            return Ok(Self::Unsigned(bytes));
        };
        let failure = RootImageError::InvalidSignature;
        let (signature, elf) = signed
            .split_first_chunk::<ROOT_SIGNATURE_BYTES>()
            .ok_or(failure)?;
        let trust_error = RootImageError::InvalidTrustKey;
        let key = PUBLIC_KEY.ok_or(trust_error)?;
        let key = ed25519_dalek::VerifyingKey::from_bytes(&key).map_err(|_| trust_error)?;
        if key.is_weak() {
            return Err(trust_error);
        }
        key.verify_strict(elf, &ed25519_dalek::Signature::from_bytes(signature))
            .map_err(|_| failure)?;
        Ok(Self::Verified(elf))
    }

    pub(super) fn elf(&self) -> &'image [u8] {
        match *self {
            Self::Unsigned(bytes) | Self::Verified(bytes) => bytes,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RootImageError {
    Staging,
    InvalidTrustKey,
    InvalidSignature,
    SignatureRequired,
    DevelopmentWithTrustedKey,
    Header,
    Segment(u16),
    Overlap(u16),
    Entry,
    Allocation(BootAllocError),
}

impl Diagnostic for RootImageError {
    fn record(&self) -> Record {
        match *self {
            Self::Staging => ids::AFNSYEX001E,
            Self::InvalidTrustKey => ids::AFNSYEX026E,
            Self::InvalidSignature => ids::AFNSYEX022E,
            Self::SignatureRequired => ids::AFNSYEX024E,
            Self::DevelopmentWithTrustedKey => ids::AFNSYEX025E,
            Self::Header => ids::AFNSYEX002E,
            Self::Segment(index) => ids::AFNSYEX003E(index),
            Self::Overlap(index) => ids::AFNSYEX004E(index),
            Self::Entry => ids::AFNSYEX005E,
            Self::Allocation(error) => error.record(),
        }
    }
}

#[derive(Clone, Copy)]
pub struct Segment<'image> {
    pub pages: VirtRange,
    pub initialized: &'image [u8],
    pub address: VirtAddr,
    pub permissions: Permissions,
}

/// An immutable, validated static executable in reserved IPL storage.
pub struct RootImage<'image> {
    entry: VirtAddr,
    segments: [Option<Segment<'image>>; MAX_PROGRAM_HEADERS],
    count: usize,
}

#[derive(Clone, Copy)]
pub struct LoadSegment {
    pub pages: VirtRange,
    pub permissions: Permissions,
}

/// Owns the initialized physical pages in load-segment order. Each segment
/// consumes its page-rounded virtual length from the start of the Region.
pub struct LoadedRootImage {
    pub entry: VirtAddr,
    pub segments: [Option<LoadSegment>; MAX_PROGRAM_HEADERS],
    pub region: Region,
}

impl<'image> RootImage<'image> {
    pub fn parse(bytes: &'image [u8]) -> Result<Self, RootImageError> {
        let elf =
            ElfBytes::<BigEndian>::minimal_parse(bytes).map_err(|_| RootImageError::Header)?;
        let header = elf.ehdr;
        if header.class != Class::ELF64
            || header.version != u32::from(abi::EV_CURRENT)
            || header.e_machine != abi::EM_S390
            || header.e_type != abi::ET_EXEC
            || header.e_ehsize != 64
            || header.e_phoff < u64::from(header.e_ehsize)
        {
            return Err(RootImageError::Header);
        }

        let headers = elf.segments().ok_or(RootImageError::Header)?;
        if headers.is_empty() || headers.len() > MAX_PROGRAM_HEADERS {
            return Err(RootImageError::Header);
        }
        let entry = header.e_entry;
        if entry < PAGE_SIZE || !entry.is_multiple_of(2) {
            return Err(RootImageError::Entry);
        }

        let mut image = Self {
            entry: VirtAddr::new(entry),
            segments: [None; MAX_PROGRAM_HEADERS],
            count: 0,
        };
        let mut entry_present = false;
        for index in 0..headers.len() {
            let error = RootImageError::Segment(index as u16);
            let segment = headers.get(index).map_err(|_| error)?;
            match segment.p_type {
                abi::PT_LOAD if segment.p_memsz != 0 => {}
                abi::PT_LOAD if segment.p_filesz != 0 => return Err(error),
                abi::PT_DYNAMIC | abi::PT_INTERP | abi::PT_TLS => return Err(error),
                abi::PT_GNU_STACK if segment.p_flags & abi::PF_X != 0 => return Err(error),
                _ => continue,
            }
            let load = validate_segment(&elf, &segment).ok_or(error)?;
            if image.segments().any(|previous| {
                previous.pages.start() < load.pages.end()
                    && load.pages.start() < previous.pages.end()
            }) {
                return Err(RootImageError::Overlap(index as u16));
            }
            entry_present |= load.permissions == Permissions::ReadExecute
                && entry.checked_sub(load.address.get()).is_some_and(|offset| {
                    offset
                        .checked_add(2)
                        .is_some_and(|end| end <= load.initialized.len() as u64)
                });
            image.segments[image.count] = Some(load);
            image.count += 1;
        }
        if !entry_present {
            return Err(RootImageError::Entry);
        }
        Ok(image)
    }

    pub fn entry(&self) -> VirtAddr {
        self.entry
    }

    pub fn segments(&self) -> impl Iterator<Item = &Segment<'image>> {
        self.segments[..self.count].iter().flatten()
    }

    /// Free pages in the IPL ledger must be exclusively owned writable RAM
    /// in the live direct map.
    pub unsafe fn load(
        &self,
        memory: &mut BootMemory<'_>,
        ceiling: PhysAddr,
    ) -> Result<LoadedRootImage, RootImageError> {
        // The virtual spans are disjoint and each is shorter than isize::MAX.
        let bytes: u64 = self
            .segments()
            .map(|segment| segment.pages.byte_len())
            .sum();
        let pages = NonZeroUsize::new((bytes / PAGE_SIZE) as usize).ok_or(RootImageError::Entry)?;
        let allocation = memory
            .allocate(pages, NonZeroUsize::MIN, ceiling)
            .map_err(RootImageError::Allocation)?;
        let base = allocation.virtual_range().start().get() as *mut u8;
        // The ledger gives this caller exclusive writable pages outside the
        // resident image and its staging range.
        unsafe { base.write_bytes(0, bytes as usize) };
        let mut segments = [None; MAX_PROGRAM_HEADERS];
        let mut offset = 0;
        for (index, segment) in self.segments().enumerate() {
            let prefix = segment.address.get() - segment.pages.start().get();
            unsafe {
                ptr::copy_nonoverlapping(
                    segment.initialized.as_ptr(),
                    base.add((offset + prefix) as usize),
                    segment.initialized.len(),
                );
            }
            segments[index] = Some(LoadSegment {
                pages: segment.pages,
                permissions: segment.permissions,
            });
            offset += segment.pages.byte_len();
        }
        let region = unsafe { Region::from_initialized_ipl(allocation) };
        Ok(LoadedRootImage {
            entry: self.entry,
            segments,
            region,
        })
    }

    #[cfg(feature = "ipl-tests")]
    /// The supplied direct map must still cover the loaded image readably.
    pub unsafe fn check_loaded(&self, loaded: &LoadedRootImage, hhdm: affine_uf::address::Hhdm) {
        assert_eq!(loaded.entry, self.entry);
        assert_eq!(loaded.segments.iter().flatten().count(), self.count);
        let range = hhdm.physical_to_virtual(loaded.region.physical()).unwrap();
        // The test still owns the freshly populated Region. No mapping or
        // device can modify it during this comparison.
        let mut bytes = unsafe {
            core::slice::from_raw_parts(range.start().get() as *const u8, range.byte_len() as usize)
        };
        for (expected, segment) in self.segments().zip(loaded.segments.iter().flatten()) {
            assert_eq!(segment.pages, expected.pages);
            assert_eq!(segment.permissions, expected.permissions);
            let (data, remaining) = bytes.split_at(segment.pages.byte_len() as usize);
            let prefix = (expected.address.get() - expected.pages.start().get()) as usize;
            let end = prefix + expected.initialized.len();
            assert!(data[..prefix].iter().all(|&byte| byte == 0));
            assert!(data[end..].iter().all(|&byte| byte == 0));
            assert!(
                data[prefix..end] == *expected.initialized,
                "ROOT ELF COPY MISMATCH"
            );
            bytes = remaining;
        }
        assert!(bytes.is_empty());
    }
}

/// The caller must retain the immutable staging storage for 'ipl.
pub(super) unsafe fn staged_bytes<'ipl>(
    validated: ValidatedProtocol<'ipl>,
    linked_image: VirtRange,
) -> Result<Option<&'ipl [u8]>, RootImageError> {
    let hhdm = validated.hhdm();
    let modules = validated
        .protocol()
        .modules()
        .map_err(|_| RootImageError::Staging)?;
    let Some(index) = modules
        .iter()
        .position(|module| module.name_str() == Some(DATASET))
    else {
        return Ok(None);
    };
    let extent = |module: &SysModule| {
        PhysRange::from_start_len(PhysAddr::new(module.phys_start), module.size_bytes)
            .map_err(|_| RootImageError::Staging)
    };
    let selected = extent(&modules[index])?;
    let linked = hhdm
        .virtual_to_physical(linked_image)
        .map_err(|_| RootImageError::Staging)?;
    if !validated.kernel_image().contains(selected)
        || selected.start() < linked.end()
        || !selected.start().get().is_multiple_of(PAGE_SIZE)
        || selected.byte_len() > isize::MAX as u64
    {
        return Err(RootImageError::Staging);
    }
    for (other, module) in modules.iter().enumerate() {
        if other != index
            && (module.name_str() == Some(DATASET) || selected.overlaps(extent(module)?))
        {
            return Err(RootImageError::Staging);
        }
    }
    let image = hhdm
        .physical_to_virtual(selected)
        .map_err(|_| RootImageError::Staging)?;
    // The validated range stays reserved across IPL and is within the
    // loader's kernel extent beyond the linked nucleus.
    let bytes = unsafe {
        slice::from_raw_parts(image.start().get() as *const u8, image.byte_len() as usize)
    };
    Ok(Some(bytes))
}

fn validate_segment<'image>(
    elf: &ElfBytes<'image, BigEndian>,
    header: &ProgramHeader,
) -> Option<Segment<'image>> {
    let ProgramHeader {
        p_vaddr,
        p_offset,
        p_filesz,
        p_memsz,
        p_flags,
        p_align,
        ..
    } = *header;
    if p_filesz > p_memsz || p_vaddr < PAGE_SIZE || (p_vaddr ^ p_offset) & (PAGE_SIZE - 1) != 0 {
        return None;
    }
    if p_align > 1 && (!p_align.is_power_of_two() || (p_vaddr ^ p_offset) & (p_align - 1) != 0) {
        return None;
    }
    let permissions = match p_flags {
        abi::PF_R => Permissions::ReadOnly,
        flags if flags == abi::PF_R | abi::PF_X => Permissions::ReadExecute,
        flags if flags == abi::PF_R | abi::PF_W => Permissions::ReadWrite,
        _ => return None,
    };
    let start = p_vaddr & !(PAGE_SIZE - 1);
    let end = p_vaddr
        .checked_add(p_memsz)?
        .checked_next_multiple_of(PAGE_SIZE)?;
    if end > KERNEL_VIRTUAL_OFFSET {
        return None;
    }
    let pages = VirtRange::new(VirtAddr::new(start), VirtAddr::new(end)).ok()?;
    let initialized = elf.segment_data(header).ok()?;
    Some(Segment {
        pages,
        initialized,
        address: VirtAddr::new(p_vaddr),
        permissions,
    })
}

impl LoadedRootImage {
    /// Install the initialized Region pages and a zeroed stack in a new Space.
    /// The caller destroys the private Space if any part of setup fails.
    pub(super) fn map<'a, 'ipl>(
        self,
        context: &mut crate::sync::KernelContext<'_>,
        dat: &crate::mm::dat::Dat,
        frames: &'a crate::mm::frames::FrameAllocator<'ipl>,
        space: &mut crate::mm::dat::AddressSpace<'a, 'ipl>,
    ) -> Result<(VirtAddr, VirtAddr, VirtAddr), Record> {
        use crate::hal::zarch::cpu::dat::Granule;

        const STACK_TOP: u64 = 0x0000_7FFF_FFFF_F000;
        const STACK_PAGES: u64 = 16;
        let stack_base = STACK_TOP - STACK_PAGES * PAGE_SIZE;
        let guard = stack_base - PAGE_SIZE;
        if self.segments.iter().flatten().any(|segment| {
            segment.pages.start().get() < STACK_TOP && segment.pages.end().get() > guard
        }) {
            return Err(ids::AFNSYEX014E);
        }
        let manifest = self
            .first_free_page(STACK_TOP, KERNEL_VIRTUAL_OFFSET)
            .or_else(|| self.first_free_page(PAGE_SIZE, guard))
            .ok_or(ids::AFNSYEX021E)?;

        let entry = self.map_segments(context, frames, space)?;
        for address in (stack_base..STACK_TOP).step_by(PAGE_SIZE as usize) {
            let backing = dat
                .allocate(frames, context, Granule::Page)
                .map_err(|error| error.record())?;
            if let Err((error, backing)) = space.map(
                context,
                VirtAddr::new(address),
                backing,
                Permissions::ReadWrite,
            ) {
                backing.release(context);
                return Err(error.record());
            }
        }

        let sp = STACK_TOP - crate::hal::zarch::cpu::types::STACK_FRAME_SIZE as u64;
        Ok((entry, VirtAddr::new(sp), manifest))
    }

    fn first_free_page(&self, mut start: u64, end: u64) -> Option<VirtAddr> {
        while start < end {
            let candidate = VirtAddr::new(start);
            let Some(segment) = self.segments.iter().flatten().find(|segment| {
                segment.pages.start() <= candidate && candidate < segment.pages.end()
            }) else {
                return Some(candidate);
            };
            start = segment.pages.end().get();
        }
        None
    }

    pub(crate) fn map_segments<'a, 'ipl>(
        self,
        context: &mut crate::sync::KernelContext<'_>,
        frames: &'a crate::mm::frames::FrameAllocator<'ipl>,
        space: &mut crate::mm::dat::AddressSpace<'a, 'ipl>,
    ) -> Result<VirtAddr, Record> {
        let pool = frames.root_pool();
        let mut tail = Some(self.region);
        for segment in self.segments.into_iter().flatten() {
            for address in
                (segment.pages.start().get()..segment.pages.end().get()).step_by(PAGE_SIZE as usize)
            {
                let Some(region) = tail.take() else {
                    return Err(ids::AFNSYEX001E);
                };
                let page = if region.physical().byte_len() == PAGE_SIZE {
                    region
                } else {
                    let (page, rest) = region.split(PAGE_SIZE).map_err(|_| ids::AFNSYEX001E)?;
                    tail = Some(rest);
                    page
                };
                let owner = page
                    .share(context, &pool)
                    .map_err(|(error, _)| error.record())?;
                let result =
                    space.map_region(context, VirtAddr::new(address), &owner, segment.permissions);
                owner.release(context, |_, _| {});
                result.map_err(|error| error.record())?;
            }
        }

        Ok(self.entry)
    }
}
