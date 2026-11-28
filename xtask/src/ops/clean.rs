use crate::cli::CleanArgs;
use crate::paths::Paths;
use crate::tools::run_checked;
use anyhow::Result;
use std::process::Command;

pub fn run(paths: &Paths, args: &CleanArgs) -> Result<()> {
    let mut cargo_clean = Command::new("cargo");
    cargo_clean
        .current_dir(&paths.nucleus_dir)
        .arg("clean")
        .arg("--manifest-path")
        .arg(paths.nucleus_dir.join("Cargo.toml"));
    run_checked(&mut cargo_clean, "cargo clean nucleus")?;

    if args.cache {
        if paths.cache_dir.exists() {
            std::fs::remove_dir_all(&paths.cache_dir)?;
        }
    } else {
        for dir in [&paths.zxfl_build_dir, &paths.dist_dir] {
            if dir.exists() {
                std::fs::remove_dir_all(dir)?;
            }
        }
    }

    if args.deps && paths.repo_root.join("deps").exists() {
        std::fs::remove_dir_all(paths.repo_root.join("deps"))?;
    }
    Ok(())
}
