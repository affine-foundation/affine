// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

use crate::{
    hal::zarch::cpu::cpacf::{self, Error},
    sync::KernelContext,
    sys::logging::log,
};
use ed25519_dalek::{Signature, VerifyingKey};

// RFC 8032 section 7.1, TEST 2.
const KEY: [u8; 32] = [
    0x3d, 0x40, 0x17, 0xc3, 0xe8, 0x43, 0x89, 0x5a, 0x92, 0xb7, 0x0a, 0xa7, 0x4d, 0x1b, 0x7e, 0xbc,
    0x9c, 0x98, 0x2c, 0xcf, 0x2e, 0xc4, 0x96, 0x8c, 0xc0, 0xcd, 0x55, 0xf1, 0x2a, 0xf4, 0x66, 0x0c,
];
const SIGNATURE: [u8; 64] = [
    0x92, 0xa0, 0x09, 0xa9, 0xf0, 0xd4, 0xca, 0xb8, 0x72, 0x0e, 0x82, 0x0b, 0x5f, 0x64, 0x25, 0x40,
    0xa2, 0xb2, 0x7b, 0x54, 0x16, 0x50, 0x3f, 0x8f, 0xb3, 0x76, 0x22, 0x23, 0xeb, 0xdb, 0x69, 0xda,
    0x08, 0x5a, 0xc1, 0xe4, 0x3e, 0x15, 0x99, 0x6e, 0x45, 0x8f, 0x36, 0x13, 0xd0, 0xf1, 0x1d, 0x8c,
    0x38, 0x7b, 0x2e, 0xae, 0xb4, 0x30, 0x2a, 0xee, 0xb0, 0x0d, 0x29, 0x16, 0x12, 0xbb, 0x0c, 0x00,
];

pub(super) fn run(context: &mut KernelContext<'_>) {
    // The guards check the length and register-pair contract. Two samples
    // suffice to catch a missing write. They establish no entropy estimate.
    let mut seed = [0xa5; 66];
    let mut reseed = [0xa5; 34];
    match cpacf::conditioned_random(context, &mut seed[1..65]) {
        Ok(()) => {
            cpacf::conditioned_random(context, &mut reseed[1..33]).unwrap();
            assert_eq!([seed[0], seed[65], reseed[0], reseed[33]], [0xa5; 4]);
            assert_ne!(seed[1..65], [0xa5; 64]);
            assert_ne!(reseed[1..33], [0xa5; 32]);
            assert_ne!(seed[1..33], reseed[1..33]);
            log!(AFNSYTS005I);
        }
        Err(Error::Unavailable) => log!(AFNSYTS006I),
        Err(error) => panic!("PRNO FAILED: {error:?}"),
    }

    let mut noncanonical_s = SIGNATURE;
    noncanonical_s[63] = 0xff;
    let mut weak_key = [0; 32];
    weak_key[0] = 1;
    let mut weak_signature = [0; 64];
    weak_signature[0] = 1;
    let cases = [
        (KEY, SIGNATURE, 0x72, true),
        (KEY, SIGNATURE, 0x73, false),
        (KEY, noncanonical_s, 0x72, false),
        (weak_key, weak_signature, 0x72, false),
    ];
    let mut hardware_available = None;
    for (key, signature, message, expected) in cases {
        let message = [message];
        let software = VerifyingKey::from_bytes(&key)
            .and_then(|key| key.verify_strict(&message, &Signature::from_bytes(&signature)));
        assert_eq!(software.is_ok(), expected);
        let hardware = cpacf::verify_ed25519(context, key, &signature, &message);
        let available = match hardware {
            Ok(verified) => {
                assert_eq!(verified, expected);
                true
            }
            Err(Error::Unavailable) => false,
            Err(error) => panic!("KDSA FAILED: {error:?}"),
        };
        assert_eq!(*hardware_available.get_or_insert(available), available);
    }
    if hardware_available == Some(true) {
        log!(AFNSYTS007I);
    } else {
        log!(AFNSYTS008I);
    }
}
