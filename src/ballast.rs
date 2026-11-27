// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 StarsailsClover
//! Pre-occupation ballast: the tool itself idly holds real RAM ("空占") so
//! whitelisted agents get instant allocation when the daemon releases it.
//!
//! The ballast lives in a sacrificial child process (`resctl __ballast`).
//! On Linux its oom_score_adj is maxed so the OOM killer takes it first.
//! The daemon drives it over stdin/stdout lines: grow/free/stat/exit.

use anyhow::{anyhow, Result};
use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, Command, Stdio};

const MB: usize = 1024 * 1024;

/// Child entry point. Never returns under normal operation.
pub fn run_child(chunk_mb: usize) -> Result<()> {
    #[cfg(target_os = "linux")]
    {
        let _ = std::fs::write("/proc/self/oom_score_adj", "1000");
    }
    let chunk_mb = chunk_mb.max(1);
    let mut chunks: Vec<Vec<u8>> = Vec::new();
    let stdin = std::io::stdin();
    let mut stdout = std::io::stdout();
    for line in stdin.lock().lines() {
        let line = match line {
            Ok(l) => l,
            Err(_) => break,
        };
        let mut it = line.split_whitespace();
        let cmd = it.next().unwrap_or("");
        let arg: usize = it.next().and_then(|s| s.parse().ok()).unwrap_or(0);
        match cmd {
            "grow" => {
                let want = arg.div_ceil(chunk_mb);
                for _ in 0..want {
                    let mut v: Vec<u8> = Vec::new();
                    if v.try_reserve_exact(chunk_mb * MB).is_err() {
                        break;
                    }
                    v.resize(chunk_mb * MB, 0);
                    v.fill(1); // touch every page so RSS is real
                    std::hint::black_box(&v);
                    chunks.push(v);
                }
            }
            "free" => {
                let drop_n = arg.div_ceil(chunk_mb).min(chunks.len());
                for _ in 0..drop_n {
                    chunks.pop();
                }
            }
            "exit" => break,
            _ => {}
        }
        let held = chunks.len() * chunk_mb;
        writeln!(stdout, "{{\"held_mb\":{}}}", held)?;
        stdout.flush()?;
    }
    chunks.clear();
    Ok(())
}

pub struct BallastCtl {
    child: Child,
    stdin: ChildStdin,
    ack_rx: std::sync::mpsc::Receiver<String>,
    pub held_mb: u64,
    pub chunk_mb: u64,
    crashed_at: Option<u64>,
}

fn exe() -> std::path::PathBuf {
    std::env::var("RESCTL_BIN")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|_| std::env::current_exe().unwrap_or_else(|_| "resctl".into()))
}

impl BallastCtl {
    pub fn spawn(chunk_mb: u64) -> Result<BallastCtl> {
        let mut child = Command::new(exe())
            .arg("__ballast")
            .arg("--chunk-mb")
            .arg(chunk_mb.to_string())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| anyhow!("no ballast stdin"))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| anyhow!("no ballast stdout"))?;
        // Dedicated reader thread: a stuck child can never block the daemon's
        // mutex-holding tick. cmd() waits on the channel with a timeout instead.
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let reader = BufReader::new(stdout);
            for line in reader.lines() {
                match line {
                    Ok(l) => {
                        if tx.send(l).is_err() {
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }
        });
        Ok(BallastCtl {
            child,
            stdin,
            ack_rx: rx,
            held_mb: 0,
            chunk_mb,
            crashed_at: None,
        })
    }

    fn cmd(&mut self, line: &str) -> Result<u64> {
        if self.child.try_wait()?.is_some() {
            return Err(anyhow!("ballast child died"));
        }
        writeln!(self.stdin, "{}", line)?;
        self.stdin.flush()?;
        let ack = self
            .ack_rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .map_err(|_| anyhow!("ballast ack timeout"))?;
        let v: serde_json::Value = serde_json::from_str(ack.trim())?;
        let held = v["held_mb"]
            .as_u64()
            .ok_or_else(|| anyhow!("bad ballast ack"))?;
        self.held_mb = held;
        Ok(held)
    }

    /// Reconcile held memory toward `desired_mb` (chunk-granular).
    /// Returns false if the child crashed; caller schedules a backoff respawn.
    pub fn reconcile(&mut self, desired_mb: u64) -> bool {
        let desired = (desired_mb / self.chunk_mb) * self.chunk_mb;
        let res = if self.held_mb > desired {
            self.cmd(&format!("free {}", self.held_mb - desired))
        } else if desired > self.held_mb {
            // Grow at most 512 MB per tick to avoid sudden pressure.
            let step = (desired - self.held_mb).min(512);
            self.cmd(&format!("grow {}", step))
        } else {
            Ok(self.held_mb)
        };
        match res {
            Ok(_) => true,
            Err(_) => {
                self.crashed_at = Some(crate::paths::now_secs());
                self.held_mb = 0;
                false
            }
        }
    }

    /// Immediately release `mb` so a whitelisted declaration can be granted.
    pub fn release_for_grant(&mut self, mb: u64) -> Result<()> {
        self.cmd(&format!("free {}", mb))?;
        Ok(())
    }

    pub fn alive(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }

    pub fn crashed_recently(&self, backoff_secs: u64) -> bool {
        self.crashed_at
            .map(|t| crate::paths::now_secs().saturating_sub(t) < backoff_secs)
            .unwrap_or(false)
    }

    pub fn shutdown(&mut self) {
        let _ = writeln!(self.stdin, "exit");
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
