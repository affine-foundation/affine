// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

use super::CHILD_ENTRY;
use affine_abi::status::StatusCode;
use elf::{ElfBytes, abi, endian::BigEndian, file::Class};

const IMAGE: &[u8] = include_bytes!(env!(
    "AFFINE_CHILD_IMAGE",
    "Build with cargo xtask build --only init"
));

pub struct Child {
    pub text: &'static [u8],
    pub constants: &'static [u8],
}

impl Child {
    /// Validate the executable and read-only segments produced by child.ld.
    pub fn parse(page: u64) -> Result<Self, StatusCode> {
        let invalid = StatusCode::INVALID_ARGUMENT;
        let elf = ElfBytes::<BigEndian>::minimal_parse(IMAGE).map_err(|_| invalid)?;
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
}
