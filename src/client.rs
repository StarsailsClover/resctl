// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 StarsailsClover
//! Thin client: connect to the per-user daemon over loopback TCP, auto-spawn
//! it on first use. Loopback + per-install token keeps the std-only IPC
//! identical on Linux and Windows.

use crate::paths::Paths;
use crate::proto::{Envelope, Req, Resp};
use anyhow::{anyhow, Context, Result};
use std::io::{BufRead, BufReader, Write};
use std::net::TcpStream;
use std::process::{Command, Stdio};
use std::time::Duration;

#[derive(serde::Deserialize)]
struct DaemonInfo {
    port: u16,
    token: String,
    #[allow(dead_code)]
    pid: u32,
}

fn read_info(paths: &Paths) -> Option<DaemonInfo> {
    let s = std::fs::read_to_string(&paths.daemon_info).ok()?;
    serde_json::from_str(&s).ok()
}

fn try_connect(info: &DaemonInfo) -> Option<TcpStream> {
    TcpStream::connect(("127.0.0.1", info.port)).ok()
}

fn spawn_daemon() -> Result<()> {
    let exe = std::env::var("RESCTL_BIN")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|_| std::env::current_exe().unwrap_or_else(|_| "resctl".into()));
    let mut cmd = Command::new(exe);
    cmd.arg("daemon")
        .arg("run")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0); // survive terminal hangup
    }
    cmd.spawn().context("failed to spawn resctl daemon")?;
    Ok(())
}

pub fn connect(paths: &Paths) -> Result<(TcpStream, String)> {
    if let Some(info) = read_info(paths) {
        if let Some(s) = try_connect(&info) {
            return Ok((s, info.token));
        }
    }
    // Stale or absent daemon: spawn one and wait for it to come up.
    spawn_daemon()?;
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(150));
        if let Some(info) = read_info(paths) {
            if let Some(s) = try_connect(&info) {
                return Ok((s, info.token));
            }
        }
    }
    Err(anyhow!("resctl daemon did not come up within 10s"))
}

/// One request/response round trip.
pub fn call(paths: &Paths, req: Req) -> Result<serde_json::Value> {
    let (mut stream, token) = connect(paths)?;
    stream.set_read_timeout(Some(Duration::from_secs(30)))?;
    let env = Envelope { token, req };
    writeln!(stream, "{}", serde_json::to_string(&env)?)?;
    stream.flush()?;
    let mut line = String::new();
    BufReader::new(&mut stream).read_line(&mut line)?;
    if line.trim().is_empty() {
        return Err(anyhow!("empty response from daemon"));
    }
    let resp: Resp = serde_json::from_str(&line)?;
    if resp.ok {
        Ok(resp.data.unwrap_or(serde_json::Value::Null))
    } else {
        Err(anyhow!(resp
            .error
            .unwrap_or_else(|| "unknown error".into())))
    }
}

pub fn print_json(v: &serde_json::Value, pretty: bool) {
    if pretty {
        println!("{}", serde_json::to_string_pretty(v).unwrap());
    } else {
        println!("{}", serde_json::to_string(v).unwrap());
    }
}

/// Standard exit codes: 0 ok/granted, 1 error, 2 queued, 3 denied,
/// 4 forfeited/expired, 5 awaiting owner confirmation.
pub fn exit_for_status(status: &str) -> i32 {
    match status {
        "granted" | "released" | "bound" | "ok" => 0,
        "queued" | "offered" => 2,
        "denied" => 3,
        "forfeited" | "expired" => 4,
        "awaiting_confirm" => 5,
        _ => 0,
    }
}
