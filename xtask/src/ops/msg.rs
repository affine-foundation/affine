// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 assembler-0

use crate::{cli::MsgCommand, paths::Paths};
use affine_msg_catalog::{Catalog, Status, severity_name};
use anyhow::{Context, Result, ensure};

const UNKNOWN_ID: &str = "-----------";

pub fn run(paths: &Paths, command: MsgCommand) -> Result<()> {
    let catalog_path = paths.nucleus_dir.join("messages/catalog");
    let load = || Catalog::load(&catalog_path);

    match command {
        MsgCommand::Parse { line } => {
            let id = parse_raw(&line)?;
            println!("[lookup]");
            if id == UNKNOWN_ID {
                println!("not applicable");
            } else {
                lookup(&load()?, id);
            }
        }
        MsgCommand::Check => println!("Validated {} catalog entries.", load()?.messages.len()),
        MsgCommand::Digest => println!("{:016X}", load()?.digest),
        MsgCommand::Lookup { id } => lookup(&load()?, &id),
        MsgCommand::List { sub, sev } => {
            for (id, message) in &load()?.messages {
                if sub.as_ref().is_some_and(|sub| sub != &id[3..5])
                    || sev.is_some_and(|sev| !id.ends_with(sev))
                {
                    continue;
                }
                println!("{id} {}", message.text);
            }
        }
        MsgCommand::Docs => {
            println!("# Affine message reference");
            for (id, message) in &load()?.messages {
                println!("\n## {id}\n");
                if message.status == Status::Retired {
                    println!("**Retired**\n");
                }
                print!("{}", message.documentation(id));
            }
        }
    }
    Ok(())
}

fn lookup(catalog: &Catalog, id: &str) {
    let Some(message) = catalog.messages.get(id) else {
        println!("not found");
        return;
    };
    let (subsystem, class) = catalog.class_names(&id[3..5], &id[5..7]);
    println!("Code: {id}");
    if let (Some(subsystem), Some(class)) = (subsystem, class) {
        println!("Class: {}/{} ({subsystem}/{class})", &id[3..5], &id[5..7]);
    }
    println!("Template: {}", message.text);
    println!("Description: {}", message.description);
    if message.status == Status::Retired {
        println!("Status: retired");
    }
    if let Some(solution) = &message.solution {
        println!("Solution: {solution}");
    }
    if let Some(hint) = &message.hint {
        println!("Hint: {hint}");
    }
}

fn parse_raw(line: &str) -> Result<&str> {
    let (header, tail) = line.split_at_checked(36).context("missing record header")?;
    let text = if tail.is_empty() {
        ""
    } else {
        tail.strip_prefix(' ')
            .context("missing space after identifier")?
    };
    ensure!(header.is_ascii(), "record header must be ASCII");
    ensure!(
        [1, 7, 19, 24]
            .iter()
            .all(|&column| header.as_bytes()[column] == b' '),
        "invalid record header columns"
    );
    let state = match &header[..1] {
        "I" => "I (INITIALIZING)",
        "N" => "N (NORMAL)",
        "D" => "D (DEGRADED)",
        "Q" => "Q (QUIESCE)",
        "-" => "unknown",
        _ => anyhow::bail!("invalid state"),
    };
    let id = &header[25..36];
    let date = &header[2..7];
    let time = &header[8..19];
    let cpu = &header[20..24];
    ensure!(
        cpu == "C---" || (cpu.starts_with('C') && cpu[1..].bytes().all(is_upper_hex)),
        "invalid CPU field"
    );

    let kind = if id == UNKNOWN_ID {
        "trace"
    } else {
        ensure!(
            id[..7].bytes().all(|byte| byte.is_ascii_uppercase())
                && id[7..10].bytes().all(|byte| byte.is_ascii_digit())
                && id.as_bytes()[10].is_ascii_uppercase(),
            "invalid message identifier"
        );
        "message"
    };

    println!("[raw]");
    println!("Kind: {kind}");
    println!("State: {state}");
    println!("Date: {}", if date == "-----" { "unknown" } else { date });
    if time == "--:--:--.--" {
        println!("Time: unknown");
    } else {
        println!("Time: {time} UTC");
    }
    println!("CPU: {}", if cpu == "C---" { "unknown" } else { &cpu[1..] });
    if id != UNKNOWN_ID {
        println!("Package: {}", &id[..3]);
        println!("Subsystem: {}", &id[3..5]);
        println!("Class: {}", &id[5..7]);
        println!("Message Number: {}", &id[7..10]);
        let severity = id.as_bytes()[10] as char;
        println!("Severity: {}", severity_name(severity).unwrap_or("unknown"));
    }
    println!("Text: {text}");
    Ok(id)
}

fn is_upper_hex(byte: u8) -> bool {
    byte.is_ascii_digit() || matches!(byte, b'A'..=b'F')
}
