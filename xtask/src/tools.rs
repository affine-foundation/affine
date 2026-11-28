use anyhow::{Context, Result, bail};
use std::path::{Path, PathBuf};
use std::process::Command;

pub fn find_in_path(bin: &str) -> Option<PathBuf> {
    let candidate = Path::new(bin);
    if candidate.components().count() > 1 {
        return candidate.exists().then(|| candidate.to_path_buf());
    }
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let full = dir.join(bin);
        if full.is_file() {
            return Some(full);
        }
    }
    None
}

pub fn run_checked(cmd: &mut Command, label: &str) -> Result<()> {
    eprintln!("+ {cmd:?}");
    let status = cmd
        .status()
        .with_context(|| format!("failed to spawn {label}"))?;
    if !status.success() {
        bail!("{label} exited with status {status}");
    }
    Ok(())
}

pub fn detect_compilers() -> Vec<(&'static str, &'static str, &'static str, &'static str)> {
    // (family, cc, cxx, prefix)
    let candidates = [
        ("clang", "clang", "clang++", ""),
        ("gcc", "gcc", "g++", "s390x-linux-gnu"),
        ("gcc", "gcc", "g++", "s390x-elf"),
        ("gcc", "gcc", "g++", ""),
    ];
    candidates
        .into_iter()
        .filter(|(_, cc, _, prefix)| {
            let name = if prefix.is_empty() {
                (*cc).to_string()
            } else {
                format!("{prefix}-{cc}")
            };
            find_in_path(&name).is_some()
        })
        .collect()
}
