use crate::cli::{BuildArgs, BuildTarget, PackageArgs};
use crate::config::UserConfig;
use crate::ops::build;
use crate::ops::test::development_parmfile;
use crate::paths::Paths;
use affine_uf::bootstrap::{ROOT_SIGNATURE_BYTES, SIGNED_ROOT_MAGIC};
use anyhow::{Context, Result, bail, ensure};
use std::{
    fs::{self, File},
    io::{self, Read, Write},
    path::Path,
    process::Command,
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
    if args.development && std::env::var_os("AFFINE_ROOT_PUBLIC_KEY").is_some() {
        bail!("--development cannot be used when AFFINE_ROOT_PUBLIC_KEY is configured");
    }
    if args.root_image.is_some() && !args.development {
        if args.root_key.is_none() && args.root_signature.is_none() {
            bail!(
                "a root image requires --root-key or --root-signature, or explicit --development"
            );
        }
        if args.root_signature.is_some()
            && args.root_key.is_none()
            && std::env::var_os("AFFINE_ROOT_PUBLIC_KEY").is_none()
        {
            bail!("--root-signature requires AFFINE_ROOT_PUBLIC_KEY or --root-key");
        }
    }

    let (mut nucleus_bin, l0, l1) = if args.no_build {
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

    let generated_signature = if let (Some(image), Some(private)) =
        (args.root_image.as_deref(), args.root_key.as_deref())
    {
        let signing_files = tempfile::tempdir()?;
        let public = signing_files.path().join("root-public.key");
        let signature = signing_files.path().join("root.sig");
        derive_public_key(private, &public)?;
        sign_root_image(private, image, &signature)?;
        nucleus_bin = build::build_verified_nucleus(paths, &public)?;
        Some((signing_files, signature))
    } else {
        None
    };

    let (config, mut parmfile) = profile(
        fs::read_to_string(paths.scripts_dir.join("hercules.cnf"))?,
        fs::read_to_string(paths.scripts_dir.join("affine.parm"))?,
        &cfg,
    )?;
    if args.development {
        parmfile = development_parmfile(&parmfile);
    }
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
            signature: generated_signature
                .as_ref()
                .map(|(_, signature)| signature.as_path())
                .or(args.root_signature.as_deref()),
        }),
    )
}

fn run_openssl(command: &mut Command, action: &str) -> Result<()> {
    let status = command
        .status()
        .with_context(|| format!("run OpenSSL to {action}"))?;
    ensure!(status.success(), "OpenSSL failed to {action}");
    Ok(())
}

fn derive_public_key(private: &Path, output: &Path) -> Result<()> {
    let der = output.with_extension("der");
    run_openssl(
        Command::new("openssl")
            .args(["pkey", "-pubout", "-outform", "DER", "-in"])
            .arg(private)
            .arg("-out")
            .arg(&der),
        "export the root public key",
    )?;
    let bytes = fs::read(&der)?;
    const PREFIX: &[u8] = &[
        0x30, 0x2a, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x03, 0x21, 0x00,
    ];
    let key = bytes
        .strip_prefix(PREFIX)
        .filter(|key| key.len() == 32)
        .context("OpenSSL did not export a raw Ed25519 public key")?;
    fs::write(output, key)?;
    Ok(())
}

fn sign_root_image(private: &Path, image: &Path, output: &Path) -> Result<()> {
    run_openssl(
        Command::new("openssl")
            .args(["pkeyutl", "-sign", "-rawin", "-inkey"])
            .arg(private)
            .arg("-in")
            .arg(image)
            .arg("-out")
            .arg(output),
        "sign the exact root ELF",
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
