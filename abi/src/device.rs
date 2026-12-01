// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

/// Information captured by STORE SUBCHANNEL when an I/O Device was discovered.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CssDeviceInfo {
    pub set: u8,
    pub subchannel: u16,
    pub device_number: u16,
    pub installed_paths: u8,
    pub available_paths: u8,
    pub operational_paths: u8,
}

impl CssDeviceInfo {
    pub const fn words(self) -> [u64; 3] {
        [
            ((self.set as u64) << 16) | self.subchannel as u64,
            self.device_number as u64,
            ((self.installed_paths as u64) << 16)
                | ((self.available_paths as u64) << 8)
                | self.operational_paths as u64,
        ]
    }

    pub const fn from_words([id, device, paths]: [u64; 3]) -> Option<Self> {
        if id >> 18 != 0 || device >> 16 != 0 || paths >> 24 != 0 {
            return None;
        }
        Some(Self {
            set: (id >> 16) as u8,
            subchannel: id as u16,
            device_number: device as u16,
            installed_paths: (paths >> 16) as u8,
            available_paths: (paths >> 8) as u8,
            operational_paths: paths as u8,
        })
    }
}

/// Read the SENSE ID response from a CSS device.
pub const CSS_SENSE_ID: u64 = 1;
/// Write one EBCDIC record to an identified 1052 or 3215 console.
pub const CSS_CONSOLE_WRITE: u64 = 2;
pub const CONSOLE_WRITE_MAX: usize = 256;

/// A bound Port uses this bit to indicate that TRANSFER_QUERY can be read.
pub const DEVICE_COMPLETE: u64 = 1;
/// Unsolicited status is available through DEVICE_EVENTS.
pub const DEVICE_ATTENTION: u64 = 2;

/// Read one 3390 ECKD data record into a device-write DMA binding.
pub const CSS_ECKD_READ: u64 = 3;
/// Read consecutive equal-sized records on one 3390 track.
pub const CSS_ECKD_READ_RECORDS: u64 = 4;
/// A 3270 Erase/Write. The buffer starts with the Write Control Character.
pub const CSS_3270_ERASE_WRITE: u64 = 5;
/// A 3270 Read Modified. Supply the maximum count and query into a user buffer.
pub const CSS_3270_READ_MODIFIED: u64 = 6;
pub const CSS_3270_MAX: usize = 3072;

/// Unit status observed without a solicited command.
pub const CSS_STATUS_ATTENTION: u64 = 0x80;
pub const CSS_STATUS_DEVICE_END: u64 = 0x04;
pub const DMA_FROM_DEVICE: u64 = 1;
pub const CSS_DMA_MAX: u64 = u16::MAX as u64;
pub const CSS_ECKD_MAX_RECORDS: u8 = 16;

/// A half-open range of conventional 3390 tracks, numbered cylinder * 15 + head.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct EckdExtent {
    first: u32,
    end: u32,
}

impl EckdExtent {
    pub const fn new(first: u32, tracks: u32) -> Option<Self> {
        if let Some(end) = first.checked_add(tracks)
            && tracks != 0
            && end <= 32768 * 15
        {
            Some(Self { first, end })
        } else {
            None
        }
    }

    pub const fn first(self) -> u32 {
        self.first
    }

    pub const fn tracks(self) -> u32 {
        self.end - self.first
    }

    pub const fn contains(self, other: Self) -> bool {
        self.first <= other.first && other.end <= self.end
    }

    pub const fn contains_track(self, cylinder: u16, head: u8) -> bool {
        let track = cylinder as u32 * 15 + head as u32;
        head < 15 && self.first <= track && track < self.end
    }
}

/// A single-record 3390 read. The cylinder is restricted to the
/// conventional address format and the head is in 0..15.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct EckdRead {
    pub binding: u64,
    pub offset: u64,
    pub cylinder: u16,
    pub head: u8,
    pub record: u8,
    pub count: u16,
}

impl EckdRead {
    pub const BYTES: usize = 24;

    pub fn encode(self) -> [u8; Self::BYTES] {
        let mut bytes = [0; Self::BYTES];
        bytes[..8].copy_from_slice(&self.binding.to_be_bytes());
        bytes[8..16].copy_from_slice(&self.offset.to_be_bytes());
        bytes[16..18].copy_from_slice(&self.cylinder.to_be_bytes());
        bytes[18] = self.head;
        bytes[19] = self.record;
        bytes[20..22].copy_from_slice(&self.count.to_be_bytes());
        bytes
    }

    pub fn decode(bytes: [u8; Self::BYTES]) -> Option<Self> {
        let read = Self {
            binding: u64::from_be_bytes(bytes[..8].try_into().unwrap()),
            offset: u64::from_be_bytes(bytes[8..16].try_into().unwrap()),
            cylinder: u16::from_be_bytes([bytes[16], bytes[17]]),
            head: bytes[18],
            record: bytes[19],
            count: u16::from_be_bytes([bytes[20], bytes[21]]),
        };
        (read.cylinder < 0x8000
            && read.head < 15
            && read.record != 0
            && read.count != 0
            && bytes[22..] == [0; 2])
            .then_some(read)
    }
}

/// Operation 4 uses the single-record layout with a record count in byte 22.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct EckdReadRecords {
    pub read: EckdRead,
    pub records: u8,
}

impl EckdReadRecords {
    pub fn encode(self) -> [u8; EckdRead::BYTES] {
        let mut bytes = self.read.encode();
        bytes[22] = self.records;
        bytes
    }

    pub fn decode(mut bytes: [u8; EckdRead::BYTES]) -> Option<Self> {
        let records = core::mem::replace(&mut bytes[22], 0);
        let request = Self {
            read: EckdRead::decode(bytes)?,
            records,
        };
        request.total_bytes().map(|_| request)
    }

    pub fn total_bytes(self) -> Option<u16> {
        Self::checked_total(self.read.record, self.read.count, self.records)
    }

    pub fn checked_total(record: u8, count: u16, records: u8) -> Option<u16> {
        if record == 0 || count == 0 || !(1..=CSS_ECKD_MAX_RECORDS).contains(&records) {
            return None;
        }
        record.checked_add(records - 1)?;
        count.checked_mul(u16::from(records))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extents_can_only_attenuate_and_include_the_last_conventional_track() {
        let parent = EckdExtent::new(14, 3).unwrap();
        assert!(parent.contains(EckdExtent::new(15, 1).unwrap()));
        assert!(!parent.contains(EckdExtent::new(13, 3).unwrap()));
        assert!(parent.contains_track(1, 1));
        assert!(!parent.contains_track(1, 2));
        assert!(!parent.contains_track(0, 15));
        assert!(
            EckdExtent::new(32768 * 15 - 1, 1)
                .unwrap()
                .contains_track(32767, 14)
        );
        assert!(EckdExtent::new(32768 * 15 - 1, 2).is_none());
        assert!(EckdExtent::new(0, 0).is_none());
    }

    #[test]
    fn batches_preserve_single_record_layout_and_bound_count_and_length() {
        let batch = EckdReadRecords {
            read: EckdRead {
                binding: 2,
                offset: 5,
                cylinder: 0,
                head: 0,
                record: 4,
                count: 4096,
            },
            records: 2,
        };
        let encoded = batch.encode();
        assert_eq!(EckdReadRecords::decode(encoded), Some(batch));
        assert!(EckdRead::decode(encoded).is_none());
        assert_eq!(batch.total_bytes(), Some(8192));
        let mut invalid = encoded;
        invalid[23] = 1;
        assert!(EckdReadRecords::decode(invalid).is_none());
        assert!(EckdReadRecords::checked_total(255, 16, 2).is_none());
        assert!(EckdReadRecords::checked_total(1, 4096, 16).is_none());
        assert!(EckdReadRecords::checked_total(1, 16, 17).is_none());
    }
}
