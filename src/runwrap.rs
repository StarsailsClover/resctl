// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 StarsailsClover
//! `resctl run` — one-command compliance: declare, wait, spawn, bind,
//! monitor, release + checkpoint on exit.

use crate::client;
use crate::paths::Paths;
use crate::proto::Req;
use anyhow::Result;
use std::fs::OpenOptions;
use std::process::{Command, Stdio};

#[allow(clippy::too_many_arguments)]
pub fn run(
    paths: &Paths,
    session: &str,
    name_hint: Option<String>,
    ram_mb: u64,
    disk_mb: u64,
    workdir: &str,
    eta_secs: u64,
    purpose: &str,
    persistent: bool,
    argv: &[String],
    pretty: bool,
) -> Result<i32> {
    if argv.is_empty() {
        anyhow::bail!("no command given after --");
    }
    let name = name_hint.unwrap_or_else(|| {
        std::path::Path::new(&argv[0])
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| argv[0].clone())
    });
    let v = client::call(
        paths,
        Req::Declare {
            name: name.clone(),
            ram_mb,
            disk_mb,
            eta_secs,
            purpose: purpose.to_string(),
            pid: None,
            persistent,
            workdir: workdir.to_string(),
            session: session.to_string(),
            caller_pid: std::process::id(),
        },
    )?;
    let ticket = v["ticket"].as_str().unwrap_or("").to_string();
    let mut status = v["status"].as_str().unwrap_or("").to_string();

    if status == "awaiting_confirm" {
        if let Some(code) = v["code"].as_str() {
            eprintln!("[resctl] persistent lease needs owner approval. Ask the human to run: resctl confirm {code}");
        }
    }
    if status == "queued" || status == "awaiting_confirm" || status == "offered" {
        status = wait_for_grant(paths, &ticket, None)?;
    }
    match status.as_str() {
        "granted" | "bound" => {}
        "denied" => {
            client::print_json(&v, pretty);
            return Ok(3);
        }
        "forfeited" | "expired" => {
            client::print_json(&v, pretty);
            return Ok(4);
        }
        other => anyhow::bail!("unexpected admission status {other}"),
    }

    let log_path = if persistent {
        paths.ensure_dirs()?;
        Some(paths.logs.join(format!("{ticket}.log")))
    } else {
        None
    };
    let make_command = |breakaway_from_job: bool| -> Result<Command> {
        let mut command = Command::new(&argv[0]);
        command.args(&argv[1..]).current_dir(workdir);
        if persistent {
            let log_path = log_path.as_ref().expect("persistent log path");
            let stdout = OpenOptions::new()
                .create(true)
                .append(true)
                .open(log_path)?;
            let stderr = stdout.try_clone()?;
            command
                .stdin(Stdio::null())
                .stdout(Stdio::from(stdout))
                .stderr(Stdio::from(stderr));
            client::configure_detached_command(&mut command, breakaway_from_job);
        }
        Ok(command)
    };
    let mut child = if persistent {
        match make_command(true)?.spawn() {
            Ok(child) => child,
            Err(error) if error.raw_os_error() == Some(5) => {
                eprintln!(
                    "[resctl] warning: persistent process could not break away from the parent Job; retrying detached without job breakaway"
                );
                make_command(false)?.spawn()?
            }
            Err(error) => return Err(error.into()),
        }
    } else {
        make_command(false)?.spawn()?
    };
    let pid = child.id();
    if let Some(log_path) = &log_path {
        eprintln!(
            "[resctl] persistent process pid {pid}; log: {}",
            log_path.display()
        );
    }
    if let Err(e) = client::call(
        paths,
        Req::Bind {
            ticket: ticket.clone(),
            pid,
        },
    ) {
        eprintln!("[resctl] bind warning: {e}");
    }
    let exit = child.wait()?;
    let code = exit.code().unwrap_or(-1);
    let rel = client::call(
        paths,
        Req::Release {
            ticket: ticket.clone(),
            note: Some(format!("run exited with code {code}")),
            checkpoint: None,
            kill: false,
            exit_code: Some(code),
        },
    )?;
    client::print_json(&rel, pretty);
    Ok(code)
}

/// Poll until granted/denied/forfeited; auto-claim offers. Returns final status.
pub fn wait_for_grant(paths: &Paths, ticket: &str, timeout_secs: Option<u64>) -> Result<String> {
    let start = std::time::Instant::now();
    loop {
        let v = client::call(
            paths,
            Req::Ticket {
                ticket: ticket.to_string(),
            },
        )?;
        let state = v["state"].as_str().unwrap_or("").to_string();
        match state.as_str() {
            "offered" => {
                let c = client::call(
                    paths,
                    Req::Claim {
                        ticket: ticket.to_string(),
                    },
                )?;
                let s = c["status"].as_str().unwrap_or("").to_string();
                if s == "granted" || s == "bound" {
                    return Ok(s);
                }
                if s == "forfeited" || s == "denied" {
                    return Ok(s);
                }
            }
            "granted" | "bound" | "released" => return Ok(state),
            "denied" | "forfeited" | "expired" => return Ok(state),
            _ => {}
        }
        if let Some(t) = timeout_secs {
            if start.elapsed().as_secs() >= t {
                anyhow::bail!("wait timed out after {t}s (state {state})");
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(500));
    }
}
