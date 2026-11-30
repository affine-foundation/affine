mod css;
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
    let (l0, l1) = build::build_zxfl(paths, &cfg, false)?;
    let test_dir = paths
        .cache_dir
        .join("ipl-tests")
        .join(args.cpus.to_string());
    let config = fs::read_to_string(paths.scripts_dir.join("hercules.cnf"))?;
    let config = test_config(
        &config,
        &cfg.dasd.image_name,
        args.cpus,
        args.root_image.is_none(),
    );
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
        if args.root_image.is_none() {
            ensure!(
                !console.contains("instruction-execution protection unavailable"),
                "the configured Hercules executable needs IEP for the Rust ZXF.INIT workload",
            );
        } else {
            ensure!(
                console.contains("AFNSYEX007I"),
                "nucleus did not initialize backing for the supplied ZXF.INIT",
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
    let nucleus = build::build_nucleus(paths, true)?;
    let (init, test_dir) = if args.css_stress {
        (
            build::build_css_stress_init(paths)?,
            test_dir.join("css-stress"),
        )
    } else {
        (build::build_init(paths, false)?, test_dir.join("userspace"))
    };
    let parmfile = development_parmfile(&parmfile);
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
            signature: None,
        }),
    )?;
    stage_dasd_fixture(&cfg, &test_dir, &config)?;
    let mut stress = args.css_stress.then(css::Stress::default);
    run_ipl(&cfg, &test_dir, timeout, |console, input| {
        if let Some(stress) = &mut stress {
            stress.advance(console, input)?;
        }
        let passed = userspace_passed(console, args.cpus)?;
        if passed && let Some(stress) = &stress {
            stress.verify(console)?;
        }
        Ok(passed)
    })?;
    println!(
        "Rust ZXF.INIT tests passed on {} Hercules CPUs. {}",
        args.cpus,
        test_dir.join("hercules.log").display()
    );
    Ok(())
}

fn stage_dasd_fixture(cfg: &UserConfig, test_dir: &Path, config: &str) -> Result<()> {
    let fixture = test_dir.join(DASD_FIXTURE);
    if fixture.exists() {
        fs::remove_file(&fixture)?;
    }
    let dasdload =
        find_in_path(&cfg.dasd.dasdload_path).context("locate the configured dasdload")?;
    let sibling = dasdload.with_file_name("dasdinit64");
    let dasdinit = if sibling.is_file() {
        sibling
    } else {
        find_in_path("dasdinit64").context("locate dasdinit64 for the CSS fixture")?
    };
    let mut create = Command::new(dasdinit);
    create
        .args(["-z", "-linux", DASD_FIXTURE, "3390", "AFNDMA", "2"])
        .current_dir(test_dir);
    run_checked(&mut create, "create read-only CSS test volume")?;

    let mut fixture_config = String::new();
    for line in config.lines() {
        if line
            .split_ascii_whitespace()
            .next()
            .is_some_and(|key| key.eq_ignore_ascii_case("IPL"))
        {
            fixture_config.push_str(&format!(
                "0110 3390 {DASD_FIXTURE} cu=2107 ro\nt+0110 (06)\n"
            ));
        }
        fixture_config.push_str(line);
        fixture_config.push('\n');
    }
    fs::write(test_dir.join("hercules.cnf"), fixture_config)?;
    Ok(())
}

fn run_ipl(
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
    let mut child = Command::new(&cfg.dasd.hercules_path)
        .args(["-n", "-f", "hercules.cnf"])
        .current_dir(test_dir)
        // EOF can shut down Hercules before the IPL CPU starts.
        .stdin(Stdio::piped())
        .stdout(output.try_clone()?)
        .stderr(output)
        .spawn()
        .context("start Hercules for IPL tests")?;
    let mut input = child.stdin.take().context("open Hercules command pipe")?;
    let result = wait_for_result(&mut child, &mut input, &log, timeout, expected_abend, passed);
    if child.try_wait()?.is_none() {
        if let Err(error) = child.kill() {
            if child.try_wait()?.is_none() {
                return Err(error).context("stop Hercules after IPL tests");
            }
        }
        child.wait().context("reap Hercules after IPL tests")?;
    }
    result.with_context(|| format!("Hercules log at {}", log.display()))
}

fn test_config(config: &str, image: &str, cpus: u16, advertise_iep: bool) -> String {
    let mut test = String::new();
    for line in config.lines() {
        let key = line.split_ascii_whitespace().next().unwrap_or_default();
        match key.to_ascii_uppercase().as_str() {
            "MAXCPU" | "NUMCPU" => test.push_str(&format!("{key} {cpus}")),
            "ENGINES" => test.push_str(&format!("ENGINES {cpus}*CP")),
            "CNSLPORT" => test.push_str("CNSLPORT 127.0.0.1:0"),
            "0100" => test.push_str(&format!("0100 3390 {image} cu=2107")),
            "IPL" if advertise_iep => {
                // The IEP build exposes this switch. The first IPL also
                // probes instruction fetch so the bit alone cannot pass.
                test.push_str("FACILITY ENABLE 130 z/ARCH\n");
                test.push_str(line);
            }
            _ => test.push_str(line),
        }
        test.push('\n');
    }
    test
}

fn development_parmfile(parmfile: &str) -> String {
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

fn userspace_passed(console: &str, cpus: u16) -> Result<bool> {
    let Some(status) = root_exit_status(console)? else {
        return Ok(false);
    };
    ensure!(status == 0, "ZXF.INIT exited with {status:#x}");
    ensure!(
        console.lines().any(|line| line.ends_with("/ZXF.INIT CSS CONSOLE WRITE")),
        "Hercules did not receive the ZXF.INIT CSS console record",
    );
    ensure!(
        console.lines().any(|line| line.ends_with("/ZXF.INIT DASD SERVICE VERIFIED")),
        "the isolated DASD client did not verify its read",
    );
    ensure!(
        console.lines().any(|line| line.ends_with("/ZXF.INIT DASD IDLE DMA RELEASE VERIFIED")),
        "driver teardown did not release its idle DMA binding",
    );
    require_high_dma(console)?;
    Ok(console.contains(&format!("AFNHLCP046I CPUS ONLINE {cpus} OF {cpus}")))
}

fn root_exit_status(console: &str) -> Result<Option<u64>> {
    ensure!(
        !console.contains("AFNSYEX012E") && !console.contains("AFNSYEX018E"),
        "ZXF.INIT dispatch refused",
    );
    let mut root = None;
    for line in console.lines() {
        if let Some((_, message)) = line.split_once("AFNSYEX015I ZXF.INIT THREAD ") {
            let (thread, _) = message
                .split_once(' ')
                .context("malformed ZXF.INIT ready record")?;
            root = Some(thread);
        }
        if let Some((_, message)) = line.split_once("AFNSYEX017E THREAD ")
            && root.is_some()
            && message.split_ascii_whitespace().next() == root
        {
            bail!("ZXF.INIT faulted");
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
        ensure!(!complete.contains("program interrupt loop"), "program interrupt loop during IPL");
        if complete.contains("AFNSYFE001X") {
            ensure!(
                expected_abend.is_some_and(|diagnostic| {
                    complete.lines().any(|line| {
                        line.split_once(" C000 ")
                            .is_some_and(|(_, record)| record.split_ascii_whitespace().next() == Some(diagnostic))
                    })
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
