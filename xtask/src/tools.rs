use anyhow::{Context, Result, bail};
use std::path::{Path, PathBuf};
use std::process::Command;

fn check_executable(path: &Path) -> Option<PathBuf> {
    if path.is_file() {
        return Some(path.to_path_buf());
    }
    #[cfg(windows)]
    {
        let pathext = std::env::var_os("PATHEXT")
            .unwrap_or_else(|| ".COM;.EXE;.BAT;.CMD".into());
        for ext in pathext.to_string_lossy().split(';').filter(|s| !s.is_empty()) {
            let mut candidate = path.as_os_str().to_os_string();
            candidate.push(ext);
            let candidate_path = PathBuf::from(candidate);
            if candidate_path.is_file() {
                return Some(candidate_path);
            }
        }
    }
    None
}

pub fn find_in_path(bin: &str) -> Option<PathBuf> {
    let candidate = Path::new(bin);
    if candidate.components().count() > 1 {
        return check_executable(candidate);
    }
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        if let Some(found) = check_executable(&dir.join(bin)) {
            return Some(found);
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
