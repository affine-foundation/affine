use crate::cli::{BuildArgs, BuildTarget, PackageArgs};
use crate::config::UserConfig;
use crate::ops::build;
use crate::paths::Paths;
use crate::tools::{find_in_path, run_checked};
use anyhow::{bail, Context, Result};
use std::process::Command;

pub fn run(paths: &Paths, args: &PackageArgs) -> Result<()> {
    paths.ensure_cache_dirs()?;
    let mut cfg = UserConfig::load_or_default(&paths.config_file)?;
    if args.release {
        cfg.nucleus.release = true;
    }
    args.overrides.apply_to(&mut cfg);
    cfg.validate()?;

    let (nucleus_bin, l0, l1) = if args.no_build {
        let l0 = build::find_artifact(&paths.zxfl_build_dir, "core.zxfoundationloader00.sys")?;
        let l1 = build::find_artifact(&paths.zxfl_build_dir, "core.zxfoundationloader01.sys")?;
        let bin = build::build_nucleus(paths, cfg.nucleus.release)?;
        (bin, l0, l1)
    } else {
        let out = build::run(
            paths,
            &BuildArgs {
                only: BuildTarget::All,
                release: cfg.nucleus.release,
                reconfigure: false,
                overrides: args.overrides.clone(),
            },
        )?;
        (
            out.nucleus_bin.context("missing nucleus binary")?,
            out.loader00.context("missing loader00")?,
            out.loader01.context("missing loader01")?,
        )
    };

    let nucleus_name = nucleus_bin
        .file_name()
        .context("nucleus path has no filename")?
        .to_string_lossy()
        .to_string();

    // 1. Copy binaries into dist/
    std::fs::copy(&l0, paths.dist_dir.join("core.zxfoundationloader00.sys"))?;
    std::fs::copy(&l1, paths.dist_dir.join("core.zxfoundationloader01.sys"))?;
    std::fs::copy(&nucleus_bin, paths.dist_dir.join(&nucleus_name))?;

    // 2. Copy hercules.cnf into dist/
    let src_hercules = paths.scripts_dir.join("hercules.cnf");
    std::fs::copy(&src_hercules, paths.dist_dir.join("hercules.cnf"))
        .with_context(|| format!("failed to copy {}", src_hercules.display()))?;

    // 3. Render sysres.conf into dist/
    let src_sysres = paths.scripts_dir.join("sysres.conf");
    let sysres_raw = std::fs::read_to_string(&src_sysres)
        .with_context(|| format!("failed to read {}", src_sysres.display()))?;
    let sysres_rendered = sysres_raw.replace("${AFFINE_IMAGE_NAME}", &nucleus_name);
    std::fs::write(paths.dist_dir.join("sysres.conf"), sysres_rendered)?;

    // 4. Run dasdload inside dist/
    if find_in_path(&cfg.dasd.dasdload_path).is_none() {
        bail!("dasdload executable `{}` not found", cfg.dasd.dasdload_path);
    }

    let output_image = paths.dist_dir.join(&cfg.dasd.image_name);
    if output_image.exists() {
        std::fs::remove_file(&output_image).with_context(|| {
            format!("failed to remove existing {}", output_image.display())
        })?;
    }

    let mut cmd = Command::new(&cfg.dasd.dasdload_path);
    cmd.current_dir(&paths.dist_dir);
    match cfg.dasd.compression.as_str() {
        "none" => { cmd.arg("-0"); }
        "z" => { cmd.arg("-z"); }
        "bz2" => { cmd.arg("-bz2"); }
        _ => {}
    }
    if cfg.dasd.lfs {
        cmd.arg("-lfs");
    }
    cmd.arg("sysres.conf")
        .arg(&cfg.dasd.image_name)
        .arg(cfg.dasd.msg_level.to_string());

    run_checked(&mut cmd, "dasdload")?;
    eprintln!(
        "Packaged {} in {}",
        cfg.dasd.image_name,
        paths.dist_dir.display()
    );
    Ok(())
}