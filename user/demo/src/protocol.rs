// SPDX-License-Identifier: Apache-2.0

use affine_abi::{device::CSS_3270_MAX, status::StatusCode};
use core::fmt::{self, Write};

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

#[repr(u8)]
#[derive(Clone, Copy)]
pub enum Color {
    Blue = 0xF1,
    Red = 0xF2,
    Green = 0xF4,
    Cyan = 0xF5,
    Yellow = 0xF6,
    White = 0xF7,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Position {
    pub row: usize,
    pub column: usize,
}

impl Position {
    pub const fn new(row: usize, column: usize) -> Self {
        Self { row, column }
    }

    pub fn decode([high, low]: [u8; 2]) -> Option<Self> {
        let address = if high & 0xC0 == 0 {
            (usize::from(high) << 8) | usize::from(low)
        } else {
            (ADDRESS.iter().position(|entry| *entry == high)? << 6)
                | ADDRESS.iter().position(|entry| *entry == low)?
        };
        (address < ROWS * COLUMNS).then(|| Self::new(address / COLUMNS, address % COLUMNS))
    }
}

struct Line {
    bytes: [u8; COLUMNS],
    length: usize,
}

impl Write for Line {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        let end = self.length + text.len();
        self.bytes
            .get_mut(self.length..end)
            .ok_or(fmt::Error)?
            .copy_from_slice(text.as_bytes());
        self.length = end;
        Ok(())
    }
}

pub fn decode_field<'a>(ebcdic: &[u8], output: &'a mut [u8]) -> Option<&'a [u8]> {
    if ebcdic.len() > output.len() {
        return None;
    }
    let mut length = 0;
    for &byte in ebcdic {
        let ascii = decode_character(byte)?;
        if ascii == b' ' && (length == 0 || output[length - 1] == b' ') {
            continue;
        }
        output[length] = ascii;
        length += 1;
    }
    Some(output[..length].trim_ascii_end())
}

pub fn decode_character(byte: u8) -> Option<u8> {
    Some(match byte {
        0xC1..=0xC9 => b'A' + (byte - 0xC1),
        0xD1..=0xD9 => b'J' + (byte - 0xD1),
        0xE2..=0xE9 => b'S' + (byte - 0xE2),
        0x81..=0x89 => b'A' + (byte - 0x81),
        0x91..=0x99 => b'J' + (byte - 0x91),
        0xA2..=0xA9 => b'S' + (byte - 0xA2),
        0xF0..=0xF9 => b'0' + (byte - 0xF0),
        0 | 0x40 => b' ',
        _ => return None,
    })
}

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
        color: Color,
    ) -> Result<(), StatusCode> {
        if text.len() > COLUMNS.saturating_sub(column) {
            return Err(StatusCode::INVALID_ARGUMENT);
        }
        self.position(row, column)?;
        self.style(color as u8, NORMAL)?;
        self.text(text)
    }

    pub fn format(
        &mut self,
        row: usize,
        column: usize,
        color: Color,
        args: fmt::Arguments<'_>,
    ) -> Result<(), StatusCode> {
        let mut line = Line {
            bytes: [0; COLUMNS],
            length: 0,
        };
        line.write_fmt(args)
            .map_err(|_| StatusCode::BUFFER_TOO_SMALL)?;
        self.line(row, column, &line.bytes[..line.length], color)
    }

    pub fn band(
        &mut self,
        row: usize,
        column: usize,
        width: usize,
        text: &[u8],
        color: Color,
    ) -> Result<(), StatusCode> {
        if text.len() > width || width > COLUMNS.saturating_sub(column) {
            return Err(StatusCode::INVALID_ARGUMENT);
        }
        self.line(row, column, text, color)?;
        self.append(&[0x40; COLUMNS][..width - text.len()])
    }

    pub fn bar(
        &mut self,
        row: usize,
        column: usize,
        width: usize,
        title: &[u8],
        color: Color,
    ) -> Result<(), StatusCode> {
        if title.len() > width || width > COLUMNS.saturating_sub(column) {
            return Err(StatusCode::INVALID_ARGUMENT);
        }
        self.position(row, column)?;
        self.style(color as u8, REVERSE)?;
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
        color: Color,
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
            let byte = byte.to_ascii_uppercase();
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
                b':' => 0x7A,
                b'>' => 0x6E,
                b'<' => 0x4C,
                b'=' => 0x7E,
                b'(' => 0x4D,
                b')' => 0x5D,
                b'%' => 0x6C,
                b'?' => 0x6F,
                b'_' => 0x6D,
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
        label: &str,
        value: u64,
    ) -> Result<(), StatusCode> {
        self.format(row, column, Color::White, format_args!("{label}{value}"))
    }

    pub fn input_field(&mut self, position: Position, width: usize) -> Result<(), StatusCode> {
        let Position { row, column } = position;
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
