use crate::config::UserConfig;
use crate::paths::Paths;
use crate::tools::run_checked;
use anyhow::Result;
use anyhow::bail;
use std::process::Command;

pub fn run(paths: &Paths) -> Result<()> {
    let cfg = UserConfig::load_or_default(&paths.config_file)?;
    if !paths.dist_dir.join("hercules.cnf").exists() {
        bail!("hercules.cnf not found in dist/ (run `cargo xtask package` first)");
    }

    let mut cmd = Command::new(cfg.dasd.hercules()?);
    cmd.current_dir(&paths.dist_dir)
        .args(["-f", "hercules.cnf"]);
    run_checked(&mut cmd, "hercules")
}
