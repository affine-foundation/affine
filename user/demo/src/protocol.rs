// SPDX-License-Identifier: Apache-2.0

use affine_abi::{device::CSS_3270_MAX, status::StatusCode};

const SET_BUFFER_ADDRESS: u8 = 0x11;
const START_FIELD: u8 = 0x1D;
const INSERT_CURSOR: u8 = 0x13;
const SET_ATTRIBUTE: u8 = 0x28;
const FOREGROUND: u8 = 0x42;
const HIGHLIGHT: u8 = 0x41;
const NORMAL: u8 = 0xF0;
const REVERSE: u8 = 0xF2;
const DEFAULT_COLOR: u8 = 0x00;
const ROWS: usize = 24;
const COLUMNS: usize = 80;
const PROTECTED: u8 = 0x60;
const UNPROTECTED: u8 = 0x40;
const ADDRESS: [u8; 64] = [
    0x40, 0xC1, 0xC2, 0xC3, 0xC4, 0xC5, 0xC6, 0xC7, 0xC8, 0xC9, 0x4A, 0x4B, 0x4C, 0x4D, 0x4E, 0x4F,
    0x50, 0xD1, 0xD2, 0xD3, 0xD4, 0xD5, 0xD6, 0xD7, 0xD8, 0xD9, 0x5A, 0x5B, 0x5C, 0x5D, 0x5E, 0x5F,
    0x60, 0x61, 0xE2, 0xE3, 0xE4, 0xE5, 0xE6, 0xE7, 0xE8, 0xE9, 0x6A, 0x6B, 0x6C, 0x6D, 0x6E, 0x6F,
    0xF0, 0xF1, 0xF2, 0xF3, 0xF4, 0xF5, 0xF6, 0xF7, 0xF8, 0xF9, 0x7A, 0x7B, 0x7C, 0x7D, 0x7E, 0x7F,
];

pub struct Screen {
    bytes: [u8; CSS_3270_MAX],
    length: usize,
}

impl Screen {
    pub fn new() -> Self {
        let mut bytes = [0; CSS_3270_MAX];
        // WCC restores the keyboard and clears modified-data tags.
        bytes[..3].copy_from_slice(&[0xC3, START_FIELD, PROTECTED]);
        Self { bytes, length: 3 }
    }

    fn append(&mut self, bytes: &[u8]) -> Result<(), StatusCode> {
        let end = self.length + bytes.len();
        self.bytes
            .get_mut(self.length..end)
            .ok_or(StatusCode::BUFFER_TOO_SMALL)?
            .copy_from_slice(bytes);
        self.length = end;
        Ok(())
    }

    fn position(&mut self, row: usize, column: usize) -> Result<(), StatusCode> {
        if row >= ROWS || column >= COLUMNS {
            return Err(StatusCode::INVALID_ARGUMENT);
        }
        let address = row * COLUMNS + column;
        self.append(&[
            SET_BUFFER_ADDRESS,
            ADDRESS[address >> 6],
            ADDRESS[address & 63],
        ])
    }

    pub fn line(
        &mut self,
        row: usize,
        column: usize,
        text: &[u8],
        color: u8,
    ) -> Result<(), StatusCode> {
        self.position(row, column)?;
        self.style(color, NORMAL)?;
        self.text(text)
    }

    pub fn bar(
        &mut self,
        row: usize,
        column: usize,
        width: usize,
        title: &[u8],
        color: u8,
    ) -> Result<(), StatusCode> {
        if title.len() > width || width > COLUMNS.saturating_sub(column) {
            return Err(StatusCode::INVALID_ARGUMENT);
        }
        self.position(row, column)?;
        self.style(color, REVERSE)?;
        self.text(title)?;
        self.append(&[0x40; COLUMNS][..width - title.len()])?;
        self.style(DEFAULT_COLOR, NORMAL)
    }

    pub fn frame(
        &mut self,
        top: usize,
        bottom: usize,
        left: usize,
        width: usize,
        color: u8,
    ) -> Result<(), StatusCode> {
        if width < 2 || width > COLUMNS.saturating_sub(left) || top >= bottom {
            return Err(StatusCode::INVALID_ARGUMENT);
        }
        let mut edge = [b'-'; COLUMNS];
        edge[0] = b'+';
        edge[width - 1] = b'+';
        for row in [top, bottom] {
            self.line(row, left, &edge[..width], color)?;
        }
        for row in top + 1..bottom {
            self.line(row, left, b"|", color)?;
            self.line(row, left + width - 1, b"|", color)?;
        }
        Ok(())
    }

    fn style(&mut self, color: u8, highlight: u8) -> Result<(), StatusCode> {
        self.append(&[
            SET_ATTRIBUTE,
            FOREGROUND,
            color,
            SET_ATTRIBUTE,
            HIGHLIGHT,
            highlight,
        ])
    }

    fn text(&mut self, text: &[u8]) -> Result<(), StatusCode> {
        for &byte in text {
            let encoded = match byte {
                b'A'..=b'I' => 0xC1 + (byte - b'A'),
                b'J'..=b'R' => 0xD1 + (byte - b'J'),
                b'S'..=b'Z' => 0xE2 + (byte - b'S'),
                b'0'..=b'9' => 0xF0 + (byte - b'0'),
                b' ' => 0x40,
                b'.' => 0x4B,
                b'+' => 0x4E,
                b'|' => 0x4F,
                b'-' => 0x60,
                b'/' => 0x61,
                b',' => 0x6B,
                _ => return Err(StatusCode::INVALID_ARGUMENT),
            };
            self.append(&[encoded])?;
        }
        Ok(())
    }

    pub fn number(
        &mut self,
        row: usize,
        column: usize,
        label: &[u8],
        mut value: u64,
    ) -> Result<(), StatusCode> {
        self.line(row, column, label, 0xF7)?;
        let mut digits = [0; 20];
        let mut first = digits.len();
        loop {
            first -= 1;
            digits[first] = 0xF0 + (value % 10) as u8;
            value /= 10;
            if value == 0 {
                return self.append(&digits[first..]);
            }
        }
    }

    pub fn input_field(
        &mut self,
        row: usize,
        column: usize,
        width: usize,
    ) -> Result<(), StatusCode> {
        self.position(row, column)?;
        self.style(DEFAULT_COLOR, NORMAL)?;
        self.append(&[START_FIELD, UNPROTECTED, INSERT_CURSOR])?;
        self.position(row, column + width + 1)?;
        self.append(&[START_FIELD, PROTECTED])
    }

    pub fn bytes(&self) -> &[u8] {
        &self.bytes[..self.length]
    }
}
