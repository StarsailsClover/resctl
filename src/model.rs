// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 StarsailsClover
//! Lease / ticket data model.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LeaseState {
    Queued,
    Offered,
    AwaitingConfirm,
    Granted,
    Bound,
    Released,
    Forfeited,
    Denied,
    Expired,
}

impl LeaseState {
    pub fn is_active(self) -> bool {
        matches!(
            self,
            LeaseState::Queued
                | LeaseState::Offered
                | LeaseState::AwaitingConfirm
                | LeaseState::Granted
                | LeaseState::Bound
        )
    }
    /// States whose estimate counts against the budget.
    pub fn is_committed(self) -> bool {
        matches!(self, LeaseState::Granted | LeaseState::Bound)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Pool {
    General,
    Prealloc,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    OneShot,
    Persistent,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Lease {
    pub id: String,
    pub session: String,
    pub kind: Kind,
    pub state: LeaseState,
    pub name: String,
    pub pid: Option<u32>,
    pub pid_start: Option<u64>,
    pub ram_mb: u64,
    pub disk_mb: u64,
    #[serde(default = "default_workdir")]
    pub workdir: String,
    pub purpose: String,
    pub eta_secs: u64,
    pub actual_peak_mb: u64,
    pub actual_last_mb: u64,
    pub pool: Option<Pool>,
    pub code: Option<String>,
    pub created_at: u64,
    pub queued_at: Option<u64>,
    pub offered_at: Option<u64>,
    pub offer_deadline: Option<u64>,
    pub granted_at: Option<u64>,
    pub bound_at: Option<u64>,
    pub ttl_deadline: Option<u64>,
    pub ended_at: Option<u64>,
    pub end_reason: Option<String>,
    pub exit_code: Option<i32>,
    pub checkpoint_path: Option<String>,
    pub note: Option<String>,
    pub caller_pid: Option<u32>,
}

fn default_workdir() -> String {
    std::env::current_dir()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|_| ".".into())
}

impl Lease {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        id: String,
        session: String,
        kind: Kind,
        name: String,
        ram_mb: u64,
        disk_mb: u64,
        workdir: String,
        purpose: String,
        eta_secs: u64,
        now: u64,
    ) -> Lease {
        Lease {
            id,
            session,
            kind,
            state: LeaseState::Queued,
            name,
            pid: None,
            pid_start: None,
            ram_mb,
            disk_mb,
            workdir,
            purpose,
            eta_secs,
            actual_peak_mb: 0,
            actual_last_mb: 0,
            pool: None,
            code: None,
            created_at: now,
            queued_at: Some(now),
            offered_at: None,
            offer_deadline: None,
            granted_at: None,
            bound_at: None,
            ttl_deadline: None,
            ended_at: None,
            end_reason: None,
            exit_code: None,
            checkpoint_path: None,
            note: None,
            caller_pid: None,
        }
    }

    /// RAM headroom this lease still holds against the budget.
    pub fn committed_ram_mb(&self) -> u64 {
        if !self.state.is_committed() {
            return 0;
        }
        if self.state == LeaseState::Bound {
            self.ram_mb.saturating_sub(self.actual_last_mb)
        } else {
            self.ram_mb
        }
    }

    pub fn committed_disk_mb(&self) -> u64 {
        if self.state.is_committed() {
            self.disk_mb
        } else {
            0
        }
    }

    /// Public view for `status` / `ticket` — never exposes confirmation codes.
    pub fn public_view(&self, now: u64) -> serde_json::Value {
        serde_json::json!({
            "ticket": self.id,
            "session": self.session,
            "kind": self.kind,
            "state": self.state,
            "name": self.name,
            "pid": self.pid,
            "ram_mb": self.ram_mb,
            "disk_mb": self.disk_mb,
            "workdir": self.workdir,
            "purpose": self.purpose,
            "eta_secs": self.eta_secs,
            "actual_peak_mb": self.actual_peak_mb,
            "actual_last_mb": self.actual_last_mb,
            "pool": self.pool,
            "created_at": self.created_at,
            "offer_deadline": self.offer_deadline,
            "ttl_deadline": self.ttl_deadline,
            "waiting_secs": self.queued_at.map(|q| now.saturating_sub(q)),
            "end_reason": self.end_reason,
            "checkpoint_path": self.checkpoint_path,
        })
    }
}

pub fn new_ticket_id() -> String {
    let u = uuid::Uuid::new_v4().simple().to_string();
    format!("t-{}", &u[..8])
}

/// Unambiguous lowercase alphanumerics (no 0/o/1/l).
const CODE_CHARSET: &[u8] = b"abcdefghjkmnpqrstuvwxyz23456789";

pub fn gen_code(len: usize) -> String {
    use rand::Rng;
    let mut rng = rand::thread_rng();
    (0..len)
        .map(|_| CODE_CHARSET[rng.gen_range(0..CODE_CHARSET.len())] as char)
        .collect()
}

pub fn gen_token() -> String {
    use rand::Rng;
    let mut rng = rand::thread_rng();
    (0..32)
        .map(|_| format!("{:02x}", rng.gen::<u8>()))
        .collect()
}

/// Normalize a process name for matching: lowercase, strip .exe.
pub fn norm_name(n: &str) -> String {
    let l = n.to_lowercase();
    l.strip_suffix(".exe").unwrap_or(&l).to_string()
}

pub fn name_matches(declared: &str, actual: &str) -> bool {
    let d = norm_name(declared);
    let a = norm_name(actual);
    d == a || a.contains(&d) || d.contains(&a)
}
