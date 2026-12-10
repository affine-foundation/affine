// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

use super::{root_exit_status, run_ipl, run_ipl_until, stage_dasd_fixture, userspace_passed};
use crate::{
    config::UserConfig,
    ops::{
        build,
        package::{self, RootFiles},
    },
    paths::Paths,
    tools::run_checked,
};
use anyhow::{Context, Result, ensure};
use std::{fs, path::Path, process::Command, time::Duration};

pub(super) struct Fixture<'a> {
    pub paths: &'a Paths,
    pub cfg: &'a UserConfig,
    pub config: &'a str,
    pub parmfile: &'a str,
    pub loaders: [&'a Path; 2],
    pub timeout: Duration,
}

impl Fixture<'_> {
    fn stage(
        &self,
        directory: &Path,
        nucleus: &Path,
        parmfile: &str,
        image: &Path,
        signature: Option<&Path>,
    ) -> Result<()> {
        package::stage(
            self.paths,
            self.cfg,
            directory,
            nucleus,
            self.loaders[0],
            self.loaders[1],
            self.config,
            parmfile,
            Some(RootFiles { image, signature }),
        )
    }
}

pub(super) fn benchmark(fixture: &Fixture<'_>, test_dir: &Path, cpus: u16) -> Result<()> {
    let console = fs::read_to_string(test_dir.join("hercules.log"))?;
    for (gate, label) in [
        (0, "Stacking PC-ss / PR"),
        (1, "Basic PC-ss / PTI"),
        (2, "Scheduled stacking PC-ss / PR"),
    ] {
        let prefix = format!("AFNSYTS009I PC-SS {gate} ");
        let timing = console.lines().find_map(|line| line.split_once(&prefix));
        if let Some((_, timing)) = timing {
            println!("{label} (Hercules, {cpus} CPUs online): {timing}");
        } else {
            ensure!(
                console.contains("AFNSYTS010I"),
                "missing PC-ss result for {label}",
            );
            println!("{label} unavailable");
        }
    }

    let directory = test_dir.join("ipc-benchmark");
    let image = build::build_init(fixture.paths, true)?;
    let (public_key, signature) = sign_test_image(&image, &directory)?;
    let nucleus = build::build_verified_nucleus(fixture.paths, &public_key)?;
    fixture.stage(
        &directory,
        &nucleus,
        fixture.parmfile,
        &image,
        Some(&signature),
    )?;
    run_ipl(fixture.cfg, &directory, fixture.timeout, |console, _| {
        let Some(status) = root_exit_status(console)? else {
            return Ok(false);
        };
        ensure!(status == 0, "IPC benchmark exited with {status:#x}");
        Ok(true)
    })?;

    let console = fs::read_to_string(directory.join("hercules.log"))?;
    for label in [
        "MACHINE INFO",
        "THREAD YIELD",
        "PORT CALL REPLY",
        "PORT CALL REPLY RECEIVE",
        "PORT REMOTE REPLY RECEIVE",
    ] {
        print_sample(&console, label, cpus)?;
    }
    if console
        .lines()
        .any(|line| line.ends_with("/ROOT TASK ART UNAVAILABLE"))
    {
        println!("ART window unavailable");
    } else {
        for label in ["ART WINDOW", "PRIMARY MAPPING", "PRIMARY MVCOS"] {
            print_sample(&console, label, cpus)?;
        }
    }
    Ok(())
}

pub(super) fn generate_test_root_key(directory: &Path) -> Result<std::path::PathBuf> {
    fs::create_dir_all(directory)?;
    let private = directory.join("root-test-key.pem");
    if !private.exists() {
        run_checked(
            Command::new("openssl")
                .args(["genpkey", "-algorithm", "ED25519", "-out"])
                .arg(&private),
            "generate the test root signing key",
        )?;
    }
    Ok(private)
}

pub(super) fn sign_test_image(
    image: &Path,
    directory: &Path,
) -> Result<(std::path::PathBuf, std::path::PathBuf)> {
    let private = generate_test_root_key(directory)?;
    let public_der = directory.join("root-test-key.der");
    let public = directory.join("root-test-key.pub");
    let signature = directory.join("root-test.sig");
    run_checked(
        Command::new("openssl")
            .args(["pkey", "-pubout", "-outform", "DER", "-in"])
            .arg(&private)
            .arg("-out")
            .arg(&public_der),
        "export the test root public key",
    )?;
    let der = fs::read(&public_der)?;
    const PREFIX: &[u8] = &[
        0x30, 0x2a, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x03, 0x21, 0x00,
    ];
    let key = der
        .strip_prefix(PREFIX)
        .filter(|key| key.len() == 32)
        .context("OpenSSL did not export an Ed25519 test public key")?;
    fs::write(&public, key)?;
    run_checked(
        Command::new("openssl")
            .args(["pkeyutl", "-sign", "-rawin", "-inkey"])
            .arg(&private)
            .arg("-in")
            .arg(image)
            .arg("-out")
            .arg(&signature),
        "sign the exact test root ELF",
    )?;
    Ok((public, signature))
}

fn print_sample(console: &str, label: &str, cpus: u16) -> Result<()> {
    let prefix = format!("/ROOT TASK {label} MEDIAN ");
    let record = console
        .lines()
        .find_map(|line| line.split_once(&prefix).map(|(_, record)| record))
        .with_context(|| format!("missing {label} benchmark record"))?;
    let (median, maximum) = record
        .strip_suffix(" NS")
        .and_then(|record| record.split_once(" NS MAX "))
        .with_context(|| format!("malformed {label} benchmark record"))?;
    let (median, maximum) = (median.parse::<u64>()?, maximum.parse::<u64>()?);
    ensure!(median != 0 && median <= maximum, "invalid {label} timing");
    println!("{label} (Hercules, {cpus} CPUs online): MEDIAN {median} NS MAX {maximum} NS");
    Ok(())
}

pub(super) fn authenticate(fixture: &Fixture<'_>, directory: &Path, cpus: u16) -> Result<()> {
    let files = tempfile::tempdir()?;
    let private = files.path().join("ed25519.pem");
    let public_der = files.path().join("ed25519.der");
    let public = files.path().join("ed25519.pub");
    let signature = files.path().join("ed25519.sig");
    let image = build::build_init(fixture.paths, false)?;

    run_checked(
        Command::new("openssl")
            .args(["genpkey", "-algorithm", "ED25519", "-out"])
            .arg(&private),
        "generate temporary Ed25519 test key",
    )?;
    run_checked(
        Command::new("openssl")
            .args(["pkey", "-pubout", "-outform", "DER", "-in"])
            .arg(&private)
            .arg("-out")
            .arg(&public_der),
        "export Ed25519 test public key",
    )?;
    let key = fs::read(&public_der)?;
    let der_prefix = [
        0x30, 0x2a, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x03, 0x21, 0x00,
    ];
    let key = key
        .strip_prefix(&der_prefix)
        .filter(|key| key.len() == 32)
        .context("OpenSSL did not export an Ed25519 SubjectPublicKeyInfo")?;
    fs::write(&public, key)?;
    run_checked(
        Command::new("openssl")
            .args(["pkeyutl", "-sign", "-rawin", "-inkey"])
            .arg(&private)
            .arg("-in")
            .arg(&image)
            .arg("-out")
            .arg(&signature),
        "sign the exact root ELF bytes",
    )?;
    let nucleus = build::build_verified_nucleus(fixture.paths, &public)?;
    let accepted = directory.join("signed");
    fixture.stage(
        &accepted,
        &nucleus,
        fixture.parmfile,
        &image,
        Some(&signature),
    )?;
    stage_dasd_fixture(fixture.cfg, &accepted, true)?;
    run_ipl(fixture.cfg, &accepted, fixture.timeout, |console, _| {
        Ok(userspace_passed(console, cpus)? && console.contains("AFNSYEX023I"))
    })?;
    println!("The signed root image was verified and the root task ran");

    let tampered = files.path().join("tampered.elf");
    let mut bytes = fs::read(&image)?;
    *bytes.last_mut().context("empty root ELF")? ^= 1;
    fs::write(&tampered, bytes)?;
    let original = fs::read(&signature)?;
    let noncanonical = files.path().join("noncanonical.sig");
    let weak_r = files.path().join("weak-r.sig");
    let mut invalid = original.clone();
    invalid[63] = 0xff;
    fs::write(&noncanonical, invalid)?;
    let mut invalid = original;
    invalid[..32].fill(0);
    invalid[0] = 1;
    fs::write(&weak_r, invalid)?;

    let reject = |name, nucleus: &Path, image: &Path, signature, expected| -> Result<()> {
        let directory = directory.join(name);
        fixture.stage(&directory, nucleus, fixture.parmfile, image, signature)?;
        run_ipl_until(
            fixture.cfg,
            &directory,
            fixture.timeout,
            Some(expected),
            |console, _| {
                ensure!(
                    !console.contains("AFNSYEX023I") && !console.contains("AFNSYEX015I"),
                    "rejected root image was authenticated or dispatched",
                );
                Ok(console.contains(expected) && console.contains("AFNSYFE001X"))
            },
        )?;
        println!("Root authentication rejected {name} ({expected})");
        Ok(())
    };

    reject(
        "tampered-image",
        &nucleus,
        &tampered,
        Some(&signature),
        "AFNSYEX022E",
    )?;
    reject("unsigned-image", &nucleus, &image, None, "AFNSYEX024E")?;
    reject(
        "noncanonical-scalar",
        &nucleus,
        &image,
        Some(&noncanonical),
        "AFNSYEX022E",
    )?;
    reject(
        "small-order-signature-point",
        &nucleus,
        &image,
        Some(&weak_r),
        "AFNSYEX022E",
    )?;

    let mut weak = [0u8; 32];
    weak[0] = 1;
    fs::write(&public, weak)?;
    let nucleus = build::build_verified_nucleus(fixture.paths, &public)?;
    reject(
        "small-order-trust-key",
        &nucleus,
        &image,
        Some(&signature),
        "AFNSYEX026E",
    )
}
