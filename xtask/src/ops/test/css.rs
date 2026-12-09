use anyhow::{Context, Result, ensure};
use std::{fs::OpenOptions, io::Write, path::Path, process::ChildStdin};

const BENCH_READY: &str = "/ROOT TASK CSS BENCH READY";
const TIMEOUT_READY: &str = "/ROOT TASK CSS TIMEOUT READY ";
const UNMAP_DURING_DMA_VERIFIED: &str = "/ROOT TASK CSS UNMAP DURING DMA VERIFIED";
const LONG_TIMEOUT_VERIFIED: &str = "/ROOT TASK CSS LONG TIMEOUT VERIFIED";
const QUARANTINE_VERIFIED: &str = "/ROOT TASK CSS QUARANTINE VERIFIED";
const RESET_VERIFIED: &str = "/ROOT TASK CSS RESET VERIFIED";
const CRW_READY: &str = "/ROOT TASK CSS CRW READY ";
const CRW_PEER_IO_VERIFIED: &str = "/ROOT TASK CSS CRW PEER IO VERIFIED";
const CRW_PIN_VERIFIED: &str = "/ROOT TASK CSS CRW PIN VERIFIED";
const CRW_RESET_VERIFIED: &str = "/ROOT TASK CSS CRW RESET VERIFIED";
const CRASH_READY: &str = "/ROOT TASK DASD DRIVER CRASH READY";
const DRIVER_TASK_CLOSED: &str = "/ROOT TASK DASD DRIVER TASK CLOSED";
const DRIVER_REVOKED: &str = "/ROOT TASK DASD DRIVER GRANT REVOKED";
const PIN_VERIFIED: &str = "/ROOT TASK DASD CRASH PIN VERIFIED";
const RESTART_VERIFIED: &str = "/ROOT TASK DASD DRIVER RESTART VERIFIED";
const CLEAR: &str = "0:0110 CHAN: clear subchannel";
const CLEAR_COMPLETE: &str = "0:0110 CHAN: clear completed";
const IO_DELAY_US: u32 = 1_250_000;

pub(super) fn stage_large_inventory(test_dir: &Path) -> Result<()> {
    let mut config = OpenOptions::new().append(true).open(test_dir.join("hercules.cnf"))?;
    // The CTC harness removes the config's IPL command and issues it
    // once both peers connect, after these printers have been attached.
    writeln!(config, "\n0200-02FF 1403 /dev/null")?;
    Ok(())
}

#[derive(Default, Eq, PartialEq)]
pub(super) enum Stress {
    #[default]
    Preparing,
    Benchmarking,
    Delaying,
    LongReadReported,
    Recovering,
    ReportReadDelayed,
    ReportDelivered,
    ReportRecovered,
    DriverDelaying,
    DriverRestarting,
}

impl Stress {
    pub(super) fn advance(&mut self, console: &str, input: &mut ChildStdin) -> Result<()> {
        match self {
            Self::Preparing if console.lines().any(|line| line.ends_with(BENCH_READY)) => {
                writeln!(input, "t-0110")?;
                *self = Self::Benchmarking;
            }
            Self::Benchmarking if console.contains(TIMEOUT_READY) => {
                writeln!(input, "t+0110 (06)\niodelay {IO_DELAY_US}\niodelay")?;
                *self = Self::Delaying;
            }
            Self::Delaying
                if let Some(read) = after_marker(console, TIMEOUT_READY)
                    && read_started(read) =>
            {
                let (number, set) = report_address(read)?;
                let unrelated = report_chain(number, (set + 1) % 4).repeat(9);
                writeln!(input, "cmdlvl +debug\nmckinject crw{unrelated}")?;
                *self = Self::LongReadReported;
            }
            Self::LongReadReported
                if console.split_once(TIMEOUT_READY).is_some_and(|(_, tail)| {
                    tail.lines()
                        .any(|line| line.contains("AFNHLIO005E") && line.contains(" OP 14 FAILED "))
                }) =>
            {
                // The delayed worker is already sleeping. Restore normal
                // timing for the replacement request.
                writeln!(input, "iodelay 0")?;
                *self = Self::Recovering;
            }
            Self::Recovering if console.contains(CRW_READY) => {
                writeln!(input, "iodelay {IO_DELAY_US}")?;
                *self = Self::ReportReadDelayed;
            }
            Self::ReportReadDelayed => {
                if let Some(read) = after_marker(console, CRW_READY)
                    && read_started(read)
                {
                    let (number, set) = report_address(read)?;
                    writeln!(
                        input,
                        "mckinject crw{}\niodelay 0",
                        report_chain(number, set)
                    )?;
                    *self = Self::ReportDelivered;
                }
            }
            Self::ReportDelivered if console.contains(CRW_RESET_VERIFIED) => {
                *self = Self::ReportRecovered;
            }
            Self::ReportRecovered if console.lines().any(|line| line.ends_with(CRASH_READY)) => {
                writeln!(input, "iodelay {IO_DELAY_US}\niodelay")?;
                *self = Self::DriverDelaying;
            }
            Self::DriverDelaying
                if console
                    .split_once(DRIVER_TASK_CLOSED)
                    .is_some_and(|(_, tail)| {
                        tail.lines().any(|line| {
                            line.contains("AFNHLIO005E") && line.contains(" OP 14 FAILED ")
                        })
                    }) =>
            {
                writeln!(input, "iodelay 0")?;
                *self = Self::DriverRestarting;
            }
            _ => {}
        }
        Ok(())
    }

    pub(super) fn verify(&self, console: &str) -> Result<()> {
        let after_ready = |marker| {
            console
                .split_once(marker)
                .map(|(_, tail)| tail)
                .context("missing CSS stress marker")
        };
        let bench = after_ready(BENCH_READY)?;
        let (before, bench) = bench
            .split_once("/ROOT TASK CSS BENCH 4096 B 576 OPS EACH ")
            .context("missing timing results for the CSS benchmark")?;
        ensure!(
            before
                .lines()
                .any(|line| line.contains("CCW trace for 0:0110 set to OFF"))
                && !before.contains("0:0110 CHAN: idaw "),
            "3390 CCW tracing was active during the benchmark"
        );
        let (direct, staged) = timings(bench, "DIRECT", "STAGED")?;
        let (bench, _) = bench
            .split_once(TIMEOUT_READY)
            .context("missing timeout marker after benchmarks")?;
        ensure!(
            !bench.contains("0:0110 CHAN: idaw "),
            "3390 CCW trace was active during the chain benchmark"
        );
        let (_, chain) = bench
            .split_once("/ROOT TASK CSS CHAIN BENCH 8192 B 576 PAIRS EACH ")
            .context("missing timing results for the CSS chain benchmark")?;
        let (separate, chained) = timings(chain, "SEPARATE", "CHAINED")?;

        let timeout = after_ready(TIMEOUT_READY)?;
        let (long, timeout) = timeout
            .split_once(LONG_TIMEOUT_VERIFIED)
            .context("guest did not complete the delayed read with the longer timeout")?;
        ensure!(
            long.lines()
                .any(|line| line.ends_with(UNMAP_DURING_DMA_VERIFIED)),
            "guest did not finish range unmap with the delayed read outstanding"
        );
        ensure!(
            long.contains("AFNHLIO006I CSS DRAINED 16 CHANNEL REPORT WORDS")
                && long.contains("AFNHLIO006I CSS DRAINED 2 CHANNEL REPORT WORDS")
                && !long.contains(" OP 15 FAILED "),
            "the active transfer did not survive the unrelated channel reports"
        );
        ensure!(
            long.lines()
                .any(|line| line.contains("IODELAY") && line.ends_with(&IO_DELAY_US.to_string())),
            "Hercules did not confirm the CSS fault-injection delay"
        );
        let (before, timeout) = timeout
            .split_once("AFNHLIO005E")
            .context("no CSS timeout diagnostic after the delay was armed")?;
        ensure!(
            before
                .lines()
                .any(|line| line.contains("0:0110 CHAN: idaw ") && line.contains(", len 1000=>")),
            "3390 did not transfer the DMA record before timeout"
        );
        let parameter = before
            .lines()
            .find_map(|line| {
                let (_, rest) = line.split_once("0:0110 CHAN: ORB: IntP:")?;
                rest.split_ascii_whitespace().next()
            })
            .context("no 3390 request after the timeout marker")?;
        let (late, recovery) = timeout
            .split_once(QUARANTINE_VERIFIED)
            .context("guest did not confirm that DMA remained pinned")?;
        let matching_irq = |line: &str| {
            line.contains("I/O interrupt code ") && line.contains(&format!(" parm {parameter} "))
        };
        ensure!(
            late.lines()
                .next()
                .is_some_and(|line| line.contains(" OP 14 FAILED "))
                && late.lines().any(matching_irq),
            "Hercules did not deliver matching late status after the DMA timeout"
        );
        ensure!(
            !before.contains(CLEAR) && !late.contains(CLEAR),
            "the kernel cleared the subchannel before DMA retention was verified"
        );
        let elapsed_ms = late
            .lines()
            .find_map(|line| {
                line.strip_prefix("/ROOT TASK CSS QUARANTINE ")?
                    .strip_suffix(" MS")
            })
            .context("missing guest DMA timeout measurement")?
            .parse::<u64>()?;
        let (recovery, _) = recovery
            .split_once(RESET_VERIFIED)
            .context("guest did not verify reset and a new DMA request")?;
        let (_, recovery) = recovery
            .split_once(CLEAR)
            .context("the kernel did not issue a scoped clear")?;
        let (_, recovery) = recovery
            .split_once(CLEAR_COMPLETE)
            .context("Hercules did not complete the scoped clear")?;
        ensure!(
            recovery.lines().any(matching_irq),
            "Hercules did not deliver matching clear status"
        );
        self.verify_driver_crash(console)?;
        let report = after_marker(console, CRW_READY).context("missing channel report test")?;
        let (during, fenced) = report
            .split_once(CRW_PIN_VERIFIED)
            .context("missing CRW pin verification")?;
        let (fencing, _) = fenced
            .split_once(CRW_RESET_VERIFIED)
            .context("missing CRW reset verification")?;
        let (before_peer, after_peer) = during
            .split_once(CRW_PEER_IO_VERIFIED)
            .context("unrelated console I/O failed during CRW recovery")?;
        let parameter = before_peer
            .lines()
            .find_map(|line| {
                line.split_once("0:0110 CHAN: ORB: IntP:")?
                    .1
                    .split_ascii_whitespace()
                    .next()
            })
            .context("missing active CRW transfer")?;
        let ending = |line: &str| {
            line.contains("I/O interrupt code ") && line.contains(&format!(" parm {parameter} "))
        };
        ensure!(
            before_peer.contains("AFNHLIO006I CSS DRAINED 2 CHANNEL REPORT WORDS")
                && before_peer.contains(" OP 15 FAILED ")
                && !before_peer.lines().any(ending)
                && after_peer.lines().any(ending)
                && !during.contains(CLEAR)
                && fencing.contains(CLEAR_COMPLETE),
            "CRW quarantine, unrelated I/O, late status or fencing occurred out of order"
        );
        println!(
            "Channel reports drained in bounded batches. Unrelated I/O continued, and the affected DMA stayed pinned through late status until reset."
        );
        println!("3390 cached 4096-byte reads, median batch mean over 576 operations per path");
        let mib_per_second = |ns: u64| 1_000_000_000_f64 / (256.0 * ns as f64);
        println!(
            "  Direct DMA           {direct} ns/record, {:.2} MiB/s",
            mib_per_second(direct)
        );
        println!(
            "  Staged + guest copy  {staged} ns/record, {:.2} MiB/s",
            mib_per_second(staged)
        );
        println!("3390 cached 8192-byte pairs, median batch mean over 576 pairs per path");
        for (name, ns) in [("Two requests", separate), ("One chain", chained)] {
            println!(
                "  {name:20} {ns} ns/pair, {:.2} MiB/s",
                2.0 * mib_per_second(ns)
            );
        }
        println!(
            "DMA quarantine held after late completion. Device reset released it and a new DMA read succeeded."
        );
        println!(
            "A delayed DMA read survived a 600 ms Port wait. The short transfer entered quarantine after {elapsed_ms} ms."
        );
        println!(
            "Closing the DASD Task retired the driver and its remote peer. The client got SERVER_GONE, and DMA stayed pinned until reset."
        );
        Ok(())
    }

    fn verify_driver_crash(&self, console: &str) -> Result<()> {
        let (_, crash) = console
            .split_once(CRASH_READY)
            .context("missing DASD crash setup")?;
        let (running, crash) = crash
            .split_once(DRIVER_TASK_CLOSED)
            .context("missing DASD Task close")?;
        let parameter = running
            .lines()
            .find_map(|line| {
                line.split_once("0:0110 CHAN: ORB: IntP:")?
                    .1
                    .split_ascii_whitespace()
                    .next()
            })
            .context("no 3390 request before the driver Task closed")?;
        let parameter = format!(" parm {parameter} ");
        let ending = |line: &str| line.contains("I/O interrupt code ") && line.contains(&parameter);
        ensure!(
            running
                .lines()
                .any(|line| line.contains("IODELAY") && line.ends_with(&IO_DELAY_US.to_string()))
                && running.lines().any(
                    |line| line.contains("0:0110 CHAN: idaw ") && line.contains(", len 0050=>")
                )
                && !running.lines().any(ending),
            "the DASD driver Task closed outside the delayed read"
        );
        let (retained, recovery) = crash
            .split_once(PIN_VERIFIED)
            .context("guest did not verify the DMA pin after the driver died")?;
        ensure!(
            retained.contains(DRIVER_REVOKED),
            "guest did not revoke the dead driver's Device grant while DMA was pinned"
        );
        let (before_quarantine, late) = retained
            .split_once(" OP 14 FAILED ")
            .context("revocation did not quarantine the dead driver's transfer")?;
        ensure!(
            !before_quarantine.lines().any(ending)
                && late.lines().any(ending)
                && !retained.contains(CLEAR),
            "the DASD driver recovery did not wait for late ending status"
        );
        let (reset, _) = recovery
            .split_once(RESTART_VERIFIED)
            .context("the replacement DASD driver did not finish the read")?;
        let (_, cleared) = reset
            .split_once(CLEAR_COMPLETE)
            .context("no clear after DASD driver death")?;
        ensure!(
            cleared.lines().any(ending),
            "no matching clear IRQ after DASD driver death"
        );
        Ok(())
    }
}

fn after_marker<'a>(console: &'a str, marker: &str) -> Option<&'a str> {
    console.split_once(marker).map(|(_, tail)| tail)
}

fn read_started(console: &str) -> bool {
    console
        .lines()
        .any(|line| line.contains("0:0110 CHAN: idaw ") && line.contains(", len 1000=>"))
}

fn report_address(tail: &str) -> Result<(u16, u8)> {
    let mut address = tail.split_ascii_whitespace();
    let number = u16::from_str_radix(address.next().context("missing subchannel")?, 16)?;
    let set = u8::from_str_radix(address.next().context("missing subchannel set")?, 16)?;
    ensure!(set < 4, "invalid subchannel set");
    Ok((number, set))
}

fn report_chain(number: u16, set: u8) -> String {
    let extension = u16::from(set) << 4;
    format!(" 1384{number:04X} 0384{extension:04X}")
}

fn timings(output: &str, first: &str, second: &str) -> Result<(u64, u64)> {
    let line = output
        .lines()
        .next()
        .context("missing CSS benchmark result line")?;
    let mut words = line.split_ascii_whitespace();
    let mut parse = |name| -> Result<u64> {
        ensure!(
            words.next() == Some(name),
            "missing CSS benchmark measurement"
        );
        let value = words
            .next()
            .context("missing CSS benchmark timing")?
            .parse()?;
        ensure!(
            value > 0 && words.next() == Some("NS"),
            "invalid CSS benchmark timing"
        );
        Ok(value)
    };
    let result = (parse(first)?, parse(second)?);
    ensure!(
        words.next().is_none(),
        "extra words on CSS benchmark result line"
    );
    Ok(result)
}
