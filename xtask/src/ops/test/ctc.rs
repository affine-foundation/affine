use anyhow::{Context, Result, ensure};
use std::{
    fs,
    io::Write,
    net::{Ipv4Addr, TcpListener},
    path::Path,
    process::ChildStdin,
};

pub(super) const VERIFIED: &str = "/ROOT TASK CTC COEXISTENCE VERIFIED";

pub(super) struct Pair {
    ipl: Option<String>,
}

impl Pair {
    pub(super) fn stage(test_dir: &Path) -> Result<Self> {
        let config = test_dir.join("hercules.cnf");
        let source = fs::read_to_string(&config)?;
        let mut ipl = None;
        let mut staged = String::new();
        // Hold both sockets during selection so the port numbers are distinct.
        let ports = [
            TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?,
            TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?,
        ];
        let [first, second] = [ports[0].local_addr()?.port(), ports[1].local_addr()?.port()];
        for line in source.lines() {
            if line
                .split_ascii_whitespace()
                .next()
                .is_some_and(|key| key.eq_ignore_ascii_case("IPL"))
            {
                ensure!(
                    ipl.replace(line.to_string()).is_none(),
                    "multiple IPL commands"
                );
                staged.push_str(&format!(
                    "0120 CTCE {first} 0121=127.0.0.1 {second} FICON\n"
                ));
                staged.push_str(&format!(
                    "0121 CTCE {second} 0120=127.0.0.1 {first} FICON\n"
                ));
            } else {
                staged.push_str(line);
                staged.push('\n');
            }
        }
        let ipl = ipl.context("missing IPL command for CTC fixture")?;
        fs::write(config, staged)?;
        Ok(Self { ipl: Some(ipl) })
    }

    pub(super) fn advance(&mut self, log: &str, input: &mut ChildStdin) -> Result<()> {
        if self.ipl.is_some()
            && ["0:0120 CTCE: ", "0:0121 CTCE: "].iter().all(|endpoint| {
                let has = |prefix| {
                    log.lines()
                        .filter_map(|line| line.split_once(endpoint))
                        .any(|(_, message)| message.starts_with(prefix))
                };
                has("Started outbound connection") && has("Accepted inbound connection")
            })
        {
            writeln!(input, "{}", self.ipl.take().unwrap())?;
            input.flush()?;
        }
        Ok(())
    }
}
