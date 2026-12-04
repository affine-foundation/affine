// SPDX-License-Identifier: Apache-2.0

use super::{handle, slots::Slots};
use affine_abi::{
    bootstrap::Manifest,
    object::{Handle, ObjectType, Rights},
    status::StatusCode,
    syscall::{REGION_INFO, REGION_LOAD, REGION_MERGE, REGION_SPLIT, REGION_ZERO, SPACE_MAP},
};
use affine_zx::syscall;
use elf::{ElfBytes, abi, endian::BigEndian, file::Class};

const TERMINAL_IMAGE: &[u8] =
    include_bytes!(env!("AFFINE_TERMINAL_IMAGE", "Build with cargo xtask demo"));
const STORAGE_IMAGE: &[u8] =
    include_bytes!(env!("AFFINE_DASD_IMAGE", "Build with cargo xtask demo"));
pub(super) const PAGE: u64 = 4096;
pub const ENTRY: u64 = 0x0040_0000;
const MAX_IMAGE_PAGES: usize = 16;
const STACK_PAGES: usize = 6;
const STACK_BASE: u64 = 0x0080_0000;
pub const STACK: u64 = STACK_BASE + STACK_PAGES as u64 * PAGE - 160;

pub struct Image {
    regions: [Handle; MAX_IMAGE_PAGES + STACK_PAGES],
    permissions: [Rights; MAX_IMAGE_PAGES],
    image_pages: usize,
    source: Handle,
    scratch: Option<Handle>,
}

impl Image {
    pub fn prepare(
        pool: Handle,
        manifest: &Manifest<'_>,
        slots: &mut Slots,
    ) -> Result<Self, StatusCode> {
        Self::prepare_bytes(TERMINAL_IMAGE, pool, manifest, slots, 0)
    }

    pub fn prepare_storage(
        pool: Handle,
        manifest: &Manifest<'_>,
        slots: &mut Slots,
    ) -> Result<Self, StatusCode> {
        Self::prepare_bytes(STORAGE_IMAGE, pool, manifest, slots, 2)
    }

    fn prepare_bytes(
        image: &[u8],
        pool: Handle,
        manifest: &Manifest<'_>,
        slots: &mut Slots,
        scratch_pages: usize,
    ) -> Result<Self, StatusCode> {
        let invalid = StatusCode::INVALID_ARGUMENT;
        let elf = ElfBytes::<BigEndian>::minimal_parse(image).map_err(|_| invalid)?;
        if elf.ehdr.class != Class::ELF64
            || elf.ehdr.e_type != abi::ET_EXEC
            || elf.ehdr.e_machine != abi::EM_S390
            || elf.ehdr.e_entry != ENTRY
        {
            return Err(invalid);
        }
        let mut pages = [None; MAX_IMAGE_PAGES];
        for segment in elf.segments().ok_or(invalid)? {
            match segment.p_type {
                abi::PT_GNU_STACK if segment.p_flags == abi::PF_R | abi::PF_W => continue,
                abi::PT_LOAD => {}
                _ => return Err(invalid),
            }
            let mut rights = Rights::READ;
            match segment.p_flags {
                abi::PF_R => {}
                flags if flags == abi::PF_R | abi::PF_X => rights |= Rights::EXEC,
                _ => return Err(invalid),
            }
            if segment.p_filesz == 0
                || segment.p_filesz != segment.p_memsz
                || !segment.p_offset.is_multiple_of(PAGE)
                || !segment.p_vaddr.is_multiple_of(PAGE)
            {
                return Err(invalid);
            }
            let offset = segment.p_vaddr.checked_sub(ENTRY).ok_or(invalid)?;
            let mut index = usize::try_from(offset / PAGE).map_err(|_| invalid)?;
            for chunk in elf
                .segment_data(&segment)
                .map_err(|_| invalid)?
                .chunks(PAGE as usize)
            {
                let slot = pages.get_mut(index).ok_or(invalid)?;
                if slot.replace((chunk, rights)).is_some() {
                    return Err(invalid);
                }
                index += 1;
            }
        }
        if !pages[0].is_some_and(|(_, rights)| rights.contains(Rights::EXEC)) {
            return Err(invalid);
        }

        let image_pages = pages.iter().rposition(Option::is_some).ok_or(invalid)? + 1;
        let mapped_pages = image_pages + STACK_PAGES;
        let total = (mapped_pages + scratch_pages) as u64 * PAGE;
        let mut source = None;
        for grant in manifest
            .grants()
            .filter(|grant| grant.kind() == Some(ObjectType::Region))
        {
            let [length, granule, _] = syscall::call(REGION_INFO, grant.handle, [0; 4])?;
            if granule == PAGE && length > total {
                source = Some((grant.handle, length));
                break;
            }
        }
        let (source, length) = source.ok_or(StatusCode::OUT_OF_FRAMES)?;
        // Carve from the high end so another image can use the same manifest Region.
        let first = handle(
            REGION_SPLIT,
            source,
            [length - total, slots.take()?, pool.raw(), 0],
        )?;
        let mut regions = [first; MAX_IMAGE_PAGES + STACK_PAGES];
        for index in 1..mapped_pages {
            regions[index] = handle(
                REGION_SPLIT,
                regions[index - 1],
                [PAGE, slots.take()?, pool.raw(), 0],
            )?;
        }
        let scratch = if scratch_pages != 0 {
            Some(handle(
                REGION_SPLIT,
                regions[mapped_pages - 1],
                [PAGE, slots.take()?, pool.raw(), 0],
            )?)
        } else {
            None
        };
        let mut permissions = [Rights::empty(); MAX_IMAGE_PAGES];
        for (index, page) in pages.into_iter().enumerate() {
            if let Some((bytes, rights)) = page {
                syscall::call(
                    REGION_LOAD,
                    regions[index],
                    [bytes.as_ptr().addr() as u64, bytes.len() as u64, 0, 0],
                )?;
                permissions[index] = rights;
            }
        }
        Ok(Self {
            regions,
            permissions,
            image_pages,
            source,
            scratch,
        })
    }

    pub fn map(&self, space: Handle) -> Result<(), StatusCode> {
        for (index, region) in self.regions[..self.image_pages + STACK_PAGES]
            .iter()
            .enumerate()
        {
            let (address, rights) = if index < self.image_pages {
                (ENTRY + index as u64 * PAGE, self.permissions[index])
            } else {
                syscall::call(REGION_ZERO, *region, [0; 4])?;
                (
                    STACK_BASE + (index - self.image_pages) as u64 * PAGE,
                    Rights::READ | Rights::WRITE,
                )
            };
            if !rights.is_empty() {
                syscall::call(
                    SPACE_MAP,
                    space,
                    [address, region.raw(), 0, u64::from(rights.bits())],
                )?;
            }
        }
        Ok(())
    }

    pub fn scratch(&self) -> Option<Handle> {
        self.scratch
    }

    pub fn release(self, slots: &mut Slots) -> Result<(), StatusCode> {
        for region in self
            .regions
            .into_iter()
            .take(self.image_pages + STACK_PAGES)
            .chain(self.scratch)
        {
            syscall::call(REGION_MERGE, self.source, [region.raw(), 0, 0, 0])?;
            slots.put(region.index())?;
        }
        Ok(())
    }
}
