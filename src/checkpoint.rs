// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 StarsailsClover
//! Checkpoints: resume context for the next agent session.

use crate::model::Lease;
use crate::paths::{iso_utc, now_secs, Paths};
use anyhow::Result;
use std::path::PathBuf;

pub fn write(
    paths: &Paths,
    lease: &Lease,
    reason: &str,
    payload_path: Option<String>,
    note: Option<String>,
    exit_code: Option<i32>,
) -> Result<PathBuf> {
    std::fs::create_dir_all(&paths.checkpoints)?;
    let ended = lease.ended_at.unwrap_or_else(now_secs);
    let rec = serde_json::json!({
        "ticket": lease.id,
        "session": lease.session,
        "name": lease.name,
        "pid": lease.pid,
        "purpose": lease.purpose,
        "note": note.or_else(|| lease.note.clone()),
        "estimate": {"ram_mb": lease.ram_mb, "disk_mb": lease.disk_mb},
        "actual": {"ram_peak_mb": lease.actual_peak_mb, "ram_last_mb": lease.actual_last_mb},
        "started_at": iso_utc(lease.bound_at.or(lease.granted_at).unwrap_or(lease.created_at)),
        "ended_at": iso_utc(ended),
        "started_at_unix": lease.bound_at.or(lease.granted_at).unwrap_or(lease.created_at),
        "ended_at_unix": ended,
        "exit_code": exit_code.or(lease.exit_code),
        "payload_path": payload_path,
        "reason": reason,
    });
    let p = paths.checkpoints.join(format!("{}.json", lease.id));
    let tmp = p.with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_string_pretty(&rec)?)?;
    std::fs::rename(&tmp, &p)?;
    Ok(p)
}

pub fn list(paths: &Paths) -> Result<serde_json::Value> {
    let mut out = Vec::new();
    if paths.checkpoints.exists() {
        for e in std::fs::read_dir(&paths.checkpoints)? {
            let e = e?;
            let p = e.path();
            if p.extension().map(|x| x == "json").unwrap_or(false) {
                if let Ok(s) = std::fs::read_to_string(&p) {
                    if let Ok(v) = serde_json::from_str::<serde_json::Value>(&s) {
                        out.push(v);
                    }
                }
            }
        }
    }
    out.sort_by(|a, b| {
        b["ended_at_unix"]
            .as_u64()
            .unwrap_or(0)
            .cmp(&a["ended_at_unix"].as_u64().unwrap_or(0))
    });
    Ok(serde_json::json!({"checkpoints": out}))
}

pub fn show(paths: &Paths, ticket: &str) -> Result<serde_json::Value> {
    let p = paths.checkpoints.join(format!("{}.json", ticket));
    if !p.exists() {
        anyhow::bail!("no checkpoint for {ticket}");
    }
    Ok(serde_json::from_str(&std::fs::read_to_string(p)?)?)
}
