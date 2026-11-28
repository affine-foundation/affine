// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

//! Big-endian wire records for message-based Port operations.

use crate::object::{Handle, Rights};

pub const MESSAGE_HEADER_BYTES: usize = 32;
pub const MESSAGE_TRANSFER_BYTES: usize = 32;
pub const MESSAGE_WORDS_MAX: usize = 64;
pub const MESSAGE_TRANSFERS_MAX: usize = 4;
pub const MESSAGE_RECORD_MAX_BYTES: usize =
    MESSAGE_HEADER_BYTES + MESSAGE_WORDS_MAX * 8 + MESSAGE_TRANSFERS_MAX * MESSAGE_TRANSFER_BYTES;

#[repr(u32)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TransferMode {
    Copy = 0,
    Lend = 1,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct MessageHeader {
    /// Application-defined message label.
    pub label: u64,
    /// Number of following big-endian 64-bit words.
    pub word_count: u32,
    /// Number of following capability-transfer records.
    pub transfer_count: u32,
    /// Kernel-stamped Port badge. Must be zero in a send record.
    pub badge: u64,
    /// Reserved for future versions and required to be zero.
    pub reserved: u64,
}

impl MessageHeader {
    pub fn decode(bytes: &[u8]) -> Option<Self> {
        let bytes: &[u8; MESSAGE_HEADER_BYTES] =
            bytes.get(..MESSAGE_HEADER_BYTES)?.try_into().ok()?;
        let header = Self {
            label: u64::from_be_bytes(bytes[0..8].try_into().ok()?),
            word_count: u32::from_be_bytes(bytes[8..12].try_into().ok()?),
            transfer_count: u32::from_be_bytes(bytes[12..16].try_into().ok()?),
            badge: u64::from_be_bytes(bytes[16..24].try_into().ok()?),
            reserved: u64::from_be_bytes(bytes[24..32].try_into().ok()?),
        };
        (header.reserved == 0
            && usize::try_from(header.word_count).ok()? <= MESSAGE_WORDS_MAX
            && usize::try_from(header.transfer_count).ok()? <= MESSAGE_TRANSFERS_MAX)
            .then_some(header)
    }

    pub fn encode(self, bytes: &mut [u8]) -> Option<()> {
        self.encoded_len()?;
        let bytes: &mut [u8; MESSAGE_HEADER_BYTES] =
            bytes.get_mut(..MESSAGE_HEADER_BYTES)?.try_into().ok()?;
        bytes[0..8].copy_from_slice(&self.label.to_be_bytes());
        bytes[8..12].copy_from_slice(&self.word_count.to_be_bytes());
        bytes[12..16].copy_from_slice(&self.transfer_count.to_be_bytes());
        bytes[16..24].copy_from_slice(&self.badge.to_be_bytes());
        bytes[24..32].copy_from_slice(&self.reserved.to_be_bytes());
        Some(())
    }

    pub const fn is_valid_send(self) -> bool {
        self.badge == 0 && self.reserved == 0
    }

    pub fn encoded_len(self) -> Option<usize> {
        let words = usize::try_from(self.word_count).ok()?;
        let transfers = usize::try_from(self.transfer_count).ok()?;
        if words > MESSAGE_WORDS_MAX || transfers > MESSAGE_TRANSFERS_MAX || self.reserved != 0 {
            return None;
        }
        MESSAGE_HEADER_BYTES
            .checked_add(words.checked_mul(8)?)?
            .checked_add(transfers.checked_mul(MESSAGE_TRANSFER_BYTES)?)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CapabilityTransfer {
    /// Source capability on send. On receive this holds a COPY handle or the
    /// slot and access-list token returned for LEND.
    pub handle: Handle,
    /// Requested rights, which the kernel must verify against the source.
    pub rights: Rights,
    /// COPY duplicates authority. LEND is valid only on a call.
    pub mode: TransferMode,
    /// Region byte offset for LEND and zero for COPY.
    pub region_offset: u64,
    /// Region byte length for LEND and zero for COPY.
    pub region_length: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct LentWindow {
    pub slot: u32,
    pub alet: u32,
}

impl LentWindow {
    pub const fn raw(self) -> u64 {
        ((self.alet as u64) << 32) | self.slot as u64
    }

    /// Decode a LEND transfer from a successfully received record.
    pub fn from_received(transfer: CapabilityTransfer) -> Option<Self> {
        (transfer.mode == TransferMode::Lend && transfer.handle.generation() != 0).then_some(Self {
            slot: transfer.handle.index(),
            alet: transfer.handle.generation(),
        })
    }
}

impl CapabilityTransfer {
    pub fn decode(bytes: &[u8]) -> Option<Self> {
        let bytes: &[u8; MESSAGE_TRANSFER_BYTES] =
            bytes.get(..MESSAGE_TRANSFER_BYTES)?.try_into().ok()?;
        let rights = Rights::from_bits(u32::from_be_bytes(bytes[8..12].try_into().ok()?))?;
        let mode = match u32::from_be_bytes(bytes[12..16].try_into().ok()?) {
            0 => TransferMode::Copy,
            1 => TransferMode::Lend,
            _ => return None,
        };
        let transfer = Self {
            handle: Handle::from_raw(u64::from_be_bytes(bytes[0..8].try_into().ok()?)),
            rights,
            mode,
            region_offset: u64::from_be_bytes(bytes[16..24].try_into().ok()?),
            region_length: u64::from_be_bytes(bytes[24..32].try_into().ok()?),
        };
        transfer.validate().then_some(transfer)
    }

    pub fn encode(self, bytes: &mut [u8]) -> Option<()> {
        if !self.validate() {
            return None;
        }
        let bytes: &mut [u8; MESSAGE_TRANSFER_BYTES] =
            bytes.get_mut(..MESSAGE_TRANSFER_BYTES)?.try_into().ok()?;
        bytes[0..8].copy_from_slice(&self.handle.raw().to_be_bytes());
        bytes[8..12].copy_from_slice(&self.rights.bits().to_be_bytes());
        bytes[12..16].copy_from_slice(&(self.mode as u32).to_be_bytes());
        bytes[16..24].copy_from_slice(&self.region_offset.to_be_bytes());
        bytes[24..32].copy_from_slice(&self.region_length.to_be_bytes());
        Some(())
    }

    pub fn validate(self) -> bool {
        self.handle.generation() != 0
            && match self.mode {
                TransferMode::Copy => self.region_offset == 0 && self.region_length == 0,
                TransferMode::Lend => {
                    self.region_length != 0
                        && self.region_offset.checked_add(self.region_length).is_some()
                }
            }
    }
}

#[derive(Clone, Copy)]
pub struct MessageView<'a> {
    bytes: &'a [u8],
    header: MessageHeader,
}

impl<'a> MessageView<'a> {
    pub fn decode(bytes: &'a [u8]) -> Option<Self> {
        let header = MessageHeader::decode(bytes)?;
        if bytes.len() != header.encoded_len()? {
            return None;
        }
        let view = Self { bytes, header };
        for transfer in view.transfers() {
            transfer?;
        }
        Some(view)
    }

    pub fn decode_send(bytes: &'a [u8]) -> Option<Self> {
        let message = Self::decode(bytes)?;
        if !message.header.is_valid_send() {
            return None;
        }
        Some(message)
    }

    pub const fn header(self) -> MessageHeader {
        self.header
    }

    pub const fn encoded_len(self) -> usize {
        self.bytes.len()
    }

    pub fn words(self) -> Words<'a> {
        Words {
            bytes: &self.bytes[MESSAGE_HEADER_BYTES..][..self.header.word_count as usize * 8],
            index: 0,
        }
    }

    pub fn transfers(self) -> Transfers<'a> {
        let first = MESSAGE_HEADER_BYTES + self.header.word_count as usize * 8;
        Transfers {
            bytes: &self.bytes[first..],
            index: 0,
            count: self.header.transfer_count as usize,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct MessageRecord {
    bytes: [u8; MESSAGE_RECORD_MAX_BYTES],
    length: u16,
}

impl MessageRecord {
    pub fn from_send_bytes(bytes: &[u8]) -> Option<Self> {
        MessageView::decode_send(bytes)?;
        let length = u16::try_from(bytes.len()).ok()?;
        let mut record = Self {
            bytes: [0; MESSAGE_RECORD_MAX_BYTES],
            length,
        };
        record.bytes[..bytes.len()].copy_from_slice(bytes);
        Some(record)
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes[..usize::from(self.length)]
    }

    pub fn set_received(
        &mut self,
        badge: u64,
        handles: [u64; MESSAGE_TRANSFERS_MAX],
    ) -> Option<()> {
        let header = self.view()?.header();
        let count = usize::try_from(header.transfer_count).ok()?;
        self.bytes[16..24].copy_from_slice(&badge.to_be_bytes());
        let first = MESSAGE_HEADER_BYTES + header.word_count as usize * 8;
        for (position, handle) in handles.into_iter().take(count).enumerate() {
            let start = first + position * MESSAGE_TRANSFER_BYTES;
            self.bytes[start..start + 8].copy_from_slice(&handle.to_be_bytes());
        }
        Some(())
    }

    pub fn view(&self) -> Option<MessageView<'_>> {
        MessageView::decode(self.as_bytes())
    }
}

pub struct Words<'a> {
    bytes: &'a [u8],
    index: usize,
}

impl Iterator for Words<'_> {
    type Item = u64;

    fn next(&mut self) -> Option<Self::Item> {
        let start = self.index.checked_mul(8)?;
        let word = u64::from_be_bytes(self.bytes.get(start..start + 8)?.try_into().ok()?);
        self.index += 1;
        Some(word)
    }
}

pub struct Transfers<'a> {
    bytes: &'a [u8],
    index: usize,
    count: usize,
}

impl Iterator for Transfers<'_> {
    type Item = Option<CapabilityTransfer>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.index == self.count {
            return None;
        }
        let start = self.index.checked_mul(MESSAGE_TRANSFER_BYTES)?;
        self.index += 1;
        Some(CapabilityTransfer::decode(
            self.bytes.get(start..start + MESSAGE_TRANSFER_BYTES)?,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_big_endian_words_and_copy_capabilities() {
        let mut bytes = [0; MESSAGE_HEADER_BYTES + 8 + MESSAGE_TRANSFER_BYTES];
        MessageHeader {
            label: 0x0102_0304_0506_0708,
            word_count: 1,
            transfer_count: 1,
            badge: 0,
            reserved: 0,
        }
        .encode(&mut bytes)
        .unwrap();
        bytes[32..40].copy_from_slice(&0x1112_1314_1516_1718_u64.to_be_bytes());
        CapabilityTransfer {
            handle: Handle::new(7, 9),
            rights: Rights::READ | Rights::QUERY,
            mode: TransferMode::Copy,
            region_offset: 0,
            region_length: 0,
        }
        .encode(&mut bytes[40..])
        .unwrap();

        let message = MessageView::decode(&bytes).unwrap();
        assert_eq!(message.header().label, 0x0102_0304_0506_0708);
        let mut words = message.words();
        assert_eq!(words.next(), Some(0x1112_1314_1516_1718));
        assert_eq!(words.next(), None);
        assert_eq!(
            message.transfers().next().unwrap().unwrap().handle,
            Handle::new(7, 9)
        );
    }

    #[test]
    fn rejects_bad_counts_lengths_modes_and_regions() {
        let mut bytes = [0; MESSAGE_HEADER_BYTES];
        let mut header = MessageHeader {
            label: 0,
            word_count: (MESSAGE_WORDS_MAX + 1) as u32,
            transfer_count: 0,
            badge: 0,
            reserved: 0,
        };
        bytes[8..12].copy_from_slice(&header.word_count.to_be_bytes());
        assert!(MessageView::decode(&bytes).is_none());

        header.word_count = 0;
        header.transfer_count = 0;
        header.encode(&mut bytes).unwrap();
        assert!(MessageView::decode(&bytes[..MESSAGE_HEADER_BYTES - 1]).is_none());
        let mut trailing = [0; MESSAGE_HEADER_BYTES + 1];
        trailing[..MESSAGE_HEADER_BYTES].copy_from_slice(&bytes);
        assert!(MessageView::decode(&trailing).is_none());

        let mut transfer_bytes = [0; MESSAGE_TRANSFER_BYTES];
        let mut transfer = CapabilityTransfer {
            handle: Handle::new(1, 1),
            rights: Rights::READ,
            mode: TransferMode::Copy,
            region_offset: 0,
            region_length: 0,
        };
        transfer.region_length = 1;
        assert!(transfer.encode(&mut transfer_bytes).is_none());
        transfer.mode = TransferMode::Lend;
        transfer.region_offset = u64::MAX;
        assert!(transfer.encode(&mut transfer_bytes).is_none());
        transfer.region_offset = 0;
        transfer.region_length = 4096;
        transfer.encode(&mut transfer_bytes).unwrap();
        assert_eq!(CapabilityTransfer::decode(&transfer_bytes), Some(transfer));
        transfer_bytes[12..16].copy_from_slice(&7_u32.to_be_bytes());
        assert!(CapabilityTransfer::decode(&transfer_bytes).is_none());
    }

    #[test]
    fn send_headers_cannot_supply_a_badge_or_reserved_data() {
        let mut bytes = [0; MESSAGE_HEADER_BYTES];
        let mut header = MessageHeader {
            label: 1,
            word_count: 0,
            transfer_count: 0,
            badge: 4,
            reserved: 0,
        };
        header.encode(&mut bytes).unwrap();
        assert!(!header.is_valid_send());
        assert!(MessageView::decode_send(&bytes).is_none());
        header.badge = 0;
        header.reserved = 1;
        bytes[16..24].copy_from_slice(&header.badge.to_be_bytes());
        bytes[24..32].copy_from_slice(&header.reserved.to_be_bytes());
        assert!(MessageHeader::decode(&bytes).is_none());
    }
}
