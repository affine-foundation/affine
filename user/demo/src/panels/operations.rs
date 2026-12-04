// SPDX-License-Identifier: Apache-2.0

use super::title;
use crate::protocol::{Color, Screen, decode_character};
use affine_abi::{object::Handle, status::StatusCode};
use affine_demo::evidence::{self, Samples};

pub(super) fn capabilities(screen: &mut Screen, supervisor: Handle) -> Result<(), StatusCode> {
    let [checks, first, count] = evidence::request(supervisor, evidence::CAPABILITIES, 0)?;
    title(screen, b"CAPABILITIES / LEAST AUTHORITY")?;
    screen.format(
        8,
        5,
        Color::White,
        format_args!("FIRST TRACK {first} / TRACK COUNT {count}"),
    )?;
    for (row, (bit, label)) in (9..).zip([
        (
            evidence::RANGE_LIMITED,
            b"EXPAND DELEGATED EXTENT DENIED".as_slice(),
        ),
        (
            evidence::OUTSIDE_DENIED,
            b"OUT OF RANGE READ DENIED".as_slice(),
        ),
        (
            evidence::RESET_DENIED,
            b"SCOPED DEVICE RESET DENIED".as_slice(),
        ),
        (
            evidence::DMA_EXEC_DENIED,
            b"EXECUTE FROM DMA BUFFER DENIED".as_slice(),
        ),
        (
            evidence::QUERY_DENIED,
            b"READ ONLY CAP CANNOT QUERY".as_slice(),
        ),
        (
            evidence::GRANT_REVOKED,
            b"OLD CAPABILITY REVOKED".as_slice(),
        ),
        (
            evidence::DMA_RELEASED,
            b"DMA PIN RELEASED AFTER FENCE".as_slice(),
        ),
        (
            evidence::POOL_RECLAIMED,
            b"DRIVER POOL CHARGE RETURNED".as_slice(),
        ),
    ]) {
        let (status, color) = if checks & bit != 0 {
            (b"PASS", Color::Green)
        } else {
            (b"WAIT", Color::Yellow)
        };
        screen.line(row, 5, status, color)?;
        screen.line(row, 11, label, Color::White)?;
    }
    Ok(())
}

pub(super) fn storage(
    screen: &mut Screen,
    supervisor: Handle,
    disk: u16,
) -> Result<(), StatusCode> {
    let [_, _, subchannel] = evidence::request(supervisor, evidence::STORAGE, 0)?;
    let [volume, owner, bytes] = evidence::request(supervisor, evidence::VOLUME, 0)?;
    let read = evidence::LABEL_READ;
    title(screen, b"READ ONLY DASD / ECKD 3390")?;
    screen.format(
        8,
        5,
        Color::White,
        format_args!(
            "DEVICE {disk:04X} / CYL {} HEAD {} RECORD {}",
            read.cylinder, read.head, read.record,
        ),
    )?;
    screen.format(
        9,
        5,
        Color::White,
        format_args!("SUBCHANNEL       {subchannel:04X}"),
    )?;
    screen.number(10, 5, "BYTES COMPLETED  ", bytes)?;
    screen.line(12, 5, b"VOLUME LABEL     VOL1", Color::Green)?;
    screen.line(12, 26, &decode(volume)[..6], Color::Green)?;
    screen.line(13, 5, b"OWNER", Color::White)?;
    screen.line(13, 22, &decode(owner), Color::White)?;
    screen.line(15, 5, b"DMA TARGET       SUPERVISOR REGION", Color::White)?;
    screen.line(
        16,
        5,
        b"READ LABEL FETCHES THE RECORD AGAIN.",
        Color::Yellow,
    )
}

fn decode(word: u64) -> [u8; 8] {
    word.to_be_bytes()
        .map(|byte| decode_character(byte).unwrap_or(b' '))
}

pub(super) fn recovery(screen: &mut Screen, supervisor: Handle) -> Result<(), StatusCode> {
    let [restart, fence, checks] = evidence::request(supervisor, evidence::STORAGE_RECOVERY, 0)?;
    title(screen, b"SUPERVISOR RECOVERY")?;
    screen.line(8, 5, b"RESTART DRIVER    IDLE REPLACEMENT", Color::White)?;
    screen.line(9, 5, b"INJECT FAILURE    KILL DURING READ", Color::White)?;
    if restart == 0 {
        screen.line(
            12,
            5,
            b"RUN RESTART DRIVER TO RECORD A RECOVERY.",
            Color::Yellow,
        )?;
        screen.line(
            15,
            5,
            b"INJECTION USES HERCULES IODELAY 400000.",
            Color::White,
        )?;
    } else {
        screen.line(11, 5, b"OLD GRANTS REVOKED / DMA RELEASED", Color::Green)?;
        screen.number(13, 5, "DASD FENCE US       ", fence.div_ceil(1_000))?;
        screen.number(14, 5, "RESTART TO READ US  ", restart.div_ceil(1_000))?;
        screen.line(15, 5, b"REPLACEMENT READ THE SAME VOLUME.", Color::White)?;
        if checks & evidence::DMA_RETAINED != 0 {
            screen.line(
                16,
                5,
                b"PIN RETAINED WHILE DMA WAS IN FLIGHT.",
                Color::Green,
            )?;
        }
    }
    Ok(())
}

pub(super) fn performance(
    screen: &mut Screen,
    supervisor: Handle,
    port: Option<Samples>,
) -> Result<(), StatusCode> {
    let [last, separate, separate_max] =
        evidence::request(supervisor, evidence::STORAGE_TIMING, 0)?;
    let [chained, chained_max, _] = evidence::request(supervisor, evidence::CHAIN_TIMING, 0)?;
    title(screen, b"GUEST LATENCY / MICROSECONDS")?;
    screen.number(8, 5, "LAST DASD READ        ", last.div_ceil(1_000))?;
    if let Some(port) = port {
        screen.number(10, 5, "PORT MEDIAN           ", port.median.div_ceil(1_000))?;
        screen.number(
            11,
            5,
            "PORT MAX              ",
            port.maximum.div_ceil(1_000),
        )?;
    }
    if separate == 0 {
        screen.line(
            13,
            5,
            b"RUN BENCHMARK CAPTURES LIVE SAMPLES.",
            Color::Yellow,
        )?;
    } else {
        screen.number(12, 5, "SEPARATE MEDIAN       ", separate.div_ceil(1_000))?;
        screen.number(
            13,
            5,
            "SEPARATE MAX          ",
            separate_max.div_ceil(1_000),
        )?;
        screen.number(14, 5, "CHAIN MEDIAN          ", chained.div_ceil(1_000))?;
        screen.number(15, 5, "CHAIN MAX             ", chained_max.div_ceil(1_000))?;
        let scale = separate.max(chained);
        screen.line(14, 53, b"CACHED 4K PAIR / MEDIAN", Color::Cyan)?;
        measure_bar(screen, 15, b"SEP", separate, scale, Color::Yellow)?;
        measure_bar(screen, 16, b"CHN", chained, scale, Color::Green)?;
        let percent = u128::from(separate.abs_diff(chained)) * 100 / u128::from(separate);
        let (direction, color) = if chained < separate {
            ("LOWER", Color::Green)
        } else if chained > separate {
            ("HIGHER", Color::Yellow)
        } else {
            ("CHANGE", Color::White)
        };
        screen.format(17, 53, color, format_args!("CHAIN {percent}% {direction}"))?;
    }
    screen.number(
        17,
        5,
        "TRIALS PER PATH       ",
        evidence::SAMPLE_COUNT as u64,
    )
}

fn measure_bar(
    screen: &mut Screen,
    row: usize,
    label: &[u8],
    latency: u64,
    scale: u64,
    color: Color,
) -> Result<(), StatusCode> {
    screen.line(row, 53, label, color)?;
    let width = (u128::from(latency) * 19).div_ceil(u128::from(scale)) as usize;
    screen.bar(row, 57, width, b"", color)
}
