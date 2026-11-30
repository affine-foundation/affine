// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

use super::facility::Facility;
use crate::sync::KernelContext;
use core::arch::asm;

const TRNG: u8 = 114;
const ED25519_VERIFY: u8 = 32;
const PRNO_OPCODE: u32 = 0xb93c_0000;
const KDSA_OPCODE: u32 = 0xb93a_0000;

#[repr(align(8))]
#[derive(Default)]
struct FunctionMask([u8; 16]);

impl FunctionMask {
    fn contains(&self, function: u8) -> bool {
        self.0[usize::from(function / 8)] & (0x80 >> (function % 8)) != 0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Unavailable,
    ConditionCode(u32),
}

/// Fill the buffer using PRNO's conditioned output operand. The caller
/// chooses whether the platform is trusted as an entropy source.
pub fn conditioned_random(context: &mut KernelContext<'_>, output: &mut [u8]) -> Result<(), Error> {
    if !context.cpu().facilities.has(Facility::MsaExt5) {
        return Err(Error::Unavailable);
    }
    let mut mask = FunctionMask::default();
    unsafe {
        asm!(
            ".insn rre,{opcode},%r2,%r4",
            opcode = const PRNO_OPCODE,
            in("r0") 0u64,
            in("r1") mask.0.as_mut_ptr(),
            in("r2") 0u64,
            in("r3") 0u64,
            in("r4") 0u64,
            in("r5") 0u64,
            options(nostack),
        );
    }
    if !mask.contains(TRNG) {
        return Err(Error::Unavailable);
    }
    if output.is_empty() {
        return Ok(());
    }

    let cc: u32;
    unsafe {
        asm!(
            "2: .insn rre,{opcode},%r2,%r4",
            "brc 1,2b",
            "ipm {cc}",
            "srl {cc},28",
            opcode = const PRNO_OPCODE,
            in("r0") u64::from(TRNG),
            inout("r2") 0u64 => _,
            inout("r3") 0u64 => _,
            inout("r4") output.as_mut_ptr() => _,
            inout("r5") output.len() => _,
            cc = lateout(reg) cc,
            options(nostack),
        );
    }
    match cc & 3 {
        0 => Ok(()),
        code => Err(Error::ConditionCode(code)),
    }
}

#[repr(C, align(8))]
struct Ed25519ParameterBlock {
    r: [u8; 32],
    s: [u8; 32],
    key: [u8; 32],
    continuation: [u8; 4000],
}

const _: () = assert!(size_of::<Ed25519ParameterBlock>() == 4096);

/// Return KDSA's verification decision for RFC 8032 inputs. Boot verifier
/// policy belongs to the caller and includes strict point validation.
pub fn verify_ed25519(
    context: &mut KernelContext<'_>,
    public_key: [u8; 32],
    signature: &[u8; 64],
    message: &[u8],
) -> Result<bool, Error> {
    if !context.cpu().facilities.has(Facility::MsaExt9) {
        return Err(Error::Unavailable);
    }
    let mut mask = FunctionMask::default();
    unsafe {
        asm!(
            ".insn rre,{opcode},%r0,%r2",
            opcode = const KDSA_OPCODE,
            in("r0") 0u64,
            in("r1") mask.0.as_mut_ptr(),
            in("r2") 0u64,
            in("r3") 0u64,
            options(nostack),
        );
    }
    if !mask.contains(ED25519_VERIFY) {
        return Err(Error::Unavailable);
    }

    let (r, s) = signature.split_at(32);
    let mut block = Ed25519ParameterBlock {
        r: core::array::from_fn(|index| r[31 - index]),
        s: core::array::from_fn(|index| s[31 - index]),
        key: core::array::from_fn(|index| public_key[31 - index]),
        continuation: [0; 4000],
    };
    let cc: u32;
    // PoP Figure 26-14. The continuation lives in the block and the
    // message registers retain their original values across partial completion.
    unsafe {
        asm!(
            "2: .insn rre,{opcode},%r0,%r2",
            "brc 1,2b",
            "ipm {cc}",
            "srl {cc},28",
            opcode = const KDSA_OPCODE,
            in("r0") u64::from(ED25519_VERIFY),
            in("r1") &mut block,
            in("r2") message.as_ptr(),
            in("r3") message.len(),
            cc = lateout(reg) cc,
            options(nostack),
        );
    }
    Ok(cc & 3 == 0)
}
