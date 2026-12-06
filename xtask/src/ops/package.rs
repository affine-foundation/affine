use crate::cli::{BuildArgs, BuildTarget, PackageArgs};
use crate::config::UserConfig;
use crate::ops::build;
use crate::paths::Paths;
use affine_uf::bootstrap::{ROOT_SIGNATURE_BYTES, SIGNED_ROOT_MAGIC};
use anyhow::{Context, Result, ensure};
use std::{
    fs::{self, File},
    io::{self, Read, Write},
    path::Path,
};

const ROOT_DATASET: &str = "ZXF.INIT";
const ROOT_FILE: &str = "zxf.init";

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
        let (l0, l1) = build::loader_artifacts(paths)?;
        let bin = build::build_nucleus(paths, cfg.nucleus.release)?;
        (bin, l0, l1)
    } else {
        let out = build::run(
            paths,
            &BuildArgs {
                only: BuildTarget::All,
                release: cfg.nucleus.release,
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

#[allow(clippy::too_many_arguments)]
pub(super) fn stage(
    _paths: &Paths,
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
    let deck = dist_dir.join("core.zxfoundationloader00.sys");
    let stage2 = dist_dir.join("core.zxfoundationloader01.sys");
    let nucleus = dist_dir.join(&nucleus_name);
    for (source, destination) in [
        (l0, deck.as_path()),
        (l1, stage2.as_path()),
        (nucleus_bin, nucleus.as_path()),
    ] {
        if destination.exists() && source.canonicalize()? == destination.canonicalize()? {
            continue;
        }
        fs::copy(source, destination)?;
    }

    // 2. Stage the emulator configuration and ZXFL parmfile.
    std::fs::write(dist_dir.join("hercules.cnf"), hercules_config)?;
    fs::write(dist_dir.join("affine.parm"), parmfile)?;
    let root_file = dist_dir.join(ROOT_FILE);
    if let Some(root) = &root {
        stage_root(root, &root_file)?;
    }
    let modules = root
        .as_ref()
        .map(|_| vec![(ROOT_DATASET.to_string(), root_file.clone())])
        .unwrap_or_default();
    crate::ops::test::media::package_files(
        &deck,
        &stage2,
        &nucleus,
        &dist_dir.join("affine.parm"),
        &modules,
        &dist_dir.join(&cfg.dasd.image_name),
        &cfg.dasd.dasdload()?,
        &cfg.dasd.compression,
        cfg.dasd.lfs,
        cfg.dasd.msg_level,
    )
}

fn stage_root(root: &RootFiles<'_>, destination: &Path) -> Result<()> {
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
    Ok(())
}
