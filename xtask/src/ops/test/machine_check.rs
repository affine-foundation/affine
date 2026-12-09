// SPDX-License-Identifier: Apache-2.0

use super::{root::Fixture, run_ipl_until};
use crate::ops::package;
use affine_uf::crash::{DISABLED_WAIT, Flags, MachineCheckDisposition};
use anyhow::{Result, ensure};
use std::{io::Write, path::Path};

const DIAGNOSTIC: &str = "AFNHLCP066C";

pub(super) fn terminal_cases(fixture: &Fixture<'_>, directory: &Path, nucleus: &Path) -> Result<()> {
    const CHANNEL_REPORT: u64 = 1 << (63 - 9);
    const SYSTEM_DAMAGE: u64 = 1 << 63;
    const PSW_AND_GPRS_VALID: u64 = (0xf << 40) | (1 << (63 - 28));
    // PoP Chapter 11 validity bits for CRs, logical storage, ARs, FPC and timers.
    const FULL_CHECKPOINT_STATE: u64 =
        PSW_AND_GPRS_VALID | (1 << 34) | (1 << 32) | (1 << 30) | (1 << 20) | (3 << 16);
    let context = Flags::PSW_MASK | Flags::PSW_ADDRESS | Flags::GPRS;
    for (name, cpu, mcic, flags, disposition) in [
        (
            "channel-report-invalid-state",
            0,
            CHANNEL_REPORT,
            Flags::empty(),
            MachineCheckDisposition::ChannelReport,
        ),
        (
            "channel-report-outside-checkpoint",
            1,
            CHANNEL_REPORT | FULL_CHECKPOINT_STATE,
            context,
            MachineCheckDisposition::ChannelReport,
        ),
        (
            "secondary-system-damage",
            1,
            SYSTEM_DAMAGE | PSW_AND_GPRS_VALID,
            Flags::empty(),
            MachineCheckDisposition::Terminal,
        ),
    ] {
        let case = directory.join(name);
        package::stage(
            fixture.paths,
            fixture.cfg,
            &case,
            nucleus,
            fixture.loaders[0],
            fixture.loaders[1],
            fixture.config,
            fixture.parmfile,
            None,
        )?;
        let mut injected = false;
        let expected_cpu = format!("HHC00832I Processor CP{cpu:02X}: Affine crash v1 ");
        let expected_record = format!(
            "wait {DISABLED_WAIT:016X} cause machine check code {mcic:016X} flags {:02X}:",
            flags.bits(),
        );
        let expected_diagnostic = format!(
            "{DIAGNOSTIC} MACHINE CHECK CLASS {:02X} CODE {mcic:016X}",
            disposition as u8,
        );
        run_ipl_until(
            fixture.cfg,
            &case,
            fixture.timeout,
            Some(DIAGNOSTIC),
            |console, input| {
                if !injected && console.contains("AFNHLIN003I") && console.contains("AFNMMBT011I") {
                    writeln!(input, "cmdlvl +debug\nmckinject raw {cpu:02x} {mcic:016x}")?;
                    injected = true;
                }
                let Some(crash) = console.lines().find(|line| line.starts_with("HHC00832I "))
                else {
                    return Ok(false);
                };
                ensure!(
                    injected
                        && crash.starts_with(&expected_cpu)
                        && crash.contains(&expected_record)
                        && crash.contains(&expected_diagnostic),
                    "unexpected machine-check crash record for {name}: {crash}"
                );
                Ok(true)
            },
        )?;
        println!("Machine-check terminal path verified for {name} on CPU {cpu:02X}.");
    }
    Ok(())
}
