use crate::{
    cli::TestArgs,
    config::UserConfig,
    ops::{
        build,
        package::{self, RootFiles},
    },
    paths::Paths,
};
use anyhow::{Context, Result, bail, ensure};
use std::{
    fs::{self, File},
    path::Path,
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};

const DEVELOPMENT_OPTION: &str = "afn.sys.execution.development";

pub fn run(paths: &Paths, args: &TestArgs) -> Result<()> {
    paths.ensure_cache_dirs()?;
    let cfg = UserConfig::load_or_default(&paths.config_file)?;
    cfg.validate()?;
    let nucleus = build::build_ipl_tests(paths)?;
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
    run_ipl(&cfg, &test_dir, timeout, |console| {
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

    let nucleus = build::build_nucleus(paths, true)?;
    let init = build::build_init(paths, false)?;
    let test_dir = test_dir.join("userspace");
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
    run_ipl(&cfg, &test_dir, timeout, |console| {
        userspace_passed(console, args.cpus)
    })?;
    println!(
        "Rust ZXF.INIT tests passed on {} Hercules CPUs. {}",
        args.cpus,
        test_dir.join("hercules.log").display()
    );
    Ok(())
}

fn run_ipl(
    cfg: &UserConfig,
    test_dir: &Path,
    timeout: Duration,
    passed: impl Fn(&str) -> Result<bool>,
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
    let result = wait_for_result(&mut child, &log, timeout, passed);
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
    ensure!(
        !console.contains("AFNSYEX012E") && !console.contains("AFNSYEX018E"),
        "ZXF.INIT dispatch refused",
    );
    let mut root = None;
    let mut root_exited = false;
    for line in console.lines() {
        if let Some((_, message)) = line.split_once("AFNSYEX015I ZXF.INIT THREAD ") {
            let (thread, _) = message
                .split_once(' ')
                .context("malformed ZXF.INIT ready record")?;
            root = Some(thread);
        }
        if let Some((_, message)) = line.split_once("AFNSYEX017E THREAD ")
            && message.split_ascii_whitespace().next() == root
        {
            bail!("ZXF.INIT faulted");
        }
        if let Some((_, message)) = line.split_once("AFNSYEX016I THREAD ") {
            let (thread, status) = message
                .split_once(" EXITED WITH ")
                .context("malformed Thread exit record")?;
            if Some(thread) == root {
                let status = u64::from_str_radix(status.trim(), 16)?;
                ensure!(status == 0, "ZXF.INIT exited with {status:#x}");
                root_exited = true;
            }
        }
    }
    if root_exited {
        ensure!(
            console.lines().any(|line| line.ends_with("/ZXF.INIT CSS CONSOLE WRITE")),
            "Hercules did not receive the ZXF.INIT CSS console record",
        );
    }
    Ok(root_exited && console.contains(&format!("AFNHLCP046I CPUS ONLINE {cpus} OF {cpus}")))
}

fn wait_for_result(
    child: &mut Child,
    log: &Path,
    timeout: Duration,
    passed: impl Fn(&str) -> Result<bool>,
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
            !complete.contains("AFNSYFE001X") && !complete.contains("program interrupt loop"),
            "nucleus failed during IPL",
        );
        if passed(complete)? {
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
