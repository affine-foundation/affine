use super::{build, package, test};
mod relay;
use crate::{
    cli::{DemoArgs, PackageArgs},
    config::UserConfig,
    paths::Paths,
};
use anyhow::{Context, Result, bail, ensure};
use std::{
    fs,
    io::{BufRead, BufReader, Write},
    net::{Ipv4Addr, SocketAddrV4, TcpListener},
    process::{Child, ChildStdin, Command, Stdio},
    sync::mpsc::{self, Receiver},
    thread,
    time::{Duration, Instant},
};

pub fn run(paths: &Paths, args: &DemoArgs) -> Result<()> {
    let devices = [args.console_device, args.dasd_device];
    ensure!(
        devices[0] != devices[1],
        "console and DASD must have distinct device numbers"
    );
    let demo = build::build_demo(paths, args.test, devices)?;
    let address = if args.test {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        Some(SocketAddrV4::new(
            Ipv4Addr::LOCALHOST,
            listener.local_addr()?.port(),
        ))
    } else {
        None
    };
    let fixture = paths
        .cache_dir
        .join("demo-3270")
        .join(args.cpus.to_string());
    let directory = if args.test { &fixture } else { &paths.dist_dir };
    let root_key = if args.test {
        Some(
            args.root_key
                .clone()
                .unwrap_or(test::generate_test_root_key(&fixture)?),
        )
    } else {
        Some(
            args.root_key
                .clone()
                .context("--root-key is required for an installable demo image")?,
        )
    };
    package::run_with_profile(
        paths,
        &PackageArgs {
            no_build: false,
            release: true,
            development: false,
            root_image: Some(demo),
            root_signature: None,
            root_key,
            overrides: args.overrides.clone(),
        },
        directory,
        |config, parmfile, cfg| {
            let config = configure_devices(&config, devices)?;
            let endpoint = address.unwrap_or(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 3270));
            let config = test::test_config(&config, &cfg.dasd.image_name, args.cpus)
                .replace("CNSLPORT 127.0.0.1:0", &format!("CNSLPORT {endpoint}"));
            Ok((config, parmfile))
        },
    )?;
    let mut cfg = UserConfig::load_or_default(&paths.config_file)?;
    args.overrides.apply_to(&mut cfg);
    test::stage_dasd_at(&cfg, directory, args.dasd_device, false)?;
    if let Some(address) = address {
        verify(directory, &cfg, address, args)?;
        println!(
            "3270 demo verified menus, build and device information, capability checks, DASD and console recovery, benchmarks, and clean exit on {} CPUs.",
            args.cpus
        );
    } else {
        eprintln!("Run cargo xtask run and connect a TN3270 client to localhost:3270.");
        eprintln!("Use PF10 for menus. Type HELP or VERSION in the command field.");
        eprintln!(
            "For FAULT, enter iodelay 400000 in Hercules, type INJECT FAILURE in 3270, then restore iodelay 0."
        );
    }
    Ok(())
}

fn configure_devices(config: &str, [console, dasd]: [u16; 2]) -> Result<String> {
    let mut result = String::new();
    let mut replaced = false;
    for line in config.lines() {
        let mut words = line.split_ascii_whitespace();
        let address = words
            .next()
            .and_then(|word| u16::from_str_radix(word, 16).ok());
        match (address, words.next()) {
            (Some(_), Some("SYSG")) => {} // The demo uses command-mode CSS for the display.
            (Some(_), Some("3270")) => {
                ensure!(!replaced, "multiple 3270 devices in the demo template");
                result.push_str(&format!("{console:04X} 3270\n"));
                replaced = true;
            }
            (Some(address), Some(_)) if address == console || address == dasd => {
                bail!("demo device {address:04X} conflicts with an existing device");
            }
            _ => {
                result.push_str(line);
                result.push('\n');
            }
        }
    }
    ensure!(replaced, "demo template has no 3270 device");
    Ok(result)
}

fn verify(
    directory: &std::path::Path,
    cfg: &UserConfig,
    address: SocketAddrV4,
    args: &DemoArgs,
) -> Result<()> {
    let mut client = Client::start("3279-5")?;
    let mut relay = None;
    let mut exercised = false;
    test::run_ipl(cfg, directory, Duration::from_secs(90), |console, input| {
        if let Some(status) = test::root_exit_status(console)? {
            ensure!(status == 0, "3270 demo exited with status {status:#x}");
            ensure!(exercised, "3270 demo exited before the terminal test");
            return Ok(true);
        }
        if !exercised && console.contains("AFNSYEX015I") {
            client.action(&format!("Connect({address})"))?;
            verify_exhibit(&mut client, args, input, directory)?;
            relay = Some(verify_console_recovery(&mut client, address)?);
            exercised = true;
        }
        Ok(false)
    })?;
    drop(relay);
    Ok(())
}

fn verify_exhibit(
    client: &mut Client,
    args: &DemoArgs,
    input: &mut ChildStdin,
    directory: &std::path::Path,
) -> Result<()> {
    let home = client.wait_screen("OPERATOR OVERVIEW")?;
    ensure!(
        home.contains("+---------------------------------------------+")
            && home.contains("SESSION STATUS"),
        "3270 dashboard did not render both panels"
    );
    client.action("PF(12)")?;
    let ignored_key = client.wait_screen("KEY NOT ASSIGNED")?;
    ensure!(
        ignored_key.contains("OPERATOR OVERVIEW"),
        "unassigned PF key changed the active panel"
    );
    client.require_unlocked(&ignored_key)?;
    client.action("PF(10)")?;
    client.wait_screen("CHANNEL DEVICE INVENTORY")?;
    client.command("3")?;
    let inventory = client.wait_screen("IPL CHANNEL DEVICE INVENTORY")?;
    for (device, role) in [(args.console_device, "CONSOLE"), (args.dasd_device, "DASD")] {
        ensure!(
            inventory
                .lines()
                .any(|line| line.contains(&format!("{device:04X}")) && line.contains(role)),
            "IPL inventory does not show configured {role} at {device:04X}",
        );
    }
    client.command("version")?;
    let version = client.wait_screen("AFFINE DEMO VERSION")?;
    ensure!(
        version.contains("PACKAGED KERNEL")
            && metric(&version, "LIVE KERNEL ABI")? == affine_uf::machine::INTERFACE_VERSION
    );
    client.command("read label extra")?;
    client.wait_screen("COMMAND NOT RECOGNIZED")?;
    client.command("HELP")?;
    client.wait_screen("COMMAND REFERENCE")?;
    // Selecting a protected menu label and item uses the terminal cursor address.
    client.action("MoveCursor(3,27)")?;
    client.action("Enter()")?;
    client.wait_screen("READ VOLUME LABEL")?;
    client.action("MoveCursor(6,30)")?;
    client.action("Enter()")?;
    client.wait_screen("RECORD READ AND VERIFIED")?;
    client.command("MENU SECURITY")?;
    client.wait_screen("TEST OUT-OF-SCOPE READ")?;
    client.action("PF(11)")?;
    client.wait_screen("READ VOLUME LABEL")?;
    client.action("PF(10)")?;
    client.action("PF(2)")?;
    let system = client.wait_screen("LIVE MACHINE INFORMATION")?;
    ensure!(
        metric(&system, "CPUS ONLINE")? == u64::from(args.cpus),
        "incorrect online CPU count"
    );
    client.action("PF(4)")?;
    let caps = client.wait_screen("OUT OF RANGE READ DENIED")?;
    for check in [
        "EXPAND DELEGATED EXTENT DENIED",
        "OUT OF RANGE READ DENIED",
        "SCOPED DEVICE RESET DENIED",
        "EXECUTE FROM DMA BUFFER DENIED",
        "READ ONLY CAP CANNOT QUERY",
    ] {
        ensure!(
            caps.lines()
                .any(|line| line.contains("PASS") && line.contains(check)),
            "missing capability check {check}"
        );
    }
    client.action("PF(5)")?;
    let disk = client.wait_screen("VOL1AFNDMA")?;
    ensure!(
        disk.contains("HERCULES") && metric(&disk, "BYTES COMPLETED")? == 80,
        "invalid DASD label"
    );
    client.command("READ   LABEL")?;
    client.wait_screen("RECORD READ AND VERIFIED")?;
    client.command("TEST ACCESS")?;
    client.wait_screen("KERNEL DENIED THE READ")?;
    client.action("PF(6)")?;
    client.wait_screen("SUPERVISOR RECOVERY")?;
    client.action("PF(7)")?;
    client.wait_screen("GUEST LATENCY")?;
    client.command("RUN BENCHMARK")?;
    let perf = client.wait_screen("LATENCY SAMPLES CAPTURED")?;
    let port = metric(&perf, "PORT MEDIAN")?;
    let separate = metric(&perf, "SEPARATE MEDIAN")?;
    let chained = metric(&perf, "CHAIN MEDIAN")?;
    for (label, median) in [
        ("PORT MAX", port),
        ("SEPARATE MAX", separate),
        ("CHAIN MAX", chained),
    ] {
        ensure!(
            median > 0 && metric(&perf, label)? >= median,
            "invalid latency samples for {label}"
        );
    }
    ensure!(
        perf.contains("CACHED 4K PAIR / MEDIAN") && metric(&perf, "TRIALS PER PATH")? == 21,
        "missing benchmark chart or incorrect sample count"
    );
    println!(
        "Hercules guest latency, 21 samples per path. Port {port} µs median, two 4 KiB records {separate} µs separate / {chained} µs chained."
    );
    client.command("RESTART DRIVER")?;
    let recovery = client.wait_screen("DISK DRIVER REPLACED")?;
    ensure!(
        metric(&recovery, "DASD GENERATION")? == 2 && metric(&recovery, "RESTART TO READ US")? > 0
    );
    client.action("PF(4)")?;
    let caps = client.wait_screen("OLD CAPABILITY REVOKED")?;
    for check in [
        "OLD CAPABILITY REVOKED",
        "DMA PIN RELEASED AFTER FENCE",
        "DRIVER POOL CHARGE RETURNED",
    ] {
        ensure!(
            caps.lines()
                .any(|line| line.contains("PASS") && line.contains(check)),
            "missing recovery check {check}"
        );
    }
    set_io_delay(input, directory, 400_000)?;
    client.command("INJECT FAILURE")?;
    let fault = client.wait_screen("IN-FLIGHT CALL LOST")?;
    ensure!(
        fault.contains("PIN RETAINED WHILE DMA WAS IN FLIGHT")
            && metric(&fault, "DASD GENERATION")? == 3,
        "missing proof of pin retention or driver replacement"
    );
    set_io_delay(input, directory, 0)?;
    client.command("INJECT FAILURE")?;
    let fast = client.wait_screen("NO DMA PIN OBSERVED")?;
    ensure!(
        !fast.contains("PIN RETAINED WHILE DMA WAS IN FLIGHT"),
        "the fast read produced a false pin-retention result"
    );
    client.command("READ   LABEL")?;
    client.wait_screen("RECORD READ AND VERIFIED")?;
    Ok(())
}

fn verify_console_recovery(client: &mut Client, address: SocketAddrV4) -> Result<relay::Relay> {
    client.command("SHOW COLORS")?;
    client.wait_screen("3270 COLOR DEMO")?;
    client.action("Disconnect()")?;
    let connection = relay::Relay::start(address)?;
    client.action(&format!("Connect({})", connection.address()))?;
    client.wait_screen("3270 COLOR DEMO")?;
    client.command("RESTART CONSOLE")?;
    client.wait_screen("RECOVERY  IDLE RESTART")?;
    client.wait_screen("SERVICE GENERATION  2")?;
    client.action("PF(8)")?;
    client.wait_screen("3270 COLOR DEMO")?;
    client.action("String(PROBE)")?;
    connection.delay_next_read();
    client.action("Set(aidWait,false)")?;
    client.action("Enter()")?;
    client.wait_screen("RECOVERY  OUTSTANDING I/O FENCED")?;
    let screen = client.wait_screen("SERVICE GENERATION  3")?;
    ensure!(
        connection.delayed_read(),
        "Hercules did not issue a solicited 3270 Read Modified"
    );
    let quarantine = metric(&screen, "QUARANTINE AFTER MS")?;
    let fenced = metric(&screen, "FENCE VERIFIED MS")?;
    ensure!(
        (300..500).contains(&quarantine) && fenced >= quarantine + 100,
        "unexpected CSS timing: quarantine {quarantine} ms, fence {fenced} ms"
    );
    println!(
        "3270 CSS quarantine first observed after {quarantine} ms and fencing verified after {fenced} ms."
    );
    let dasd_generation = metric(&screen, "DASD GENERATION")?;
    let label_reads = metric(&screen, "LABEL READS")?;
    client.command("CRASH CONSOLE")?;
    let recovered = client.wait_screen("RECOVERY  SERVICE REPLACED")?;
    let ip = hex_metric(&recovered, "INSTR ")?;
    let saved_ip = hex_metric(&recovered, "PSW IP ")?;
    let stack = hex_metric(&recovered, "SP ")?;
    ensure!(
        metric(&recovered, "SERVICE GENERATION")? == 4
            && hex_metric(&recovered, "FAULT CODE")? == 1
            && ip != 0
            && ip.checked_add(2) == Some(saved_ip)
            && stack != 0
            && stack.is_multiple_of(8),
        "replacement console did not receive the failed service's fault record"
    );
    println!(
        "3270 replacement received operation exception at {ip:#x}, saved PSW instruction {saved_ip:#x}, SP {stack:#x}."
    );
    client.command("READ LABEL")?;
    let storage = client.wait_screen("RECORD READ AND VERIFIED")?;
    ensure!(
        metric(&storage, "DASD GENERATION")? == dasd_generation
            && metric(&storage, "LABEL READS")? == label_reads + 1,
        "the 3270 replacement did not retain the running DASD service and its read count"
    );
    client.action("PF(8)")?;
    client.wait_screen("3270 COLOR DEMO")?;
    client.action("Set(aidWait,true)")?;
    client.action("PF(3)")?;
    let ended = client.wait_screen("SESSION ENDED")?;
    client.require_unlocked(&ended)?;
    Ok(connection)
}

fn set_io_delay(
    input: &mut ChildStdin,
    directory: &std::path::Path,
    microseconds: u32,
) -> Result<()> {
    let log = directory.join("hercules.log");
    let before = fs::read(&log)?.len();
    writeln!(input, "iodelay {microseconds}\niodelay")?;
    let deadline = Instant::now() + Duration::from_secs(4);
    loop {
        let bytes = fs::read(&log)?;
        if String::from_utf8_lossy(bytes.get(before..).context("Hercules log was truncated")?)
            .lines()
            .any(|line| {
                line.contains("IODELAY")
                    && line
                        .split_ascii_whitespace()
                        .last()
                        .and_then(|word| word.parse::<u32>().ok())
                        == Some(microseconds)
            })
        {
            return Ok(());
        }
        ensure!(
            Instant::now() < deadline,
            "Hercules did not confirm IODELAY {microseconds}"
        );
        thread::sleep(Duration::from_millis(20));
    }
}

fn metric(screen: &str, label: &str) -> Result<u64> {
    terminal_value(screen, label)?
        .parse()
        .with_context(|| format!("invalid terminal value for {label}"))
}

fn hex_metric(screen: &str, label: &str) -> Result<u64> {
    u64::from_str_radix(terminal_value(screen, label)?, 16)
        .with_context(|| format!("invalid terminal value for {label}"))
}

fn terminal_value<'a>(screen: &'a str, label: &str) -> Result<&'a str> {
    screen
        .lines()
        .find_map(|line| line.split_once(label)?.1.split_ascii_whitespace().next())
        .with_context(|| format!("missing terminal value for {label}"))
}

struct Client {
    child: Child,
    input: ChildStdin,
    output: Receiver<String>,
}

impl Client {
    fn start(model: &str) -> Result<Self> {
        let mut child = Command::new("s3270")
            .args(["-model", model])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .context("start s3270 for the demo test")?;
        let input = child.stdin.take().unwrap();
        let stdout = child.stdout.take().unwrap();
        let (sender, output) = mpsc::channel();
        thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                if sender.send(line).is_err() {
                    break;
                }
            }
        });
        Ok(Self {
            child,
            input,
            output,
        })
    }

    fn action(&mut self, action: &str) -> Result<String> {
        writeln!(self.input, "{action}")?;
        let deadline = Instant::now() + Duration::from_secs(8);
        let mut output = String::new();
        loop {
            let line = self
                .output
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .with_context(|| format!("waiting for s3270 {action}"))?;
            match line.as_str() {
                "ok" => return Ok(output),
                "error" => bail!("s3270 {action} failed: {output}"),
                _ => {
                    output.push_str(&line);
                    output.push('\n');
                }
            }
        }
    }

    fn command(&mut self, text: &str) -> Result<()> {
        self.action(&format!(r#"String("{text}")"#))?;
        self.action("Enter()")?;
        Ok(())
    }

    fn wait_screen(&mut self, text: &str) -> Result<String> {
        let deadline = Instant::now() + Duration::from_secs(12);
        loop {
            let screen = self.action("Ascii()")?;
            if screen.contains(text) {
                return Ok(screen);
            }
            if Instant::now() >= deadline {
                bail!("3270 screen never showed {text:?}:\n{screen}");
            }
            thread::sleep(Duration::from_millis(100));
        }
    }

    fn require_unlocked(&self, screen: &str) -> Result<()> {
        // The first field of the s3270 status line is the keyboard state.
        ensure!(
            screen
                .lines()
                .last()
                .and_then(|line| line.split_ascii_whitespace().next())
                == Some("U"),
            "3270 keyboard remained locked:\n{screen}"
        );
        Ok(())
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
