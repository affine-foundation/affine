// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

use super::TransferState;
use affine_abi::status::StatusCode;
use core::num::NonZeroU64;

pub(crate) fn check_transfer_owner() {
    let driver = NonZeroU64::new(1).unwrap();
    let peer = NonZeroU64::new(2).unwrap();
    let mut transfer = TransferState::default();
    transfer.set_owner(driver, true);
    let ticket = 9;
    let unknown = Err::<(), _>(StatusCode::UNKNOWN_OUTCOME);
    let mut result = Some(unknown);
    assert!(transfer.complete(ticket, &mut result).is_none());
    assert!(result.is_none());
    // A backend can forget the identified class when the transfer times out.
    assert_eq!(
        transfer.check_owner(peer, false),
        Err(StatusCode::INVALID_HANDLE)
    );
    assert!(transfer.check_owner(driver, false).is_ok());
    assert!(transfer.abandon(peer).is_none());
    assert_eq!(transfer.abandon(driver), Some((ticket, unknown)));
    assert_eq!(
        transfer.check_owner(driver, false),
        Err(StatusCode::INVALID_HANDLE)
    );

    transfer.set_owner(driver, false);
    assert!(transfer.check_owner(peer, false).is_ok());
    assert_eq!(
        transfer.check_owner(peer, true),
        Err(StatusCode::INVALID_HANDLE)
    );
}
