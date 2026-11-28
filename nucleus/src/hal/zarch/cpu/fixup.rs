// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

//! Recovery sites for program interruptions in supervisor state.

use super::psw::ZPsw;
use core::{mem::size_of, ptr};

pub const OPERATION_EXCEPTION: u16 = 0x0001;
pub const SPECIFICATION_EXCEPTION: u16 = 0x0006;

#[repr(C)]
struct Entry {
    saved_address: u64,
    resume_address: u64,
    code: u16,
    _reserved: [u8; 6],
}

const _: () = assert!(size_of::<Entry>() == 24);

unsafe extern "C" {
    #[link_name = "ld!__ex_table_start"]
    static TABLE_START: u8;
    #[link_name = "ld!__ex_table_end"]
    static TABLE_END: u8;
}

/// Register the address recorded in the old PSW and the address to resume at.
/// Each site supplies the old PSW address for its exception as defined by PoP.
macro_rules! entry {
    ($saved:literal, $resume:literal, $code:literal) => {
        concat!(
            ".pushsection .ex_table,\"a\"\n",
            ".balign 8\n",
            ".quad ",
            $saved,
            ",",
            $resume,
            "\n",
            ".short ",
            $code,
            "\n",
            ".zero 6\n",
            ".popsection"
        )
    };
}

pub(crate) use entry;

pub(super) fn apply(psw: &mut ZPsw, code: u16) -> bool {
    if psw.mask.problem_state() || !psw.mask.dat_mode() {
        return false;
    }
    let mut address = ptr::addr_of!(TABLE_START).addr();
    let end = ptr::addr_of!(TABLE_END).addr();
    while address < end {
        // The linker aligns this read-only section and checks its entry size.
        let entry = unsafe { &*(address as *const Entry) };
        if entry.saved_address == psw.address && entry.code == code {
            psw.address = entry.resume_address;
            return true;
        }
        address += size_of::<Entry>();
    }
    false
}
