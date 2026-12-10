mod css;
mod ctc;
mod machine_check;
pub(crate) mod media;
mod root;

use crate::{
    cli::TestArgs,
    config::UserConfig,
    ops::{
        build,
        package::{self, RootFiles},
    },
    paths::Paths,
    tools::{find_in_path, run_checked},
};
use anyhow::{Context, Result, bail, ensure};
use std::{
    fs::{self, File},
    path::Path,
    process::{Child, ChildStdin, Command, Stdio},
    thread,
    time::{Duration, Instant},
};

const DASD_FIXTURE: &str = "affine-eckd.cckd";
const DEVELOPMENT_OPTION: &str = "afn.sys.execution.development";

pub fn run(paths: &Paths, args: &TestArgs) -> Result<()> {
    paths.ensure_cache_dirs()?;
    let cfg = UserConfig::load_or_default(&paths.config_file)?;
    cfg.validate()?;
    let (l0, l1) = build::build_ipl(paths, &cfg)?;
    let test_dir = paths
        .cache_dir
        .join("ipl-tests")
        .join(args.cpus.to_string());
    let config = fs::read_to_string(paths.scripts_dir.join("hercules.cnf"))?;
    let config = test_config(&config, &cfg.dasd.image_name, args.cpus);
    let parmfile = fs::read_to_string(paths.scripts_dir.join("affine.parm"))?;
    let timeout = Duration::from_secs(args.timeout_seconds);

    let fixture = root::Fixture {
        paths,
        cfg: &cfg,
        config: &config,
        parmfile: &parmfile,
        loaders: [&l0, &l1],
        timeout,
    };
    if args.root_authentication {
        return root::authenticate(&fixture, &test_dir.join("root-authentication"), args.cpus);
    }
    let nucleus = build::build_ipl_tests(paths)?;
    package::stage(
        paths,
        &cfg,
        &test_dir,
        &nucleus,
        &l0,
        &l1,
        &config,
        &parmfile,
        args.root_image.as_deref().map(|image| RootFiles {
            image,
            signature: None,
        }),
    )?;
    let passed = format!("AFNSYTS002I IPL TESTS PASSED ON {} CPUS", args.cpus);
    run_ipl(&cfg, &test_dir, timeout, |console, _| {
        ensure!(!console.contains("AFNSYTS003E"), "nucleus IPL suite failed");
        if !console.contains(&passed) || !console.contains("AFNHLIN003I") {
            return Ok(false);
        }
        if args.root_image.is_some() {
            ensure!(
                console.contains("AFNSYEX007I"),
                "nucleus did not initialize backing for the supplied root image",
            );
        }
        Ok(true)
    })?;
    println!(
        "Nucleus IPL tests passed on {} Hercules CPUs. {}",
        args.cpus,
        test_dir.join("hercules.log").display()
    );

    if args.root_image.is_some() {
        return Ok(());
    }

    if args.ipc_benchmark {
        return root::benchmark(&fixture, &test_dir, args.cpus);
    }
    let (init, test_dir) = if args.css_stress {
        (
            build::build_css_stress_init(paths)?,
            test_dir.join("css-stress"),
        )
    } else {
        (build::build_init(paths, false)?, test_dir.join("userspace"))
    };
    let (public_key, signature) = root::sign_test_image(&init, &test_dir)?;
    let nucleus = build::build_verified_nucleus(paths, &public_key)?;
    package::stage(
        paths,
        &cfg,
        &test_dir,
        &nucleus,
        &l0,
        &l1,
        &config,
        &parmfile,
        Some(RootFiles {
            image: &init,
            signature: Some(&signature),
        }),
    )?;
    stage_dasd_fixture(&cfg, &test_dir, true)?;
    if args.css_stress {
        css::stage_large_inventory(&test_dir)?;
    }
    let mut ctc = ctc::Pair::stage(&test_dir)?;
    let mut stress = args.css_stress.then(css::Stress::default);
    run_ipl(&cfg, &test_dir, timeout, |console, input| {
        ctc.advance(console, input)?;
        if let Some(stress) = &mut stress {
            stress.advance(console, input)?;
        }
        let passed = userspace_passed(console, args.cpus)?;
        if passed {
            ensure!(
                console.contains("AFNSYEX023I ROOT IMAGE SIGNATURE VERIFIED"),
                "root workload completed without authenticated-image evidence",
            );
            ensure!(
                console.lines().any(|line| line.ends_with(ctc::VERIFIED)),
                "missing CTC coexistence result"
            );
            ensure!(
                console.lines().any(|line| line.ends_with("/ROOT TASK IPL DISK RECORDS VERIFIED")),
                "missing IPL disk and CKD record result"
            );
        }
        if passed && let Some(stress) = &stress {
            stress.verify(console)?;
        }
        Ok(passed)
    })?;
    println!(
        "Root task tests passed on {} Hercules CPUs. {}",
        args.cpus,
        test_dir.join("hercules.log").display()
    );
    if args.css_stress {
        machine_check::terminal_cases(&fixture, &test_dir.join("machine-check"), &nucleus)?;
    }
    Ok(())
}

pub(super) fn stage_dasd_fixture(cfg: &UserConfig, test_dir: &Path, trace: bool) -> Result<()> {
    stage_dasd_at(cfg, test_dir, 0x0110, trace)
}

pub(super) fn stage_dasd_at(
    cfg: &UserConfig,
    test_dir: &Path,
    device: u16,
    trace: bool,
) -> Result<()> {
    let config_path = test_dir.join("hercules.cnf");
    let config = fs::read_to_string(&config_path)?;
    let fixture = test_dir.join(DASD_FIXTURE);
    if fixture.exists() {
        fs::remove_file(&fixture)?;
    }
    let dasdinit = if let Some(tool) = &cfg.tools.dasdinit {
        find_in_path(tool).with_context(|| format!("locate dasdinit executable {tool}"))?
    } else {
        let dasdload = cfg.dasd.dasdload()?;
        let sibling = dasdload.with_file_name("dasdinit64");
        if sibling.is_file() {
            sibling
        } else {
            find_in_path("dasdinit64")
                .or_else(|| find_in_path("dasdinit"))
                .context("locate dasdinit for the CSS fixture")?
        }
    };
    let mut create = Command::new(dasdinit);
    create
        .args(["-z", "-linux", DASD_FIXTURE, "3390", "AFNDMA", "2"])
        .current_dir(test_dir);
    run_checked(&mut create, "create read-only CSS test volume")?;

    let mut fixture_config = String::new();
    // Attach the fixture before the IPL disk so CSS scan order differs
    // from boot-device selection.
    for line in config.lines() {
        if line
            .split_ascii_whitespace()
            .next()
            .is_some_and(|key| key == "0100")
        {
            fixture_config.push_str(&format!("{device:04X} 3390 {DASD_FIXTURE} cu=2107 ro\n"));
            if trace {
                fixture_config.push_str(&format!("t+{device:04X} (06)\n"));
            }
        }
        fixture_config.push_str(line);
        fixture_config.push('\n');
    }
    fs::write(config_path, fixture_config)?;
    Ok(())
}

pub(super) fn run_ipl(
    cfg: &UserConfig,
    test_dir: &Path,
    timeout: Duration,
    passed: impl FnMut(&str, &mut ChildStdin) -> Result<bool>,
) -> Result<()> {
    run_ipl_until(cfg, test_dir, timeout, None, passed)
}

fn run_ipl_until(
    cfg: &UserConfig,
    test_dir: &Path,
    timeout: Duration,
    expected_abend: Option<&str>,
    passed: impl FnMut(&str, &mut ChildStdin) -> Result<bool>,
) -> Result<()> {
    let log = test_dir.join("hercules.log");
    let output = File::create(&log)?;
    let mut child = Command::new(cfg.dasd.hercules()?)
        .args(["-n", "-f", "hercules.cnf"])
        .current_dir(test_dir)
        // EOF can shut down Hercules before the IPL CPU starts.
        .stdin(Stdio::piped())
        .stdout(output.try_clone()?)
        .stderr(output)
        .spawn()
        .context("start Hercules for IPL tests")?;
    let mut input = child.stdin.take().context("open Hercules command pipe")?;
    let result = wait_for_result(
        &mut child,
        &mut input,
        &log,
        timeout,
        expected_abend,
        passed,
    );
    if child.try_wait()?.is_none() {
        if let Err(error) = child.kill()
            && child.try_wait()?.is_none()
        {
            return Err(error).context("stop Hercules after IPL tests");
        }
        child.wait().context("reap Hercules after IPL tests")?;
    }
    result.with_context(|| format!("Hercules log at {}", log.display()))
}

pub(super) fn test_config(config: &str, image: &str, cpus: u16) -> String {
    let mut test = String::new();
    for line in config.lines() {
        let key = line.split_ascii_whitespace().next().unwrap_or_default();
        match key.to_ascii_uppercase().as_str() {
            "MAXCPU" | "NUMCPU" => test.push_str(&format!("{key} {cpus}")),
            "ENGINES" => test.push_str(&format!("ENGINES {cpus}*CP")),
            "CNSLPORT" => test.push_str("CNSLPORT 127.0.0.1:0"),
            "0100" => test.push_str(&format!("0100 3390 {image} cu=2107")),
            _ => test.push_str(line),
        }
        test.push('\n');
    }
    test
}

pub(super) fn development_parmfile(parmfile: &str) -> String {
    let (first, remainder) = parmfile.split_once('\n').unwrap_or((parmfile, ""));
    let options = first.split_ascii_whitespace().filter(|option| {
        option.split_once('=').map_or(*option, |(key, _)| key) != DEVELOPMENT_OPTION
    });
    let mut result = options.collect::<Vec<_>>().join(" ");
    if !result.is_empty() {
        result.push(' ');
    }
    result.push_str(DEVELOPMENT_OPTION);
    result.push_str("=on\n");
    result.push_str(remainder);
    result
}

pub(super) fn generate_test_root_key(directory: &Path) -> Result<std::path::PathBuf> {
    root::generate_test_root_key(directory)
}

fn userspace_passed(console: &str, cpus: u16) -> Result<bool> {
    let Some(status) = root_exit_status(console)? else {
        return Ok(false);
    };
    ensure!(status == 0, "root task exited with {status:#x}");
    ensure!(
        console
            .lines()
            .any(|line| line.ends_with("/ROOT TASK CSS CONSOLE WRITE")),
        "Hercules did not receive the root task CSS console record",
    );
    ensure!(
        console
            .lines()
            .any(|line| line.ends_with("/ROOT TASK DASD SERVICE VERIFIED")),
        "the isolated DASD client did not verify its read",
    );
    ensure!(
        console
            .lines()
            .any(|line| line.ends_with("/ROOT TASK DASD IDLE DMA RELEASE VERIFIED")),
        "driver teardown did not release its idle DMA binding",
    );
    require_high_dma(console)?;
    Ok(console.contains(&format!("AFNHLCP046I CPUS ONLINE {cpus} OF {cpus}")))
}

pub(super) fn root_exit_status(console: &str) -> Result<Option<u64>> {
    ensure!(
        !console.contains("AFNSYEX018E"),
        "root task dispatch refused",
    );
    let mut root = None;
    for line in console.lines() {
        if let Some((_, message)) = line.split_once("AFNSYEX015I ROOT THREAD ") {
            let (thread, _) = message
                .split_once(' ')
                .context("malformed root thread ready record")?;
            root = Some(thread);
        }
        if let Some((_, message)) = line.split_once("AFNSYEX017E THREAD ")
            && root.is_some()
            && message.split_ascii_whitespace().next() == root
        {
            bail!("root task faulted");
        }
        if let Some((_, message)) = line.split_once("AFNSYEX016I THREAD ") {
            let (thread, status) = message
                .split_once(" EXITED WITH ")
                .context("malformed Thread exit record")?;
            if Some(thread) == root {
                return Ok(Some(u64::from_str_radix(status.trim(), 16)?));
            }
        }
    }
    Ok(None)
}

fn require_high_dma(console: &str) -> Result<()> {
    let high_segments = console.lines().filter_map(|line| {
        let (_, data) = line.split_once("0:0110 CHAN: idaw ")?;
        let (address, data) = data.split_once(", len ")?;
        if address.len() != 16 || !data.starts_with("0028=>") {
            return None;
        }
        let address = u64::from_str_radix(address, 16).ok()?;
        (address >= 1 << 31).then_some(address)
    });
    let mut previous = None;
    for address in high_segments {
        if previous.is_some_and(|first| first + 40 == address) && address.is_multiple_of(4096) {
            return Ok(());
        }
        previous = Some(address);
    }
    bail!("3390 transfer did not use two format-2 IDAW segments above 2 GiB");
}

fn wait_for_result(
    child: &mut Child,
    input: &mut ChildStdin,
    log: &Path,
    timeout: Duration,
    expected_abend: Option<&str>,
    mut passed: impl FnMut(&str, &mut ChildStdin) -> Result<bool>,
) -> Result<()> {
    let started = Instant::now();
    loop {
        let console = fs::read(log)?;
        let console = String::from_utf8_lossy(&console);
        // The writer may be halfway through a console record.
        let complete = console
            .rsplit_once('\n')
            .map_or("", |(complete, _)| complete);
        ensure!(
            !complete.contains("program interrupt loop"),
            "program interrupt loop during IPL"
        );
        if complete.contains("AFNSYFE001X") {
            ensure!(
                expected_abend.is_some_and(|diagnostic| {
                    complete
                        .lines()
                        .any(|line| terminal_diagnostic(line, diagnostic))
                }),
                "nucleus failed during IPL",
            );
        }
        if passed(complete, input)? {
            return Ok(());
        }
        if let Some(status) = child.try_wait()? {
            bail!("Hercules exited before completing IPL tests ({status})");
        }
        if started.elapsed() >= timeout {
            bail!("IPL tests exceeded {timeout:?}");
        }
        thread::sleep(Duration::from_millis(100));
    }
}

fn terminal_diagnostic(line: &str, diagnostic: &str) -> bool {
    let mut fields = line.split_ascii_whitespace();
    if fields.next() == Some("Q") {
        return fields.nth(2).is_some_and(|cpu| cpu.starts_with('C'))
            && fields.next() == Some(diagnostic);
    }
    // The lowcore record also survives loss of the emergency console.
    line.starts_with("HHC00832I ")
        && line
            .split_once(": AFNSYFE001X ")
            .is_some_and(|(_, record)| {
                record
                    .split(" | ")
                    .any(|part| part.split_ascii_whitespace().next() == Some(diagnostic))
            })
}
