use crate::cli::BootstrapArgs;
use crate::config::{DepsManifest, UserConfig};
use crate::paths::Paths;
use crate::tools::{detect_compilers, find_in_path, run_checked};
use anyhow::{Result, bail};
use std::io::{self, IsTerminal, Write};
use std::process::Command;

pub fn run(paths: &Paths, args: &BootstrapArgs) -> Result<()> {
    paths.ensure_cache_dirs()?;

    for required in ["git", "cmake"] {
        if find_in_path(required).is_none() {
            bail!("required host tool `{required}` not found in PATH");
        }
    }

    fetch_affine_tools(paths, args.update)?;

    let mut cfg = UserConfig::load_or_default(&paths.config_file)?;
    if let Some(p) = find_in_path("dasdload") {
        cfg.dasd.dasdload_path = p.display().to_string();
    }
    if let Some(p) = find_in_path("hercules") {
        cfg.dasd.hercules_path = p.display().to_string();
    }
    if cfg.docs.sphinx_path == "sphinx-build"
        && let Some(path) = find_in_path("sphinx-build")
    {
        cfg.docs.sphinx_path = path.canonicalize()?.display().to_string();
    }
    if find_in_path("ninja").is_none() && find_in_path("make").is_some() {
        cfg.toolchain.generator = "Unix Makefiles".into();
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

fn fetch_affine_tools(paths: &Paths, update: bool) -> Result<()> {
    let manifest = DepsManifest::load(&paths.deps_manifest)?;
    let dest = &paths.affine_tools_dir;

    if !dest.join(".git").exists() {
        crate::paths::ensure_parent_dir(dest)?;
        let mut cmd = Command::new("git");
        cmd.arg("clone");
        if let Some(branch) = &manifest.affine_tools.branch {
            cmd.args(["--branch", branch]);
        }
        cmd.arg(&manifest.affine_tools.url).arg(dest);
        run_checked(&mut cmd, "git clone affine-tools")?;

        if let Some(rev) = &manifest.affine_tools.rev {
            let mut co = Command::new("git");
            co.arg("-C").arg(dest).args(["checkout", rev]);
            run_checked(&mut co, "git checkout rev")?;
        }
    } else if update {
        let mut fetch = Command::new("git");
        fetch.arg("-C").arg(dest).args(["fetch", "--all", "--tags"]);
        run_checked(&mut fetch, "git fetch affine-tools")?;
    } else {
        eprintln!("Using existing {} (pass --update to fetch)", dest.display());
    }

    let mut sub = Command::new("git");
    sub.arg("-C")
        .arg(dest)
        .args(["submodule", "update", "--init", "--recursive"]);
    run_checked(&mut sub, "git submodule update")?;
    Ok(())
}

pub fn prompt_user(cfg: &mut UserConfig) -> Result<()> {
    let detected = detect_compilers();
    if !detected.is_empty() {
        println!("Detected compilers:");
        for (i, (fam, cc, _, pfx)) in detected.iter().enumerate() {
            let label = if pfx.is_empty() {
                (*cc).to_string()
            } else {
                format!("{pfx}-{cc}")
            };
            println!("  [{}] {label} (family: {fam})", i + 1);
        }
        let choice = prompt("Select compiler number (or Enter to keep current)", "")?;
        if let Ok(idx) = choice.parse::<usize>() {
            if let Some(&(fam, cc, cxx, pfx)) = detected.get(idx.saturating_sub(1)) {
                cfg.toolchain.family = fam.into();
                cfg.toolchain.cc = cc.into();
                cfg.toolchain.cxx = cxx.into();
                cfg.toolchain.prefix = pfx.into();
            }
        }
    }

    cfg.toolchain.version = prompt("Compiler version suffix (e.g. 17)", &cfg.toolchain.version)?;
    cfg.zxfl.march = prompt("Target -march (z13/z14/z15/z16)", &cfg.zxfl.march)?;
    cfg.zxfl.opt = prompt("ZXFL opt level (0/1/2/3/s/z)", &cfg.zxfl.opt)?;
    cfg.zxfl.dasd_serial = prompt("DASD serial", &cfg.zxfl.dasd_serial)?;
    cfg.dasd.dasdload_path = prompt("dasdload executable path", &cfg.dasd.dasdload_path)?;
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
