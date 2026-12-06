use crate::cli::BootstrapArgs;
use crate::config::UserConfig;
use crate::paths::Paths;
use crate::tools::find_in_path;
use anyhow::Result;
use std::io::{self, IsTerminal, Write};

pub fn run(paths: &Paths, args: &BootstrapArgs) -> Result<()> {
    let mut cfg = UserConfig::load_or_default(&paths.config_file)?;
    if cfg.dasd.dasdload_path == "dasdload64"
        && let Some(path) = find_in_path("dasdload64").or_else(|| find_in_path("dasdload"))
    {
        cfg.dasd.dasdload_path = path.display().to_string();
    }
    if cfg.dasd.hercules_path == "hercules"
        && let Some(path) = find_in_path("hercules")
    {
        cfg.dasd.hercules_path = path.display().to_string();
    }
    if cfg.docs.sphinx_path == "sphinx-build"
        && let Some(path) = find_in_path("sphinx-build")
    {
        cfg.docs.sphinx_path = path.display().to_string();
    }
    if !args.non_interactive && io::stdin().is_terminal() {
        prompt_user(&mut cfg)?;
    }

    args.overrides.apply_to(&mut cfg);
    cfg.validate()?;
    cfg.save(&paths.config_file)?;

    eprintln!("Saved configuration to {}", paths.config_file.display());
    Ok(())
}

pub fn prompt_user(cfg: &mut UserConfig) -> Result<()> {
    cfg.dasd.dasdload_path = prompt("dasdload executable path", &cfg.dasd.dasdload_path)?;
    cfg.dasd.hercules_path = prompt("Hercules executable path", &cfg.dasd.hercules_path)?;
    cfg.dasd.compression = prompt("CCKD compression (none/z/bz2)", &cfg.dasd.compression)?;
    cfg.dasd.image_name = prompt("Output CCKD image name", &cfg.dasd.image_name)?;
    Ok(())
}

fn prompt(label: &str, default: &str) -> Result<String> {
    print!("{label} [{default}]: ");
    io::stdout().flush()?;
    let mut line = String::new();
    io::stdin().read_line(&mut line)?;
    let trimmed = line.trim();
    Ok(if trimmed.is_empty() {
        default.to_string()
    } else {
        trimmed.to_string()
    })
}
