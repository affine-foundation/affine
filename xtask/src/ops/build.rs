use crate::cli::{BuildArgs, BuildTarget};
use crate::cmake::generate_zxfl_cmake;
use crate::config::UserConfig;
use crate::paths::Paths;
use crate::tools::run_checked;
use anyhow::{Context, Result, bail, ensure};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

pub(super) const DEFAULT_DEMO_DEVICES: [u16; 2] = [0x001F, 0x0110];

pub struct BuildOutputs {
    pub nucleus_bin: Option<PathBuf>,
    pub loader00: Option<PathBuf>,
    pub loader01: Option<PathBuf>,
}

pub fn run(paths: &Paths, args: &BuildArgs) -> Result<BuildOutputs> {
    paths.ensure_cache_dirs()?;
    let mut cfg = UserConfig::load_or_default(&paths.config_file)?;
    if args.release {
        cfg.nucleus.release = true;
    }
    args.overrides.apply_to(&mut cfg);
    cfg.validate()?;

    let mut out = BuildOutputs {
        nucleus_bin: None,
        loader00: None,
        loader01: None,
    };

    if matches!(args.only, BuildTarget::All | BuildTarget::Nucleus) {
        out.nucleus_bin = Some(build_nucleus(paths, cfg.nucleus.release)?);
    }
    if matches!(args.only, BuildTarget::All | BuildTarget::Zxfl) {
        let (l0, l1) = build_zxfl(paths, &cfg, args.reconfigure)?;
        out.loader00 = Some(l0);
        out.loader01 = Some(l1);
    }

    if matches!(args.only, BuildTarget::Init | BuildTarget::IpcBenchmark) {
        let image = build_init(paths, args.only == BuildTarget::IpcBenchmark)?;
        eprintln!("Root image at {}", image.display());
    }

    if matches!(args.only, BuildTarget::Demo) {
        let image = build_demo(paths, false, DEFAULT_DEMO_DEVICES)?;
        eprintln!("Demo binary at {}", image.display());
    }

    Ok(out)
}

pub fn build_nucleus(paths: &Paths, release: bool) -> Result<PathBuf> {
    build_rust_binary(&paths.nucleus_dir, "affine", release, None, None, &[])
}

pub(super) fn build_verified_nucleus(paths: &Paths, key: &Path) -> Result<PathBuf> {
    build_rust_binary(
        &paths.nucleus_dir,
        "affine",
        true,
        None,
        Some(&paths.cache_dir.join("root-authentication-target")),
        &[("AFFINE_ROOT_PUBLIC_KEY", key)],
    )
}

pub fn build_init(paths: &Paths, benchmark: bool) -> Result<PathBuf> {
    let target = paths.cache_dir.join("ipc-benchmark-target");
    build_init_with_feature(paths, benchmark.then_some(("ipc-benchmark", &target)))
}

pub(super) fn build_css_stress_init(paths: &Paths) -> Result<PathBuf> {
    let target = paths.cache_dir.join("css-stress-target");
    build_init_with_feature(paths, Some(("css-stress", &target)))
}

fn build_init_with_feature(paths: &Paths, feature: Option<(&str, &Path)>) -> Result<PathBuf> {
    let directory = paths.repo_root.join("user/init");
    let (feature, target) = feature.unzip();
    let child = build_rust_binary(&directory, "affine-child", true, feature, target, &[])?;
    let dasd = build_rust_binary(&directory, "affine-dasd", true, feature, target, &[])?;
    build_rust_binary(
        &directory,
        "affine-init",
        true,
        feature,
        target,
        &[("AFFINE_CHILD_IMAGE", &child), ("AFFINE_DASD_IMAGE", &dasd)],
    )
}

pub fn build_ipl_tests(paths: &Paths) -> Result<PathBuf> {
    let target_dir = paths.cache_dir.join("ipl-test-target");
    build_rust_binary(
        &paths.nucleus_dir,
        "affine",
        true,
        Some("ipl-tests"),
        Some(&target_dir),
        &[],
    )
}

pub(super) fn build_demo(paths: &Paths, recovery_test: bool, devices: [u16; 2]) -> Result<PathBuf> {
    let storage = build_rust_binary(
        &paths.repo_root.join("user/init"),
        "affine-dasd",
        true,
        None,
        None,
        &[],
    )?;
    let feature = recovery_test.then_some("recovery-test");
    with_demo_environment(
        paths,
        devices,
        feature,
        None,
        &storage,
        |directory, environment| {
            build_rust_binary(directory, "affine-demo", true, feature, None, environment)
        },
    )
}

pub(super) fn with_demo_environment<T>(
    paths: &Paths,
    devices: [u16; 2],
    feature: Option<&str>,
    target: Option<&Path>,
    storage: &Path,
    run: impl FnOnce(&Path, &[(&str, &Path)]) -> Result<T>,
) -> Result<T> {
    let metadata = tempfile::tempdir()?;
    let profile = metadata.path().join("devices");
    let [console, disk] = devices.map(u16::to_be_bytes);
    fs::write(&profile, [console[0], console[1], disk[0], disk[1]])?;

    let manifest_path = paths.nucleus_dir.join("Cargo.toml");
    let manifest = fs::read_to_string(&manifest_path)?.parse::<toml::Table>()?;
    let version = manifest
        .get("package")
        .and_then(|package| package.get("version"))
        .and_then(toml::Value::as_str)
        .context("the kernel package has no version")?;
    ensure!(
        version.len() <= 20
            && version
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b".-+".contains(&byte)),
        "the kernel package version does not fit the demo label"
    );
    let kernel_version = metadata.path().join("kernel-version");
    fs::write(&kernel_version, version)?;

    let directory = paths.repo_root.join("user/demo");
    let terminal = build_rust_binary(
        &directory,
        "affine-terminal",
        true,
        feature,
        target,
        &[("AFFINE_DEMO_KERNEL_VERSION", &kernel_version)],
    )?;
    run(
        &directory,
        &[
            ("AFFINE_TERMINAL_IMAGE", &terminal),
            ("AFFINE_DASD_IMAGE", storage),
            ("AFFINE_DEMO_KERNEL_VERSION", &kernel_version),
            ("AFFINE_DEMO_DEVICES", &profile),
        ],
    )
}

pub(super) fn build_rust_binary(
    directory: &Path,
    name: &str,
    release: bool,
    feature: Option<&str>,
    target_dir: Option<&Path>,
    environment: &[(&str, &Path)],
) -> Result<PathBuf> {
    let mut cmd = Command::new("cargo");
    cmd.current_dir(directory)
        .args([
            "build",
            "--bin",
            name,
            "--message-format=json-render-diagnostics",
        ])
        .stdout(Stdio::piped());
    if release {
        cmd.arg("--release");
    }
    if let Some(feature) = feature {
        cmd.args(["--features", feature]);
    }
    if let Some(target_dir) = target_dir {
        cmd.arg("--target-dir").arg(target_dir);
    }

    if name == "affine"
        && !environment.iter().any(|(name, _)| *name == "AFFINE_ROOT_PUBLIC_KEY")
        && let Some(path) = std::env::var_os("AFFINE_ROOT_PUBLIC_KEY")
    {
        let path = PathBuf::from(path);
        let key = path
            .canonicalize()
            .with_context(|| format!("resolve root public key {}", path.display()))?;
        cmd.env("AFFINE_ROOT_PUBLIC_KEY", key);
    }
    cmd.envs(environment.iter().copied());

    eprintln!("+ {cmd:?}");
    let output = cmd
        .output()
        .with_context(|| format!("failed to run cargo build for {name}"))?;
    eprint!("{}", String::from_utf8_lossy(&output.stderr));
    let stdout = String::from_utf8_lossy(&output.stdout);
    let mut artifact: Option<PathBuf> = None;
    for line in stdout.lines() {
        let Ok(val) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        if let Some(rendered) = val
            .pointer("/message/rendered")
            .and_then(|value| value.as_str())
        {
            eprint!("{rendered}");
        }
        let is_binary = val.get("reason").and_then(|r| r.as_str()) == Some("compiler-artifact")
            && val.pointer("/target/name").and_then(|n| n.as_str()) == Some(name)
            && val
                .pointer("/target/kind")
                .and_then(|k| k.as_array())
                .is_some_and(|kinds| kinds.iter().any(|k| k.as_str() == Some("bin")));

        if is_binary {
            if let Some(exe) = val.get("executable").and_then(|e| e.as_str()) {
                artifact = Some(PathBuf::from(exe));
            }
        }
    }

    if !output.status.success() {
        bail!("cargo build for {name} failed ({})", output.status);
    }
    artifact.with_context(|| format!("could not determine cargo output path for {name}"))
}

pub fn build_zxfl(
    paths: &Paths,
    cfg: &UserConfig,
    force_reconfigure: bool,
) -> Result<(PathBuf, PathBuf)> {
    if !paths.zxfl_src_dir.join("CMakeLists.txt").exists() {
        bail!(
            "ZXFL not found at {} (run `cargo xtask bootstrap` first)",
            paths.zxfl_src_dir.display()
        );
    }

    let generated = generate_zxfl_cmake(cfg, &paths.zxfl_build_dir)?;
    let cmake_cache = paths.zxfl_build_dir.join("CMakeCache.txt");

    if force_reconfigure || generated.changed || !cmake_cache.exists() {
        let mut cmd = Command::new("cmake");
        cmd.arg("-S")
            .arg(&paths.zxfl_src_dir)
            .arg("-B")
            .arg(&paths.zxfl_build_dir)
            .arg(format!(
                "-DZX_TOOLCHAIN_FILE={}",
                generated.toolchain_file.display()
            ))
            .arg(format!(
                "-DZX_CONFIG_FILE={}",
                generated.config_file.display()
            ))
            .arg("-G")
            .arg(&cfg.toolchain.generator);
        run_checked(&mut cmd, "cmake configure zxfl")?;
    }

    let mut build_cmd = Command::new("cmake");
    build_cmd
        .arg("--build")
        .arg(&paths.zxfl_build_dir)
        .arg("--parallel");
    run_checked(&mut build_cmd, "cmake build zxfl")?;

    let l0 = find_artifact(&paths.zxfl_build_dir, "core.zxfoundationloader00.sys")?;
    let l1 = find_artifact(&paths.zxfl_build_dir, "core.zxfoundationloader01.sys")?;
    Ok((l0, l1))
}

pub fn find_artifact(root: &Path, filename: &str) -> Result<PathBuf> {
    let direct = root.join(filename);
    if direct.is_file() {
        return Ok(direct);
    }
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir)? {
            let p = entry?.path();
            if p.is_dir() {
                stack.push(p);
            } else if p.file_name().and_then(|n| n.to_str()) == Some(filename) {
                return Ok(p);
            }
        }
    }
    bail!(
        "expected artifact `{filename}` not found under {}",
        root.display()
    )
}
