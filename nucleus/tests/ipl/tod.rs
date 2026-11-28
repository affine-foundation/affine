// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

use super::*;

fn extended(ticks: i128, fraction: u64) -> ExtendedTod {
    let bits = (ticks as u128) << 56 | u128::from(fraction) << 16 | 0xa55a;
    ExtendedTod::from_bytes(bits.to_be_bytes(), true)
}

fn synchronized_uib() -> [u8; 256] {
    let mut bytes = [0; 256];
    bytes[0] = 0x21;
    bytes[24..32].copy_from_slice(&(UNIX_EPOCH as u64).to_be_bytes());
    bytes
}

fn tod_scaling_rounds_measurements_down_and_deadlines_up() {
    assert_eq!(TodTicks(TICKS_PER_SECOND).elapsed_ns(), 1_000_000_000);
    assert_eq!(TodTicks(4).elapsed_ns(), 0);
    assert_eq!(TodTicks::from_ns_ceil(1), Some(TodTicks(5)));
    assert_eq!(TodTicks::from_ns_ceil(125), Some(TodTicks(512)));
    assert!(TodTicks::from_ns_ceil(u64::MAX).is_none());
    assert!(TodTicks(u64::MAX).elapsed_ns() > i64::MAX as u64 / 3);
}

fn physical_delta_permits_wrap_and_rejects_half_range() {
    assert_eq!(TodTicks(2).since(TodTicks(u64::MAX - 1)), Some(TodTicks(4)));
    assert_eq!(TodTicks(7).since(TodTicks(7)), Some(TodTicks(0)));
    assert_eq!(TodTicks(7).since(TodTicks(8)), None);
    assert_eq!(TodTicks(1 << 63).since(TodTicks(0)), None);
}

fn stcke_separates_epoch_ticks_and_the_programmable_field() {
    let ticks = (2i128 << 64) | 0x0123_4567_89ab_cdef;
    let tod = extended(ticks, 37);
    assert_eq!(tod.epoch(), 2);
    assert_eq!(tod.basic(), TodTicks(0x0123_4567_89ab_cdef));
    assert_eq!(tod.fixed_ticks(), ticks << FRACTION_BITS | 37);
    let without_mef = ExtendedTod::from_bytes(tod.0.to_be_bytes(), false);
    assert_eq!(without_mef.epoch(), 0);
    assert_eq!(without_mef.basic(), tod.basic());
}

fn utc_handles_signed_offsets_and_pre_epoch_fraction() {
    let mut bytes = synchronized_uib();
    bytes[40..48].copy_from_slice(&(-30i64).to_be_bytes());
    bytes[32..40].copy_from_slice(&5u64.to_be_bytes());
    let parameters = UtcParameters::decode(&bytes).unwrap();
    assert_eq!(
        parameters.to_unix(extended(UNIX_EPOCH + 27, 0), -3, true),
        Ok(UnixTime {
            seconds: 0,
            nanoseconds: 0,
            dispersion_ns: Some(2)
        })
    );
    assert_eq!(
        parameters.to_unix(extended(UNIX_EPOCH + 26, 0), -3, true),
        Ok(UnixTime {
            seconds: -1,
            nanoseconds: 999_999_999,
            dispersion_ns: Some(2)
        })
    );
    // Four whole ticks plus half a tick are just over one nanosecond.
    assert_eq!(
        parameters
            .to_unix(extended(UNIX_EPOCH + 31, 1 << 39), -3, true)
            .unwrap()
            .nanoseconds,
        1
    );
}

fn pop_2017_tod_setting_converts_to_unix_midnight() {
    let mut bytes = synchronized_uib();
    bytes[16..18].copy_from_slice(&27i16.to_be_bytes());
    bytes[18..20].copy_from_slice(&27i16.to_be_bytes());
    let parameters = UtcParameters::decode(&bytes).unwrap();
    assert_eq!(
        parameters.to_unix(extended(0xD1E0_D681_73CC_0000, 0), 0, true),
        Ok(UnixTime {
            seconds: 1_483_228_800,
            nanoseconds: 0,
            dispersion_ns: Some(0),
        })
    );
}

fn host_tod_uses_posix_epoch_without_stp_dispersion() {
    let seconds = 1_483_228_800;
    let ticks = UNIX_EPOCH + i128::from(seconds) * i128::from(TICKS_PER_SECOND);
    assert_eq!(
        extended(ticks, 0).host_unix(),
        UnixTime {
            seconds,
            nanoseconds: 0,
            dispersion_ns: None,
        }
    );
}

fn extended_epoch_difference_requires_valid_sign_extension() {
    let mut block = [0x80; 80];
    assert_eq!(extended_epoch_difference(&block), None);
    let minimum = -(1i128 << 71);
    block[48..64].copy_from_slice(&minimum.to_be_bytes());
    assert_eq!(extended_epoch_difference(&block), Some(minimum));
    let maximum = (1i128 << 71) - 1;
    block[48..64].copy_from_slice(&maximum.to_be_bytes());
    assert_eq!(extended_epoch_difference(&block), Some(maximum));
}

fn uses_new_leaps_at_event_and_across_basic_clock_wrap() {
    let mut bytes = synchronized_uib();
    let event = u64::MAX - 7;
    bytes[8..16].copy_from_slice(&event.to_be_bytes());
    bytes[16..18].copy_from_slice(&26i16.to_be_bytes());
    bytes[18..20].copy_from_slice(&27i16.to_be_bytes());
    let parameters = UtcParameters::decode(&bytes).unwrap();
    let before = parameters
        .to_unix(extended(i128::from(event) - 1, 0), 0, true)
        .unwrap();
    let at = parameters
        .to_unix(extended(i128::from(event), 0), 0, true)
        .unwrap();
    let after = parameters.to_unix(extended(1 << 64, 0), 0, true).unwrap();
    let total =
        |unix: UnixTime| i128::from(unix.seconds) * 1_000_000_000 + i128::from(unix.nanoseconds);
    assert_eq!(total(at) - total(before), -999_999_999);
    assert_eq!(total(after) - total(at), 2);
}

fn empty_unsynchronized_and_inconsistent_uib_remain_unavailable() {
    assert_eq!(
        UtcParameters::decode(&[0; 256]),
        Err(UtcError::Unsynchronized)
    );
    let mut bytes = synchronized_uib();
    bytes[0] = 0x20;
    assert_eq!(UtcParameters::decode(&bytes), Err(UtcError::Unsynchronized));
    bytes[0] = 0x21;
    bytes[48..56].copy_from_slice(&1u64.to_be_bytes());
    assert_eq!(UtcParameters::decode(&bytes), Err(UtcError::PrtCorrection));
    bytes[48..56].fill(0);
    bytes[16..18].copy_from_slice(&1i16.to_be_bytes());
    assert_eq!(
        UtcParameters::decode(&bytes),
        Err(UtcError::InvalidParameters)
    );
    bytes[16..18].fill(0);
    let parameters = UtcParameters::decode(&bytes).unwrap();
    assert_eq!(
        parameters.to_unix(extended(0, 0), 1, true),
        Err(UtcError::OutsideEpoch)
    );
    assert_eq!(
        parameters.to_unix(extended(1 << 64, 0), 0, false),
        Err(UtcError::OutsideEpoch)
    );
}

pub fn run() {
    tod_scaling_rounds_measurements_down_and_deadlines_up();
    physical_delta_permits_wrap_and_rejects_half_range();
    stcke_separates_epoch_ticks_and_the_programmable_field();
    utc_handles_signed_offsets_and_pre_epoch_fraction();
    pop_2017_tod_setting_converts_to_unix_midnight();
    host_tod_uses_posix_epoch_without_stp_dispersion();
    extended_epoch_difference_requires_valid_sign_extension();
    uses_new_leaps_at_event_and_across_basic_clock_wrap();
    empty_unsynchronized_and_inconsistent_uib_remain_unavailable();
}
