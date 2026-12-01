use super::{build, package, test};
mod relay;
use crate::{
    cli::{DemoArgs, PackageArgs},
    config::UserConfig,
    paths::Paths,
};
use anyhow::{Context, Result, bail, ensure};
use std::{
    io::{BufRead, BufReader, Write},
    net::{Ipv4Addr, SocketAddrV4, TcpListener},
    process::{Child, ChildStdin, Command, Stdio},
    sync::mpsc::{self, Receiver},
    thread,
    time::{Duration, Instant},
};

pub fn run(paths: &Paths, args: &DemoArgs) -> Result<()> {
    let demo = build::build_demo(paths, args.test)?;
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
    package::run_with_profile(
        paths,
        &PackageArgs {
            no_build: false,
            release: true,
            root_image: Some(demo),
            root_signature: None,
            overrides: args.overrides.clone(),
        },
        directory,
        |config, parmfile, cfg| {
            // SYSG uses SCLP. The local 3270 subchannel uses command-mode CSS.
            let mut config = config
                .lines()
                .filter(|line| {
                    !line
                        .split_ascii_whitespace()
                        .nth(1)
                        .is_some_and(|kind| kind.eq_ignore_ascii_case("SYSG"))
                })
                .collect::<Vec<_>>()
                .join("\n");
            config.push('\n');
            if let Some(address) = address {
                config = test::test_config(&config, &cfg.dasd.image_name, args.cpus)
                    .replace("CNSLPORT 127.0.0.1:0", &format!("CNSLPORT {address}"));
            }
            Ok((config, test::development_parmfile(&parmfile)))
        },
    )?;
    if let Some(address) = address {
        let mut cfg = UserConfig::load_or_default(&paths.config_file)?;
        args.overrides.apply_to(&mut cfg);
        verify(directory, &cfg, address)?;
        println!(
            "3270 demo verified input, reconnect, idle and in-flight restart, and clean exit on {} CPUs.",
            args.cpus
        );
    } else {
        eprintln!("Run cargo xtask run and connect a TN3270 client to localhost:3270.");
        eprintln!("Use Enter to change panels or PF3 to exit.");
    }
    Ok(())
}

fn verify(directory: &std::path::Path, cfg: &UserConfig, address: SocketAddrV4) -> Result<()> {
    let mut client = Client::start("3279-5")?;
    let mut relay = None;
    let mut exercised = false;
    test::run_ipl(cfg, directory, Duration::from_secs(90), |console, _| {
        if let Some(status) = test::root_exit_status(console)? {
            ensure!(status == 0, "3270 demo exited with status {status:#x}");
            ensure!(exercised, "3270 demo exited before the terminal test");
            return Ok(true);
        }
        if !exercised && console.contains("AFNSYEX015I") {
            client.action(&format!("Connect({address})"))?;
            let home = client.wait_screen("3270 TERMINAL DEMO")?;
            ensure!(
                home.contains("+---------------------------------------------+")
                    && home.contains("CONSOLE SERVICE"),
                "3270 dashboard did not render both panels"
            );
            client.action("PF(12)")?;
            let ignored_key = client.wait_screen("KEY NOT ASSIGNED")?;
            ensure!(
                ignored_key.contains("3270 TERMINAL DEMO"),
                "unassigned PF key changed the active panel"
            );
            client.require_unlocked(&ignored_key)?;
            client.action("String(COLOR)")?;
            client.action("Enter()")?;
            client.wait_screen("3270 COLOR DEMO")?;
            client.action("Disconnect()")?;
            let connection = relay::Relay::start(address)?;
            client.action(&format!("Connect({})", connection.address()))?;
            client.wait_screen("3270 COLOR DEMO")?;
            client.action("String(RESTART)")?;
            client.action("Enter()")?;
            client.wait_screen("RECOVERY  IDLE RESTART")?;
            client.wait_screen("SERVICE GENERATION  2")?;
            client.action("PF(4)")?;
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
            let milliseconds = |label| -> Result<u64> {
                screen
                    .lines()
                    .find_map(|line| {
                        line.split_once(label)?
                            .1
                            .split_ascii_whitespace()
                            .next()?
                            .parse()
                            .ok()
                    })
                    .with_context(|| format!("missing terminal timing for {label}"))
            };
            let quarantine = milliseconds("QUARANTINE AFTER MS")?;
            let fenced = milliseconds("FENCE VERIFIED MS")?;
            ensure!(
                (300..500).contains(&quarantine) && fenced >= quarantine + 100,
                "unexpected CSS timing: quarantine {quarantine} ms, fence {fenced} ms"
            );
            println!(
                "3270 CSS quarantine first observed after {quarantine} ms and fencing verified after {fenced} ms."
            );
            client.action("PF(4)")?;
            client.wait_screen("3270 COLOR DEMO")?;
            client.action("Set(aidWait,true)")?;
            client.action("PF(3)")?;
            let ended = client.wait_screen("SESSION ENDED")?;
            client.require_unlocked(&ended)?;
            relay = Some(connection);
            exercised = true;
        }
        Ok(false)
    })?;
    drop(relay);
    Ok(())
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
