use anyhow::{Context, Result, bail};
use std::path::PathBuf;
use std::process::Command;

pub fn find_in_path(bin: &str) -> Option<PathBuf> {
    which::which(bin).ok()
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
