// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

use crate::object::{Handle, ObjectType};

pub const MANIFEST_BYTES: usize = 4096;
pub const HEADER_BYTES: usize = 32;
pub const GRANT_BYTES: usize = 16;
pub const MAX_GRANTS: usize = (MANIFEST_BYTES - HEADER_BYTES) / GRANT_BYTES;
const VERSION: u64 = 1;

/// Root image envelope followed by one detached Ed25519 signature and the
/// exact ELF bytes the signature covers.
pub const SIGNED_ROOT_MAGIC: &[u8; 8] = b"AFNROOT1";
pub const ROOT_SIGNATURE_BYTES: usize = 64;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Header {
    pub cpu: u16,
    pub grant_count: u16,
    pub first_vacant: u32,
    pub vacant_count: u32,
}

impl Header {
    pub fn encode(self) -> [u8; HEADER_BYTES] {
        let mut bytes = [0; HEADER_BYTES];
        bytes[0..8].copy_from_slice(&VERSION.to_be_bytes());
        bytes[8..16].copy_from_slice(&u64::from(self.cpu).to_be_bytes());
        bytes[16..24].copy_from_slice(&u64::from(self.grant_count).to_be_bytes());
        bytes[24..28].copy_from_slice(&self.first_vacant.to_be_bytes());
        bytes[28..32].copy_from_slice(&self.vacant_count.to_be_bytes());
        bytes
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Grant {
    kind: u64,
    pub handle: Handle,
}

impl Grant {
    pub const fn new(kind: ObjectType, handle: Handle) -> Self {
        Self {
            kind: kind as u64,
            handle,
        }
    }

    pub const fn kind(self) -> Option<ObjectType> {
        ObjectType::from_raw(self.kind)
    }

    pub fn encode(self) -> [u8; GRANT_BYTES] {
        let mut bytes = [0; GRANT_BYTES];
        bytes[..8].copy_from_slice(&self.kind.to_be_bytes());
        bytes[8..].copy_from_slice(&self.handle.raw().to_be_bytes());
        bytes
    }
}

pub struct Manifest<'a> {
    pub header: Header,
    entries: &'a [[u8; GRANT_BYTES]],
}

impl<'a> Manifest<'a> {
    pub fn parse(bytes: &'a [u8; MANIFEST_BYTES]) -> Option<Self> {
        let (header, entries) = bytes.split_first_chunk::<HEADER_BYTES>()?;
        if read_u64(header, 0) != VERSION {
            return None;
        }
        let header = Header {
            cpu: u16::try_from(read_u64(header, 8)).ok()?,
            grant_count: u16::try_from(read_u64(header, 16)).ok()?,
            first_vacant: u32::from_be_bytes(header[24..28].try_into().ok()?),
            vacant_count: u32::from_be_bytes(header[28..32].try_into().ok()?),
        };
        header.first_vacant.checked_add(header.vacant_count)?;
        let (entries, _) = entries.as_chunks::<GRANT_BYTES>();
        let entries = entries.get(..usize::from(header.grant_count))?;
        Some(Self { header, entries })
    }

    pub fn grants(&self) -> impl ExactSizeIterator<Item = Grant> + '_ {
        self.entries.iter().map(|entry| Grant {
            kind: read_u64(entry, 0),
            handle: Handle::from_raw(read_u64(entry, 8)),
        })
    }
}

fn read_u64(bytes: &[u8], start: usize) -> u64 {
    u64::from_be_bytes(core::array::from_fn(|index| bytes[start + index]))
}
