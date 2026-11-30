// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

use super::{CHILD_ENTRY, CHILD_STACK, map, syscall};
use affine_abi::{
    object::{Handle, Rights},
    status::StatusCode,
    syscall::{REGION_LOAD, REGION_ZERO},
};
use elf::{ElfBytes, abi, endian::BigEndian, file::Class};

const IMAGE: &[u8] = include_bytes!(env!(
    "AFFINE_CHILD_IMAGE",
    "Build with cargo xtask build --only init"
));
const DASD: &[u8] = include_bytes!(env!(
    "AFFINE_DASD_IMAGE",
    "Build with cargo xtask build --only init"
));

pub struct Child {
    text: &'static [u8],
    constants: &'static [u8],
}

impl Child {
    /// Validate the executable and read-only segments produced by child.ld.
    pub fn parse(page: u64) -> Result<Self, StatusCode> {
        Self::parse_image(IMAGE, page)
    }

    pub fn dasd(page: u64) -> Result<Self, StatusCode> {
        Self::parse_image(DASD, page)
    }

    fn parse_image(image: &'static [u8], page: u64) -> Result<Self, StatusCode> {
        let invalid = StatusCode::INVALID_ARGUMENT;
        let elf = ElfBytes::<BigEndian>::minimal_parse(image).map_err(|_| invalid)?;
        if page != 4096
            || elf.ehdr.class != Class::ELF64
            || elf.ehdr.e_machine != abi::EM_S390
            || elf.ehdr.e_type != abi::ET_EXEC
            || elf.ehdr.e_entry != CHILD_ENTRY
        {
            return Err(invalid);
        }

        let mut text = None;
        let mut constants = None;
        for header in elf.segments().ok_or(invalid)? {
            let slot = match header.p_type {
                abi::PT_GNU_STACK if header.p_flags & abi::PF_X == 0 => continue,
                abi::PT_LOAD
                    if header.p_vaddr == CHILD_ENTRY && header.p_flags == abi::PF_R | abi::PF_X =>
                {
                    &mut text
                }
                abi::PT_LOAD
                    if header.p_vaddr == CHILD_ENTRY + 2 * page && header.p_flags == abi::PF_R =>
                {
                    &mut constants
                }
                _ => return Err(invalid),
            };
            if slot.is_some()
                || header.p_filesz == 0
                || header.p_filesz != header.p_memsz
                || header.p_memsz
                    > if header.p_vaddr == CHILD_ENTRY {
                        2 * page
                    } else {
                        page
                    }
                || !header.p_offset.is_multiple_of(page)
            {
                return Err(invalid);
            }
            *slot = Some(elf.segment_data(&header).map_err(|_| invalid)?);
        }
        Ok(Self {
            text: text.ok_or(invalid)?,
            constants: constants.ok_or(invalid)?,
        })
    }

    pub fn load(
        &self,
        [first, second, constants, stack]: [Handle; 4],
        page: u64,
    ) -> Result<(), StatusCode> {
        let (text, remaining) = self.text.split_at(self.text.len().min(page as usize));
        for (region, data) in [
            (first, text),
            (second, remaining),
            (constants, self.constants),
            (stack, &[]),
        ] {
            if data.is_empty() {
                syscall::call(REGION_ZERO, region, [0; 4])?;
            } else {
                syscall::call(
                    REGION_LOAD,
                    region,
                    [data.as_ptr().addr() as u64, data.len() as u64, 0, 0],
                )?;
            }
        }
        Ok(())
    }

    pub fn map(
        space: Handle,
        [first, second, constants, stack]: [Handle; 4],
        page: u64,
    ) -> Result<(), StatusCode> {
        map(space, first, CHILD_ENTRY, Rights::READ | Rights::EXEC)?;
        map(
            space,
            second,
            CHILD_ENTRY + page,
            Rights::READ | Rights::EXEC,
        )?;
        map(space, constants, CHILD_ENTRY + 2 * page, Rights::READ)?;
        map(space, stack, CHILD_STACK, Rights::READ | Rights::WRITE)
    }
}
