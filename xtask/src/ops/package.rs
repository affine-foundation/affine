use crate::cli::{BuildArgs, BuildTarget, PackageArgs};
use crate::config::UserConfig;
use crate::ops::build;
use crate::paths::Paths;
use crate::tools::{find_in_path, run_checked};
use affine_abi::bootstrap::{ROOT_SIGNATURE_BYTES, SIGNED_ROOT_MAGIC};
use anyhow::{Context, Result, bail, ensure};
use std::{
    fs::{self, File},
    io::{self, Read, Write},
    path::Path,
    process::Command,
};

const ROOT_DATASET: &str = "ZXF.INIT";
const ROOT_FILE: &str = "zxf.init";
const ZXFL_CMDLINE_BYTES: usize = 511;
const DASD_BLOCK_BYTES: u64 = 4096;
const DASD_BLOCKS_PER_TRACK: u64 = 12;

pub(super) struct RootFiles<'a> {
    pub image: &'a Path,
    pub signature: Option<&'a Path>,
}

pub fn run(paths: &Paths, args: &PackageArgs) -> Result<()> {
    run_with_profile(paths, args, &paths.dist_dir, |config, parmfile, _| {
        Ok((config, parmfile))
    })
}

pub(super) fn run_with_profile(
    paths: &Paths,
    args: &PackageArgs,
    directory: &std::path::Path,
    profile: impl FnOnce(String, String, &UserConfig) -> Result<(String, String)>,
) -> Result<()> {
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

    let (config, parmfile) = profile(
        fs::read_to_string(paths.scripts_dir.join("hercules.cnf"))?,
        fs::read_to_string(paths.scripts_dir.join("affine.parm"))?,
        &cfg,
    )?;
    stage(
        paths,
        &cfg,
        directory,
        &nucleus_bin,
        &l0,
        &l1,
        &config,
        &parmfile,
        args.root_image.as_deref().map(|image| RootFiles {
            image,
            signature: args.root_signature.as_deref(),
        }),
    )
}

pub(super) fn stage(
    paths: &Paths,
    cfg: &UserConfig,
    dist_dir: &std::path::Path,
    nucleus_bin: &std::path::Path,
    l0: &std::path::Path,
    l1: &std::path::Path,
    hercules_config: &str,
    parmfile: &str,
    root: Option<RootFiles<'_>>,
) -> Result<()> {
    std::fs::create_dir_all(dist_dir)?;
    let nucleus_name = nucleus_bin
        .file_name()
        .context("nucleus path has no filename")?
        .to_string_lossy()
        .to_string();

    // 1. Copy binaries into dist/
    std::fs::copy(l0, dist_dir.join("core.zxfoundationloader00.sys"))?;
    std::fs::copy(l1, dist_dir.join("core.zxfoundationloader01.sys"))?;
    std::fs::copy(nucleus_bin, dist_dir.join(&nucleus_name))?;

    // 2. Stage the emulator configuration and ZXFL parmfile.
    std::fs::write(dist_dir.join("hercules.cnf"), hercules_config)?;
    let root_tracks = if let Some(root) = root {
        fs::write(dist_dir.join("affine.parm"), with_root_module(parmfile)?)?;
        let size = stage_root(root, &dist_dir.join(ROOT_FILE))?;
        // Allow a separate record for the end-of-file marker.
        Some((size.div_ceil(DASD_BLOCK_BYTES) + 1).div_ceil(DASD_BLOCKS_PER_TRACK))
    } else {
        fs::write(dist_dir.join("affine.parm"), parmfile)
            .context("failed to stage the ZXFL parmfile")?;
        None
    };

    // 3. Render sysres.conf into dist/
    let src_sysres = paths.scripts_dir.join("sysres.conf");
    let sysres_raw = std::fs::read_to_string(&src_sysres)
        .with_context(|| format!("failed to read {}", src_sysres.display()))?;
    let mut sysres_rendered = sysres_raw.replace("${AFFINE_IMAGE_NAME}", &nucleus_name);
    if let Some(tracks) = root_tracks {
        // A one-byte logical record keeps the last block's exact length.
        sysres_rendered.push_str(&format!(
            "\n{ROOT_DATASET} SEQ {ROOT_FILE} TRK {tracks} 0 0 PS FB 1 {DASD_BLOCK_BYTES} 0\n"
        ));
    }
    std::fs::write(dist_dir.join("sysres.conf"), sysres_rendered)?;

    // 4. Run dasdload inside dist/
    if find_in_path(&cfg.dasd.dasdload_path).is_none() {
        bail!("dasdload executable `{}` not found", cfg.dasd.dasdload_path);
    }

    let output_image = dist_dir.join(&cfg.dasd.image_name);
    if output_image.exists() {
        std::fs::remove_file(&output_image)
            .with_context(|| format!("failed to remove existing {}", output_image.display()))?;
    }

    let mut cmd = Command::new(&cfg.dasd.dasdload_path);
    cmd.current_dir(dist_dir);
    match cfg.dasd.compression.as_str() {
        "none" => {
            cmd.arg("-0");
        }
        "z" => {
            cmd.arg("-z");
        }
        "bz2" => {
            cmd.arg("-bz2");
        }
        _ => {}
    }
    if cfg.dasd.lfs {
        cmd.arg("-lfs");
    }
    cmd.arg("sysres.conf")
        .arg(&cfg.dasd.image_name)
        .arg(cfg.dasd.msg_level.to_string());

    run_checked(&mut cmd, "dasdload")?;
    eprintln!("Packaged {} in {}", cfg.dasd.image_name, dist_dir.display());
    Ok(())
}

fn stage_root(root: RootFiles<'_>, destination: &Path) -> Result<u64> {
    let mut image = File::open(root.image)
        .with_context(|| format!("open root ELF {}", root.image.display()))?;
    let size = image.metadata()?.len();
    ensure!(size != 0, "root image is empty");
    let prefix_bytes =
        root.signature
            .map_or(0, |_| SIGNED_ROOT_MAGIC.len() + ROOT_SIGNATURE_BYTES) as u64;
    ensure!(
        size <= i32::MAX as u64 - prefix_bytes,
        "root image exceeds the dasdload sequential file size limit"
    );
    let signature = root
        .signature
        .map(|path| -> Result<_> {
            let mut file = File::open(path)
                .with_context(|| format!("open root signature {}", path.display()))?;
            let mut bytes = [0; ROOT_SIGNATURE_BYTES];
            file.read_exact(&mut bytes)
                .context("root signature must contain 64 bytes")?;
            ensure!(
                file.read(&mut [0])? == 0,
                "root signature must contain 64 bytes"
            );
            Ok(bytes)
        })
        .transpose()?;
    let directory = destination
        .parent()
        .context("root dataset has no staging directory")?;
    if destination.exists() {
        ensure!(
            destination.canonicalize()? != root.image.canonicalize()?,
            "use a root ELF outside the ZXF.INIT staging path"
        );
    }
    let mut output = tempfile::NamedTempFile::new_in(directory)?;
    if let Some(signature) = signature {
        output.write_all(SIGNED_ROOT_MAGIC)?;
        output.write_all(&signature)?;
    }
    let copied = io::copy(&mut image, &mut output)?;
    ensure!(copied == size, "root image size changed during packaging");
    output
        .persist(destination)
        .with_context(|| format!("stage {}", destination.display()))?;
    Ok(copied + prefix_bytes)
}

fn with_root_module(parmfile: &str) -> Result<String> {
    let (first_line, remainder) = parmfile.split_once('\n').unwrap_or((parmfile, ""));
    let first_line = first_line.strip_suffix('\r').unwrap_or(first_line);
    if first_line.contains(['\0', '\r']) {
        bail!("affine.parm first line contains an embedded ZXFL terminator");
    }
    let first_line = first_line.trim_end_matches([' ', '\t']);
    let staged = first_line
        .split([' ', '\t'])
        .filter_map(|arg| arg.strip_prefix("sysmodule="))
        .flat_map(|list| list.split(','))
        .filter(|name| *name == ROOT_DATASET)
        .count();
    let mut first = first_line.to_owned();
    match staged {
        0 => {
            if !first.is_empty() {
                first.push(' ');
            }
            first.push_str("sysmodule=");
            first.push_str(ROOT_DATASET);
        }
        1 => {}
        _ => bail!("affine.parm lists {ROOT_DATASET} more than once"),
    }
    if first.len() > ZXFL_CMDLINE_BYTES {
        bail!("affine.parm first line exceeds the ZXFL {ZXFL_CMDLINE_BYTES}-byte limit");
    }
    Ok(format!("{first}\n{remainder}"))
}
