// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 StarsailsClover
//! resctl — agent resource declaration & queueing CLI.

mod ballast;
mod checkpoint;
mod cleanup;
mod client;
mod config;
mod daemon;
mod metrics;
mod model;
mod optimize;
mod paths;
mod proto;
mod runwrap;

use clap::{Parser, Subcommand};
use cleanup::CleanProfile;
use client::{call, exit_for_status, print_json};
use optimize::MemoryPreset;
use paths::Paths;
use proto::Req;
use std::path::PathBuf;
use std::process::ExitCode;

#[derive(Parser)]
#[command(
    name = "resctl",
    version,
    about = "Agent resource declaration & queueing CLI (GPL-3.0-or-later, (C) 2026 StarsailsClover)"
)]
struct Cli {
    /// Pretty-print JSON output for humans.
    #[arg(long, global = true)]
    pretty: bool,
    /// Agent session id (defaults to $RESCTL_SESSION or "default").
    #[arg(long, global = true)]
    session: Option<String>,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Declare, wait, run, release + checkpoint — one command.
    Run {
        #[arg(long)]
        ram: u64,
        #[arg(long, default_value_t = 0)]
        disk: u64,
        #[arg(long = "workdir", alias = "disk-root")]
        workdir: Option<PathBuf>,
        #[arg(long)]
        eta: u64,
        #[arg(long)]
        purpose: String,
        #[arg(long)]
        persistent: bool,
        #[arg(long)]
        name: Option<String>,
        #[arg(last = true, required = true)]
        cmd: Vec<String>,
    },
    /// Create a lease (reservation).
    Declare {
        #[arg(long)]
        name: String,
        #[arg(long)]
        ram: u64,
        #[arg(long, default_value_t = 0)]
        disk: u64,
        #[arg(long = "workdir", alias = "disk-root")]
        workdir: Option<PathBuf>,
        #[arg(long)]
        eta: u64,
        #[arg(long)]
        purpose: String,
        #[arg(long)]
        pid: Option<u32>,
        #[arg(long)]
        persistent: bool,
    },
    /// Block until the ticket is granted; auto-claims offers.
    Wait {
        ticket: String,
        #[arg(long)]
        timeout: Option<u64>,
    },
    /// Respond to an offer within the window.
    Claim { ticket: String },
    /// Attach the launched process to a granted lease.
    Bind {
        ticket: String,
        #[arg(long)]
        pid: u32,
    },
    /// Manual actual-usage override.
    Report {
        ticket: String,
        #[arg(long)]
        ram: u64,
    },
    /// Close out: verify/kill process, write checkpoint, free quota.
    Release {
        ticket: String,
        #[arg(long)]
        note: Option<String>,
        #[arg(long)]
        checkpoint: Option<String>,
        #[arg(long)]
        kill: bool,
    },
    /// Thresholds, pools, leases, queue.
    Status,
    /// Inspect one ticket.
    Ticket { ticket: String },
    /// Explain the current admission blockers for a ticket.
    Explain { ticket: String },
    /// Plan or apply audited Windows memory maintenance.
    Optimize {
        #[command(subcommand)]
        action: OptimizeCmd,
    },
    /// Scan or apply verified temporary-file cleanup rules.
    Clean {
        #[command(subcommand)]
        action: CleanCmd,
    },
    /// Owner: approve a persistent lease with its 3-char code.
    Confirm { code: String },
    /// Owner: deny a persistent lease.
    Deny { code: String },
    /// Inspect resume records.
    Checkpoint {
        #[command(subcommand)]
        action: CkptCmd,
    },
    /// Owner configuration.
    Config {
        #[command(subcommand)]
        action: CfgCmd,
    },
    /// Write default config, create dirs, check PATH.
    Init,
    /// Print the agent system-prompt contract.
    Prompt {
        #[arg(long, default_value = "en")]
        lang: String,
    },
    /// Daemon control (normally auto-spawned).
    Daemon {
        #[command(subcommand)]
        action: DaemonCmd,
    },
}

#[derive(Subcommand)]
enum CkptCmd {
    List,
    Show { ticket: String },
}

#[derive(Subcommand)]
enum CfgCmd {
    Get { key: Option<String> },
    Set { key: String, value: String },
    Path,
}

#[derive(Subcommand)]
enum DaemonCmd {
    Run,
    Start,
    Stop,
    Status,
}

#[derive(Subcommand)]
enum OptimizeCmd {
    /// Show the exact memory operations without changing the system.
    Plan {
        #[arg(long, value_enum, default_value = "conservative")]
        preset: MemoryPreset,
    },
    /// Apply a preset after an elevation check and explicit confirmation.
    Apply {
        #[arg(long, value_enum, default_value = "conservative")]
        preset: MemoryPreset,
        #[arg(long, default_value = "")]
        confirm: String,
    },
}

#[derive(Subcommand)]
enum CleanCmd {
    /// Build a deletion plan without changing the filesystem.
    Scan {
        #[arg(long, value_enum, default_value = "deep")]
        profile: CleanProfile,
        #[arg(long)]
        output: Option<PathBuf>,
        #[arg(long, default_value_t = 50_000)]
        max_candidates: usize,
    },
    /// Permanently delete candidates from a previously reviewed plan.
    Apply {
        #[arg(long)]
        plan: PathBuf,
        #[arg(long, default_value = "")]
        confirm: String,
    },
}

fn session_of(cli: &Cli) -> String {
    cli.session
        .clone()
        .or_else(|| std::env::var("RESCTL_SESSION").ok())
        .unwrap_or_else(|| "default".into())
}

fn resolve_workdir(path: Option<PathBuf>) -> anyhow::Result<String> {
    let path = match path {
        Some(path) => path,
        None => std::env::current_dir()?,
    };
    let path = paths::simplify_path(&path.canonicalize()?).into_owned();
    if !path.is_dir() {
        anyhow::bail!("workdir is not a directory: {}", path.display());
    }
    Ok(path.to_string_lossy().into_owned())
}

fn main() -> ExitCode {
    // Hidden ballast child mode, handled before clap.
    let raw: Vec<String> = std::env::args().collect();
    if raw.get(1).map(|s| s == "__ballast").unwrap_or(false) {
        let mut chunk = 64usize;
        if let Some(i) = raw.iter().position(|s| s == "--chunk-mb") {
            if let Some(v) = raw.get(i + 1).and_then(|s| s.parse().ok()) {
                chunk = v;
            }
        }
        return match ballast::run_child(chunk) {
            Ok(()) => ExitCode::SUCCESS,
            Err(_) => ExitCode::FAILURE,
        };
    }

    let cli = Cli::parse();
    let paths = Paths::discover();
    let session = session_of(&cli);
    let pretty = cli.pretty;

    let result: anyhow::Result<i32> = (|| match cli.cmd {
        Cmd::Daemon {
            action: DaemonCmd::Run,
        } => {
            daemon::run()?;
            Ok(0)
        }
        Cmd::Daemon {
            action: DaemonCmd::Start,
        } => {
            let v = call(&paths, Req::Ping)?;
            print_json(&v, pretty);
            Ok(0)
        }
        Cmd::Daemon {
            action: DaemonCmd::Stop,
        } => {
            let v = call(&paths, Req::Stop)?;
            print_json(&v, pretty);
            Ok(0)
        }
        Cmd::Daemon {
            action: DaemonCmd::Status,
        } => {
            let v = call(&paths, Req::Ping)?;
            print_json(&v, pretty);
            Ok(0)
        }
        Cmd::Init => {
            paths.ensure_dirs()?;
            if !paths.config.exists() {
                config::Config::default().save(&paths.config)?;
            }
            let on_path = std::env::var("PATH")
                .map(|p| {
                    std::env::split_paths(&p).any(|d| {
                        let c = d.join("resctl");
                        c.exists() || d.join("resctl.exe").exists()
                    })
                })
                .unwrap_or(false);
            let v = serde_json::json!({
                "config": paths.config, "data_dir": paths.state.parent().unwrap(),
                "on_path": on_path,
                "hint": "add the binary's directory to PATH, then paste `resctl prompt` into your agents' system prompt",
            });
            print_json(&v, pretty);
            Ok(0)
        }
        Cmd::Prompt { lang } => {
            let text = if lang.starts_with("zh") {
                include_str!("../prompt/zh.txt")
            } else {
                include_str!("../prompt/en.txt")
            };
            print!("{text}");
            Ok(0)
        }
        Cmd::Run {
            ram,
            disk,
            workdir,
            eta,
            purpose,
            persistent,
            name,
            cmd,
        } => {
            let workdir = resolve_workdir(workdir)?;
            runwrap::run(
                &paths, &session, name, ram, disk, &workdir, eta, &purpose, persistent, &cmd,
                pretty,
            )
        }
        Cmd::Declare {
            name,
            ram,
            disk,
            workdir,
            eta,
            purpose,
            pid,
            persistent,
        } => {
            let workdir = resolve_workdir(workdir)?;
            let v = call(
                &paths,
                Req::Declare {
                    name,
                    ram_mb: ram,
                    disk_mb: disk,
                    eta_secs: eta,
                    purpose,
                    pid,
                    persistent,
                    workdir,
                    session,
                    caller_pid: std::process::id(),
                },
            )?;
            print_json(&v, pretty);
            Ok(exit_for_status(v["status"].as_str().unwrap_or("")))
        }
        Cmd::Wait { ticket, timeout } => {
            let status = runwrap::wait_for_grant(&paths, &ticket, timeout)?;
            let v = call(&paths, Req::Ticket { ticket })?;
            print_json(&v, pretty);
            Ok(exit_for_status(&status))
        }
        Cmd::Claim { ticket } => {
            let v = call(&paths, Req::Claim { ticket })?;
            print_json(&v, pretty);
            Ok(exit_for_status(v["status"].as_str().unwrap_or("")))
        }
        Cmd::Bind { ticket, pid } => {
            let v = call(&paths, Req::Bind { ticket, pid })?;
            print_json(&v, pretty);
            Ok(0)
        }
        Cmd::Report { ticket, ram } => {
            let v = call(
                &paths,
                Req::Report {
                    ticket,
                    ram_mb: ram,
                },
            )?;
            print_json(&v, pretty);
            Ok(0)
        }
        Cmd::Release {
            ticket,
            note,
            checkpoint,
            kill,
        } => {
            let v = call(
                &paths,
                Req::Release {
                    ticket,
                    note,
                    checkpoint,
                    kill,
                    exit_code: None,
                },
            )?;
            print_json(&v, pretty);
            Ok(0)
        }
        Cmd::Status => {
            let v = call(&paths, Req::Status)?;
            print_json(&v, pretty);
            Ok(0)
        }
        Cmd::Ticket { ticket } => {
            let v = call(&paths, Req::Ticket { ticket })?;
            print_json(&v, pretty);
            Ok(0)
        }
        Cmd::Explain { ticket } => {
            let v = call(&paths, Req::Explain { ticket })?;
            print_json(&v, pretty);
            Ok(0)
        }
        Cmd::Optimize { action } => {
            let v = match action {
                OptimizeCmd::Plan { preset } => optimize::plan_view(preset),
                OptimizeCmd::Apply { preset, confirm } => {
                    let report = optimize::apply_manual(preset, &confirm)?;
                    optimize::append_audit(&paths.events, &report)?;
                    serde_json::to_value(report)?
                }
            };
            print_json(&v, pretty);
            Ok(0)
        }
        Cmd::Clean { action } => {
            let v = match action {
                CleanCmd::Scan {
                    profile,
                    output,
                    max_candidates,
                } => {
                    let plan =
                        cleanup::scan(profile, max_candidates, optimize::platform_is_elevated())?;
                    if let Some(path) = output {
                        cleanup::write_plan(&path, &plan)?;
                        let mut view = cleanup::plan_view(&plan);
                        view["plan_path"] = serde_json::json!(path);
                        view
                    } else {
                        cleanup::plan_view(&plan)
                    }
                }
                CleanCmd::Apply { plan, confirm } => {
                    if confirm != "CLEAN" {
                        anyhow::bail!("confirmation token must be exactly CLEAN");
                    }
                    let plan = cleanup::read_plan(&plan)?;
                    let report = cleanup::apply_delete(&plan)?;
                    cleanup::append_audit(&paths.events, &report)?;
                    serde_json::to_value(report)?
                }
            };
            print_json(&v, pretty);
            Ok(0)
        }
        Cmd::Confirm { code } => {
            let v = call(
                &paths,
                Req::Confirm {
                    code,
                    caller_pid: std::process::id(),
                },
            )?;
            print_json(&v, pretty);
            Ok(exit_for_status(v["status"].as_str().unwrap_or("")))
        }
        Cmd::Deny { code } => {
            let v = call(
                &paths,
                Req::Deny {
                    code,
                    caller_pid: std::process::id(),
                },
            )?;
            print_json(&v, pretty);
            Ok(0)
        }
        Cmd::Checkpoint { action } => {
            let v = match action {
                CkptCmd::List => call(&paths, Req::CheckpointList)?,
                CkptCmd::Show { ticket } => call(&paths, Req::CheckpointShow { ticket })?,
            };
            print_json(&v, pretty);
            Ok(0)
        }
        Cmd::Config { action } => match action {
            CfgCmd::Path => {
                print_json(&serde_json::json!({"path": paths.config}), pretty);
                Ok(0)
            }
            CfgCmd::Get { key } => {
                let v = call(&paths, Req::ConfigGet { key })?;
                print_json(&v, pretty);
                Ok(0)
            }
            CfgCmd::Set { key, value } => {
                let v = call(&paths, Req::ConfigSet { key, value })?;
                print_json(&v, pretty);
                Ok(0)
            }
        },
    })();

    match result {
        Ok(code) => ExitCode::from(code as u8),
        Err(e) => {
            eprintln!("{}", serde_json::json!({"error": e.to_string()}));
            ExitCode::from(1)
        }
    }
}
