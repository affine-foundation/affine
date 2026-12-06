// SPDX-License-Identifier: Apache-2.0
#![allow(dead_code)]
#![allow(clippy::too_many_arguments)]

use affine_ipl::loader::{deck, elf};
use anyhow::{Context, Result, ensure};

use std::{
    collections::BTreeSet,
    fmt::Write,
    fs,
    path::{Path, PathBuf},
    process::Command,
};

const STAGE2_DATASET: &str = "CORE.ZXFL01.SYS";
const NUCLEUS_DATASET: &str = "CORE.ZXF.NUCLEUS";
const PARM_DATASET: &str = "ETC.ZXF.PARM";
const BLOCK_BYTES: u64 = 4096;
const BLOCKS_PER_TRACK: u64 = 12;
const COMMAND_LINE_BYTES: usize = 511;
const MODULE_LIMIT: usize = 16;

#[derive(Clone)]
struct Module {
    dataset: String,
    file: PathBuf,
}

pub fn package_files(
    deck: &Path,
    stage2: &Path,
    nucleus: &Path,
    parmfile: &Path,
    modules: &[(String, PathBuf)],
    out: &Path,
    dasdload: &Path,
    compression: &str,
    lfs: bool,
    msg_level: u8,
) -> Result<()> {
    let cards = fs::read(deck)?;
    ensure!(
        deck::loaded_bytes(&cards).is_some(),
        "invalid Stage 1 IPL deck"
    );
    let stage2_size = input_size(stage2)?;
    ensure!(
        stage2_size.div_ceil(BLOCK_BYTES) * BLOCK_BYTES
            <= (elf::NUCLEUS_FLOOR - elf::STAGE2_BASE) as u64,
        "Stage 2 overlaps the nucleus load floor"
    );
    let nucleus_size = input_size(nucleus)?;
    let parm = command_line(
        &fs::read_to_string(parmfile)?,
        &modules
            .iter()
            .map(|(name, path)| Module {
                dataset: name.clone(),
                file: path.clone(),
            })
            .collect::<Vec<_>>(),
    )?;
    let parent = out.parent().unwrap_or(Path::new("."));
    fs::create_dir_all(parent)?;
    let temp = tempfile::tempdir_in(parent)?;
    let dir = temp.path();
    fs::write(dir.join("stage1.deck"), cards)?;
    fs::copy(stage2, dir.join("stage2.bin"))?;
    fs::copy(nucleus, dir.join("nucleus.elf"))?;
    fs::write(dir.join("ipl.parm"), parm)?;
    let mut control = String::from(
        "ZXF00 3390-2 * stage1.deck
SYSVTOC VTOC TRK 13
",
    );
    dataset(
        &mut control,
        STAGE2_DATASET,
        "stage2.bin",
        tracks(stage2_size).max(5),
        BLOCK_BYTES,
    );
    dataset(
        &mut control,
        NUCLEUS_DATASET,
        "nucleus.elf",
        tracks(nucleus_size).max(400),
        BLOCK_BYTES,
    );
    dataset(&mut control, PARM_DATASET, "ipl.parm", 1, BLOCK_BYTES);
    for (index, (name, source)) in modules.iter().enumerate() {
        let file = format!("module-{index}.bin");
        let size = input_size(source)?;
        fs::copy(source, dir.join(&file))?;
        dataset(&mut control, name, &file, tracks(size), 1);
    }
    fs::write(dir.join("sysres.conf"), control)?;
    let mut command = Command::new(dasdload);
    command.current_dir(dir).arg(match compression {
        "none" => "-0",
        "bz2" => "-bz2",
        _ => "-z",
    });
    if lfs {
        command.arg("-lfs");
    }
    command
        .args(["sysres.conf", "sysres.cckd"])
        .arg(msg_level.to_string());
    let status = command.status().context("launch dasdload")?;
    ensure!(status.success(), "dasdload exited with {status}");
    fs::rename(dir.join("sysres.cckd"), out)?;
    Ok(())
}

fn input_size(path: &Path) -> Result<u64> {
    let metadata = fs::metadata(path).with_context(|| format!("read {}", path.display()))?;
    let size = metadata.len();
    ensure!(
        metadata.is_file() && (1..=i32::MAX as u64).contains(&size),
        "{} must be a nonempty file within the dasdload size limit",
        path.display()
    );
    Ok(size)
}

fn copy_input(source: &Path, destination: &Path, expected: u64) -> Result<()> {
    let actual =
        fs::copy(source, destination).with_context(|| format!("stage {}", source.display()))?;
    ensure!(
        actual == expected,
        "{} changed size during packaging",
        source.display()
    );
    Ok(())
}

fn parse_module(value: &str) -> Result<Module> {
    let (dataset, file) = value.split_once('=').context("expected DATASET=FILE")?;
    let valid = !dataset.is_empty()
        && dataset.len() <= 44
        && dataset.split('.').all(|part| {
            (1..=8).contains(&part.len())
                && part.as_bytes()[0].is_ascii_uppercase()
                && part
                    .bytes()
                    .all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit())
        });
    ensure!(
        valid && !file.is_empty(),
        "invalid module dataset or filename"
    );
    ensure!(
        ![STAGE2_DATASET, NUCLEUS_DATASET, PARM_DATASET, "SYSVTOC"].contains(&dataset),
        "{dataset} is reserved for IPL"
    );
    Ok(Module {
        dataset: dataset.into(),
        file: file.into(),
    })
}

fn command_line(parmfile: &str, modules: &[Module]) -> Result<String> {
    let line = parmfile.split('\n').next().unwrap_or_default();
    let line = line.strip_suffix('\r').unwrap_or(line);
    ensure!(
        line.bytes()
            .all(|byte| byte == b'\t' || (0x20..=0x7e).contains(&byte)),
        "IPL parmfile first line contains a nonprinting or non-ASCII byte"
    );
    ensure!(modules.len() <= MODULE_LIMIT, "too many IPL modules");
    let mut supplied = BTreeSet::new();
    for module in modules {
        ensure!(
            supplied.insert(module.dataset.as_str()),
            "duplicate IPL module {}",
            module.dataset
        );
    }
    let mut listed = BTreeSet::new();
    for dataset in line
        .split_ascii_whitespace()
        .filter_map(|arg| arg.strip_prefix("sysmodule="))
        .flat_map(|names| names.split(','))
    {
        ensure!(
            supplied.contains(dataset),
            "parmfile requests missing IPL module {dataset}"
        );
        ensure!(
            listed.insert(dataset),
            "parmfile lists {dataset} more than once"
        );
    }
    let mut result = line.trim_end_matches([' ', '\t']).to_owned();
    for module in modules
        .iter()
        .filter(|module| !listed.contains(module.dataset.as_str()))
    {
        if !result.is_empty() {
            result.push(' ');
        }
        write!(result, "sysmodule={}", module.dataset)?;
    }
    ensure!(
        result.len() <= COMMAND_LINE_BYTES,
        "IPL parmfile first line exceeds {COMMAND_LINE_BYTES} bytes"
    );
    result.push('\n');
    Ok(result)
}

fn tracks(bytes: u64) -> u64 {
    (bytes.div_ceil(BLOCK_BYTES) + 1).div_ceil(BLOCKS_PER_TRACK)
}

fn dataset(control: &mut String, name: &str, input: &str, tracks: u64, lrecl: u64) {
    writeln!(
        control,
        "{name} SEQ {input} TRK {tracks} 0 0 PS FB {lrecl} {BLOCK_BYTES} 0"
    )
    .expect("write to String");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adds_module_once_and_checks_the_effective_first_line() {
        let module = parse_module("ZXF.INIT=root.elf").unwrap();
        let modules = &[module];
        assert_eq!(
            command_line("log=info\r\nignored", modules).unwrap(),
            "log=info sysmodule=ZXF.INIT\n"
        );
        assert_eq!(
            command_line("sysmodule=ZXF.INIT\n", modules).unwrap(),
            "sysmodule=ZXF.INIT\n"
        );
        assert!(command_line("sysmodule=ZXF.INIT,ZXF.INIT", modules).is_err());
        assert!(command_line("sysmodule=EXTRA.FILE", modules).is_err());
        assert!(command_line(&"x".repeat(COMMAND_LINE_BYTES), modules).is_err());
    }

    #[test]
    fn allocates_a_track_for_eof_after_a_full_track() {
        let full = BLOCKS_PER_TRACK * BLOCK_BYTES;
        assert_eq!(tracks(full - BLOCK_BYTES), 1);
        assert_eq!(tracks(full), 2);
    }
}
