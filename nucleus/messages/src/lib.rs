// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

//! Affine message catalog.
//!
//! Generated from `catalog/` at build time. Each message ID is a function that
//! takes the message's typed arguments and returns a [`Record`]. A record is
//! plain data, so any crate can return one from an error without depending on
//! the kernel logger. The logger renders it with `Display`.

#![no_std]

mod abi;

use core::fmt;

/// One piece of a console template.
#[derive(Clone, Copy, Debug)]
pub enum Part {
    Text(&'static str),
    /// Zero-padded uppercase hexadecimal, `width` digits.
    Hex { arg: u8, width: u8 },
    Dec { arg: u8 },
}

/// A catalog definition: its ID and console template.
#[derive(Debug)]
pub struct Message {
    pub id: &'static str,
    pub parts: &'static [Part],
}

/// A message with its argument values, ready to render.
#[derive(Clone, Copy, Debug)]
pub struct Record {
    message: &'static Message,
    args: [u64; MAX_ARGS],
}

/// The generator rejects messages with more arguments than this.
pub const MAX_ARGS: usize = 4;

impl Record {
    #[doc(hidden)]
    pub const fn new(message: &'static Message, args: [u64; MAX_ARGS]) -> Self {
        Self { message, args }
    }

    pub const fn id(&self) -> &'static str {
        self.message.id
    }
}

/// A value that knows which catalog message describes it.
///
/// Implement this on an error type to make it loggable with `log!(error)`.
/// Nested errors delegate to the inner error's `record()`.
pub trait Diagnostic {
    fn record(&self) -> Record;
}

impl Diagnostic for Record {
    fn record(&self) -> Record {
        *self
    }
}

/// Renders the console text without the ID.
impl fmt::Display for Record {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for part in self.message.parts {
            match *part {
                Part::Text(text) => f.write_str(text)?,
                Part::Hex { arg, width } => {
                    write!(f, "{:0width$X}", self.args[arg as usize], width = width as usize)?
                }
                Part::Dec { arg } => write!(f, "{}", self.args[arg as usize])?,
            }
        }
        Ok(())
    }
}

include!(concat!(env!("OUT_DIR"), "/messages.rs"));

#[cfg(test)]
mod tests {
    extern crate std;
    use std::string::ToString;

    #[test]
    fn renders_hex_arguments_zero_padded_to_type_width() {
        let record = super::AFNHLCP035E(0x1, 0xabc);
        assert_eq!(record.id(), "AFNHLCP035E");
        assert_eq!(record.to_string(), "IPL CPU ADDRESS EXPECTED 0001 GOT 0ABC");
    }

    #[test]
    fn renders_decimal_and_argumentless_messages() {
        assert_eq!(super::AFNHLSF034E(18).to_string(), "STFLE REQUIRES 18 DOUBLEWORDS");
        assert_eq!(super::AFNHLIN004E.to_string(), "NULL IPL PROTOCOL");
    }

    #[test]
    fn rendered_text_never_exceeds_the_checked_maximum() {
        let widest = super::AFNHLCP036E(u64::MAX, u32::MAX).to_string();
        assert!(widest.len() <= super::MAX_TEXT_LEN);
    }
}
