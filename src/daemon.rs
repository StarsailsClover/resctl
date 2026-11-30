// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 StarsailsClover
//! Per-user daemon: admission control, queue, lifecycle clocks, ballast,
//! confirmation codes, persistence and crash recovery.

use crate::ballast::BallastCtl;
use crate::checkpoint;
use crate::cleanup;
use crate::config::Config;
use crate::metrics::Metrics;
use crate::model::*;
use crate::optimize;
use crate::paths::{now_secs, Paths};
use crate::proto::{Envelope, Req, Resp};
use anyhow::Result;
use fs2::FileExt;
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::sync::{Arc, Mutex};

pub struct Inner {
    pub cfg: Config,
    pub leases: HashMap<String, Lease>,
    pub queue: Vec<String>,
    pub metrics: Metrics,
    pub ballast: Option<BallastCtl>,
    pub confirm_attempts: Vec<u64>,
    pub paths: Paths,
    pub token: String,
    pub dirty: bool,
    pub last_optimizer_at: u64,
    pub last_optimizer: Option<serde_json::Value>,
    pub last_cleanup_at: u64,
    pub last_cleanup: Option<serde_json::Value>,
}

#[derive(serde::Serialize, serde::Deserialize, Default)]
struct Persisted {
    leases: Vec<Lease>,
    queue: Vec<String>,
}

#[derive(Debug, Clone, serde::Serialize)]
struct AdmissionDecision {
    allowed: bool,
    pool: Option<Pool>,
    blocked_by: Vec<String>,
    workdir: String,
    disk_root: Option<String>,
    ram_used_mb: u64,
    ram_budget_mb: u64,
    ram_committed_mb: u64,
    ram_requested_mb: u64,
    ram_shortfall_mb: u64,
    disk_available_mb: u64,
    disk_free_after_mb: u64,
    disk_committed_mb: u64,
    disk_requested_mb: u64,
    disk_min_free_mb: u64,
    disk_shortfall_mb: u64,
    system_disk_root: Option<String>,
    system_disk_available_mb: u64,
    system_disk_committed_mb: u64,
    system_disk_free_after_mb: u64,
    system_disk_shortfall_mb: u64,
}

impl Inner {
    fn event(&self, event: &str, ticket: &str, detail: serde_json::Value) {
        let rec = serde_json::json!({
            "ts": now_secs(), "iso": crate::paths::iso_utc(now_secs()),
            "event": event, "ticket": ticket, "detail": detail,
        });
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.paths.events)
        {
            let _ = writeln!(f, "{}", serde_json::to_string(&rec).unwrap());
        }
    }

    fn persist(&mut self) {
        if !self.dirty {
            return;
        }
        let p = Persisted {
            leases: self.leases.values().cloned().collect(),
            queue: self.queue.clone(),
        };
        if let Ok(s) = serde_json::to_string(&p) {
            let tmp = self.paths.state.with_extension("json.tmp");
            if std::fs::write(&tmp, s).is_ok() {
                let _ = std::fs::rename(&tmp, &self.paths.state);
            }
        }
        self.dirty = false;
    }

    fn ram_commitments_mb(&self) -> u64 {
        self.leases.values().map(|l| l.committed_ram_mb()).sum()
    }

    fn disk_commitments_mb(&self, workdir: &str) -> u64 {
        let target_key = self.metrics.disk_key(Path::new(workdir));
        self.leases
            .values()
            .filter(|l| {
                let lease_key = self.metrics.disk_key(Path::new(&l.workdir));
                match (&target_key, &lease_key) {
                    (Some(a), Some(b)) => a == b,
                    _ => true,
                }
            })
            .map(|l| l.committed_disk_mb())
            .sum()
    }

    /// Explain and evaluate projected usage for the task's target volume.
    fn evaluate(&self, name: &str, ram: u64, disk: u64, workdir: &str) -> AdmissionDecision {
        let total = self.metrics.total_ram_mb();
        let budget = self.cfg.ram_budget_mb(total);
        let used = self.metrics.used_ram_mb();
        let ram_committed = self.ram_commitments_mb();
        let disk_committed = self.disk_commitments_mb(workdir);
        let disk_avail = self.metrics.disk_avail_mb(Path::new(workdir));
        let disk_root = self.metrics.disk_key(Path::new(workdir));
        let system_disk_root = self.metrics.disk_key(&self.paths.state);
        let system_disk_avail = self.metrics.disk_avail_mb(&self.paths.state);
        let same_disk = disk_root == system_disk_root;
        let system_disk_committed = if same_disk {
            disk_committed
        } else {
            self.disk_commitments_mb(&self.paths.state.to_string_lossy())
        };
        let ram_projected = used.saturating_add(ram_committed).saturating_add(ram);
        let disk_free_after = disk_avail.saturating_sub(disk_committed.saturating_add(disk));
        let system_disk_free_after = if same_disk {
            disk_free_after
        } else {
            system_disk_avail.saturating_sub(system_disk_committed)
        };
        let disk_min_free = self.cfg.thresholds.disk_min_free_mb;
        let disk_ok = disk_free_after >= disk_min_free;
        let system_disk_ok = system_disk_free_after >= disk_min_free;
        let held = self.ballast.as_ref().map(|b| b.held_mb).unwrap_or(0);
        let prealloc_ok =
            self.cfg.prealloc.enabled && self.cfg.whitelist_match(name) && ram > 0 && held >= ram;
        let ram_ok = ram_projected <= budget || prealloc_ok;
        let pool = if disk_ok && system_disk_ok && ram_ok {
            if prealloc_ok {
                Some(Pool::Prealloc)
            } else {
                Some(Pool::General)
            }
        } else {
            None
        };
        let mut blocked_by = Vec::new();
        if !ram_ok {
            blocked_by.push("ram".to_string());
        }
        blocked_by.extend(disk_blockers(
            disk_free_after,
            system_disk_free_after,
            same_disk,
            disk_min_free,
        ));
        AdmissionDecision {
            allowed: pool.is_some(),
            pool,
            blocked_by,
            workdir: workdir.to_string(),
            disk_root,
            ram_used_mb: used,
            ram_budget_mb: budget,
            ram_committed_mb: ram_committed,
            ram_requested_mb: ram,
            ram_shortfall_mb: ram_projected.saturating_sub(budget),
            disk_available_mb: disk_avail,
            disk_free_after_mb: disk_free_after,
            disk_committed_mb: disk_committed,
            disk_requested_mb: disk,
            disk_min_free_mb: disk_min_free,
            disk_shortfall_mb: disk_min_free.saturating_sub(disk_free_after),
            system_disk_root,
            system_disk_available_mb: system_disk_avail,
            system_disk_committed_mb: system_disk_committed,
            system_disk_free_after_mb: system_disk_free_after,
            system_disk_shortfall_mb: disk_min_free.saturating_sub(system_disk_free_after),
        }
    }

    fn optimizer_view(&self) -> serde_json::Value {
        serde_json::json!({
            "enabled": self.cfg.optimizer.enabled,
            "preset": self.cfg.optimizer.preset,
            "auto_policy": "conservative-only",
            "cooldown_secs": self.cfg.optimizer.cooldown_secs,
            "min_shortfall_mb": self.cfg.optimizer.min_shortfall_mb,
            "last_attempt_at": self.last_optimizer_at,
            "last_result": &self.last_optimizer,
            "cleanup": self.cleanup_view(),
        })
    }

    fn cleanup_view(&self) -> serde_json::Value {
        serde_json::json!({
            "enabled": self.cfg.optimizer.enabled && self.cfg.optimizer.cleanup_enabled,
            "profile": self.cfg.optimizer.cleanup_profile,
            "cooldown_secs": self.cfg.optimizer.cleanup_cooldown_secs,
            "max_candidates": self.cfg.optimizer.cleanup_max_candidates,
            "protected_category": "computer_usage_traces",
            "last_attempt_at": self.last_cleanup_at,
            "last_result": &self.last_cleanup,
        })
    }

    fn maybe_auto_optimize(&mut self, now: u64) {
        let cfg = self.cfg.optimizer.clone();
        if !cfg.enabled {
            return;
        }
        if self.last_optimizer_at != 0
            && now.saturating_sub(self.last_optimizer_at) < cfg.cooldown_secs
        {
            return;
        }

        let total = self.metrics.total_ram_mb();
        let budget = self.cfg.ram_budget_mb(total);
        let committed = self.ram_commitments_mb();
        let max_shortfall = self
            .metrics
            .used_ram_mb()
            .saturating_add(committed)
            .saturating_sub(budget);
        if max_shortfall < cfg.min_shortfall_mb {
            return;
        }

        self.last_optimizer_at = now;
        let (success, result) = match optimize::apply_auto(cfg.preset) {
            Ok(report) => {
                let success = report.success;
                (
                    success,
                    serde_json::to_value(report)
                        .unwrap_or_else(|error| serde_json::json!({"error": error.to_string()})),
                )
            }
            Err(error) => (
                false,
                serde_json::json!({
                    "trigger": "auto",
                    "preset": cfg.preset,
                    "success": false,
                    "error": error.to_string(),
                }),
            ),
        };
        self.event(
            "optimizer_auto",
            "-",
            serde_json::json!({
                "success": success,
                "shortfall_mb": max_shortfall,
                "result": &result,
            }),
        );
        self.last_optimizer = Some(result);
        self.metrics.refresh_memory();
    }

    fn maybe_auto_cleanup(&mut self, now: u64) {
        let cfg = self.cfg.optimizer.clone();
        if !cfg.enabled || !cfg.cleanup_enabled || !cleanup::supported() {
            return;
        }
        if self.last_cleanup_at != 0
            && now.saturating_sub(self.last_cleanup_at) < cfg.cleanup_cooldown_secs
        {
            return;
        }

        let disk_avail = self.metrics.disk_avail_mb(&self.paths.state);
        if disk_avail >= self.cfg.thresholds.disk_min_free_mb {
            return;
        }

        self.last_cleanup_at = now;
        let result = cleanup::scan(
            cfg.cleanup_profile,
            cfg.cleanup_max_candidates,
            optimize::platform_is_elevated(),
        )
        .and_then(|plan| {
            let files = plan.total_files;
            let bytes = plan.total_bytes;
            let scan_errors = plan.scan_errors;
            cleanup::apply_delete(&plan).map(|report| {
                serde_json::json!({
                    "trigger": "auto",
                    "profile": report.profile,
                    "success": report.bytes_processed > 0 || report.attempted == 0,
                    "partial": report.succeeded > 0 && report.failed > 0,
                    "files": files,
                    "reclaimable_bytes": bytes,
                    "scan_errors": scan_errors,
                    "attempted": report.attempted,
                    "succeeded": report.succeeded,
                    "failed": report.failed,
                    "bytes_processed": report.bytes_processed,
                    "protected_category": report.protected_category,
                })
            })
        });
        let value = match result {
            Ok(value) => value,
            Err(error) => serde_json::json!({
                "trigger": "auto",
                "profile": cfg.cleanup_profile,
                "success": false,
                "error": error.to_string(),
                "protected_category": "computer_usage_traces",
            }),
        };
        let success = value["success"].as_bool().unwrap_or(false);
        self.event(
            "cleanup_auto",
            "-",
            serde_json::json!({
                "success": success,
                "disk_available_mb": disk_avail,
                "result": &value,
            }),
        );
        self.last_cleanup = Some(value);
        self.metrics.refresh_disks();
    }

    fn grant(&mut self, ticket: &str, pool: Pool) {
        let now = now_secs();
        let ram = {
            let l = self.leases.get_mut(ticket).unwrap();
            l.state = LeaseState::Granted;
            l.granted_at = Some(now);
            l.pool = Some(pool);
            l.queued_at = None;
            l.ram_mb
        };
        self.queue.retain(|t| t != ticket);
        if pool == Pool::Prealloc {
            if let Some(b) = self.ballast.as_mut() {
                let _ = b.release_for_grant(ram);
            }
        }
        self.event("granted", ticket, serde_json::json!({"pool": pool}));
        self.dirty = true;
    }

    fn offer(&mut self, ticket: &str, pool: Pool) {
        let now = now_secs();
        let window = self.cfg.queue.offer_window_secs;
        let l = self.leases.get_mut(ticket).unwrap();
        l.state = LeaseState::Offered;
        l.offered_at = Some(now);
        l.offer_deadline = Some(now + window);
        l.pool = Some(pool);
        self.queue.retain(|t| t != ticket);
        self.event(
            "offered",
            ticket,
            serde_json::json!({"deadline": now + window}),
        );
        self.dirty = true;
    }

    #[allow(clippy::too_many_arguments)]
    fn end(
        &mut self,
        ticket: &str,
        state: LeaseState,
        reason: &str,
        cp: bool,
        note: Option<String>,
        payload: Option<String>,
        exit_code: Option<i32>,
    ) {
        let now = now_secs();
        let path = {
            let l = self.leases.get_mut(ticket).unwrap();
            l.state = state;
            l.ended_at = Some(now);
            l.end_reason = Some(reason.to_string());
            if note.is_some() {
                l.note = note.clone();
            }
            if exit_code.is_some() {
                l.exit_code = exit_code;
            }
            if cp {
                checkpoint::write(&self.paths, l, reason, payload, note, exit_code)
                    .ok()
                    .map(|p| p.to_string_lossy().into_owned())
            } else {
                None
            }
        };
        if let Some(p) = path {
            self.leases.get_mut(ticket).unwrap().checkpoint_path = Some(p);
        }
        self.queue.retain(|t| t != ticket);
        self.event(reason, ticket, serde_json::json!({"state": state}));
        self.dirty = true;
    }

    fn ballast_desired(&self) -> u64 {
        if !self.cfg.prealloc.enabled {
            return 0;
        }
        let total = self.metrics.total_ram_mb();
        let budget = self.cfg.ram_budget_mb(total);
        let held = self.ballast.as_ref().map(|b| b.held_mb).unwrap_or(0);
        let used_excl = self.metrics.used_ram_mb().saturating_sub(held);
        let outstanding: u64 = self
            .leases
            .values()
            .filter(|l| l.pool == Some(Pool::Prealloc))
            .map(|l| l.committed_ram_mb())
            .sum();
        let cap = budget.saturating_sub(used_excl + self.cfg.ballast.safety_mb);
        if self.cfg.prealloc.fill_to_threshold {
            cap.saturating_sub(outstanding)
        } else {
            self.cfg
                .prealloc
                .ram_mb
                .saturating_sub(outstanding)
                .min(cap)
        }
    }

    fn promote(&mut self) {
        if self.queue.is_empty() {
            return;
        }
        let now = now_secs();
        let head = self.queue[0].clone();
        let head_age = self
            .leases
            .get(&head)
            .and_then(|l| l.queued_at)
            .map(|q| now.saturating_sub(q))
            .unwrap_or(0);
        let starved = head_age > self.cfg.queue.starvation_secs;
        let candidates: Vec<String> = if self.cfg.queue.policy == "fifo" || starved {
            vec![head]
        } else {
            self.queue.clone()
        };
        for t in candidates {
            let (name, ram, disk, workdir) = {
                let l = &self.leases[&t];
                (l.name.clone(), l.ram_mb, l.disk_mb, l.workdir.clone())
            };
            if let Some(pool) = self.evaluate(&name, ram, disk, &workdir).pool {
                self.offer(&t, pool);
                break; // one offer per tick; offered quota is re-checked at claim
            }
        }
    }

    fn tick(&mut self) {
        let now = now_secs();
        if now.saturating_sub(self.metrics.last_mem_refresh) >= self.cfg.daemon.poll_secs.max(1) {
            self.metrics.refresh_memory();
            self.metrics.refresh_processes();
            // measure bound processes; auto-release ones that exited silently
            let bound: Vec<(String, u32)> = self
                .leases
                .values()
                .filter(|l| l.state == LeaseState::Bound)
                .filter_map(|l| l.pid.map(|p| (l.id.clone(), p)))
                .collect();
            for (t, pid) in bound {
                match self.metrics.process_info(pid) {
                    Some((rss, _start)) => {
                        let l = self.leases.get_mut(&t).unwrap();
                        l.actual_last_mb = rss;
                        l.actual_peak_mb = l.actual_peak_mb.max(rss);
                        self.dirty = true;
                    }
                    None => {
                        self.end(
                            &t,
                            LeaseState::Released,
                            "process_exited",
                            true,
                            None,
                            None,
                            None,
                        );
                    }
                }
            }
        }
        if now.saturating_sub(self.metrics.last_disk_refresh) >= 10 {
            self.metrics.refresh_disks();
        }

        // offer windows: silence = forfeit
        let expired_offers: Vec<String> = self
            .leases
            .values()
            .filter(|l| {
                l.state == LeaseState::Offered && l.offer_deadline.map(|d| now > d).unwrap_or(false)
            })
            .map(|l| l.id.clone())
            .collect();
        for t in expired_offers {
            self.end(
                &t,
                LeaseState::Forfeited,
                "offer_window_expired",
                false,
                None,
                None,
                None,
            );
        }

        // bind windows
        let bw = self.cfg.queue.bind_window_secs;
        let stale_grants: Vec<String> = self
            .leases
            .values()
            .filter(|l| {
                l.state == LeaseState::Granted
                    && l.granted_at.map(|g| now > g + bw).unwrap_or(false)
            })
            .map(|l| l.id.clone())
            .collect();
        for t in stale_grants {
            self.end(
                &t,
                LeaseState::Forfeited,
                "bind_window_expired",
                false,
                None,
                None,
                None,
            );
        }

        // confirmation timeouts
        let ct = self.cfg.persistent.confirm_timeout_secs;
        let stale_confirms: Vec<String> = self
            .leases
            .values()
            .filter(|l| l.state == LeaseState::AwaitingConfirm && now > l.created_at + ct)
            .map(|l| l.id.clone())
            .collect();
        for t in stale_confirms {
            self.end(
                &t,
                LeaseState::Denied,
                "confirm_timeout",
                false,
                None,
                None,
                None,
            );
        }

        // lease TTL (one-shot only)
        let on_expire = self.cfg.lease.on_expire.clone();
        let expired: Vec<String> = self
            .leases
            .values()
            .filter(|l| {
                l.state == LeaseState::Bound
                    && l.kind == Kind::OneShot
                    && l.ttl_deadline.map(|d| now > d).unwrap_or(false)
            })
            .map(|l| l.id.clone())
            .collect();
        for t in expired {
            if on_expire == "kill" {
                let pid = self.leases[&t].pid;
                if let Some(pid) = pid {
                    self.metrics.terminate(pid);
                }
                let now2 = now_secs();
                let l = self.leases.get_mut(&t).unwrap();
                l.state = LeaseState::Expired;
                l.ended_at = Some(now2);
                self.event("ttl_expired", &t, serde_json::json!({"action": "kill"}));
                self.dirty = true;
            } else {
                let l = self.leases.get_mut(&t).unwrap();
                if l.end_reason.is_none() {
                    l.end_reason = Some("expired_notified".into());
                    self.event("ttl_expired", &t, serde_json::json!({"action": "notify"}));
                    self.dirty = true;
                }
            }
        }
        // finalize reaped processes (hard kill after 5s grace)
        let reaping: Vec<(String, Option<u32>, u64)> = self
            .leases
            .values()
            .filter(|l| l.state == LeaseState::Expired)
            .map(|l| (l.id.clone(), l.pid, l.ended_at.unwrap_or(now)))
            .collect();
        for (t, pid, ended) in reaping {
            let alive = pid.map(|p| self.metrics.process_alive(p)).unwrap_or(false);
            if !alive || now > ended + 5 {
                if alive {
                    if let Some(p) = pid {
                        self.metrics.kill(p);
                    }
                }
                self.end(&t, LeaseState::Released, "expired", true, None, None, None);
            }
        }

        self.maybe_auto_optimize(now);
        self.maybe_auto_cleanup(now);
        self.promote();

        // ballast lifecycle
        if self.cfg.prealloc.enabled {
            let need_spawn = match self.ballast.as_mut() {
                None => true,
                Some(b) => !b.alive(),
            };
            if need_spawn {
                let backoff = self
                    .ballast
                    .as_ref()
                    .map(|b| b.crashed_recently(30))
                    .unwrap_or(false);
                if !backoff {
                    self.ballast = BallastCtl::spawn(self.cfg.ballast.chunk_mb.max(1)).ok();
                }
            }
            let desired = self.ballast_desired();
            if let Some(b) = self.ballast.as_mut() {
                if !b.reconcile(desired) {
                    self.ballast = None;
                }
            }
        } else if self.ballast.is_some() {
            if let Some(mut b) = self.ballast.take() {
                b.shutdown();
            }
        }

        self.persist();
    }
}

fn handle(inner: &mut Inner, req: Req) -> Resp {
    let now = now_secs();
    match req {
        Req::Ping => Resp::ok(serde_json::json!({"pong": true, "pid": std::process::id()})),
        Req::Declare {
            name,
            ram_mb,
            disk_mb,
            eta_secs,
            purpose,
            pid,
            persistent,
            workdir,
            session,
            caller_pid,
        } => {
            if name.trim().is_empty() {
                return Resp::err("name is required");
            }
            let id = new_ticket_id();
            let kind = if persistent {
                Kind::Persistent
            } else {
                Kind::OneShot
            };
            let mut lease = Lease::new(
                id.clone(),
                session,
                kind,
                name.clone(),
                ram_mb,
                disk_mb,
                workdir,
                purpose,
                eta_secs,
                now,
            );
            lease.caller_pid = Some(caller_pid);
            if persistent && inner.cfg.persistent.confirm == "deny" {
                lease.state = LeaseState::Denied;
                lease.ended_at = Some(now);
                lease.end_reason = Some("persistent_disabled".into());
                inner.leases.insert(id.clone(), lease);
                inner.dirty = true;
                return Resp::ok(
                    serde_json::json!({"ticket": id, "status": "denied", "reason": "persistent_disabled"}),
                );
            }
            if persistent {
                let mut code = gen_code(3);
                while inner.leases.values().any(|l| {
                    l.state == LeaseState::AwaitingConfirm
                        && l.code.as_deref() == Some(code.as_str())
                }) {
                    code = gen_code(3);
                }
                lease.state = LeaseState::AwaitingConfirm;
                lease.code = Some(code.clone());
                lease.queued_at = None;
                inner.leases.insert(id.clone(), lease);
                inner.event(
                    "awaiting_confirm",
                    &id,
                    serde_json::json!({"caller_pid": caller_pid}),
                );
                inner.dirty = true;
                inner.persist();
                return Resp::ok(serde_json::json!({
                    "ticket": id, "status": "awaiting_confirm", "code": code,
                    "confirm_timeout_secs": inner.cfg.persistent.confirm_timeout_secs,
                    "hint": format!("ask the human owner to run: resctl confirm {code}"),
                }));
            }
            let decision = inner.evaluate(&name, ram_mb, disk_mb, &lease.workdir);
            let pool = decision.pool;
            inner.leases.insert(id.clone(), lease);
            match pool {
                Some(pool) => {
                    inner.grant(&id, pool);
                    if let Some(pid) = pid {
                        let _ = do_bind(inner, &id, pid);
                    }
                }
                None => {
                    inner.queue.push(id.clone());
                    inner.event(
                        "queued",
                        &id,
                        serde_json::json!({"position": inner.queue.len()}),
                    );
                    inner.dirty = true;
                }
            }
            inner.persist();
            Resp::ok(declare_view(inner, &id))
        }
        Req::Claim { ticket } => {
            let l = match inner.leases.get(&ticket) {
                Some(l) => l.clone(),
                None => return Resp::err(format!("unknown ticket {ticket}")),
            };
            if l.state == LeaseState::Granted || l.state == LeaseState::Bound {
                return Resp::ok(declare_view(inner, &ticket));
            }
            if l.state != LeaseState::Offered {
                return Resp::err(format!("ticket not offered (state {:?})", l.state));
            }
            if l.offer_deadline.map(|d| now > d).unwrap_or(false) {
                inner.end(
                    &ticket,
                    LeaseState::Forfeited,
                    "offer_window_expired",
                    false,
                    None,
                    None,
                    None,
                );
                return Resp::ok(declare_view(inner, &ticket));
            }
            match inner
                .evaluate(&l.name, l.ram_mb, l.disk_mb, &l.workdir)
                .pool
            {
                Some(pool) => {
                    inner.grant(&ticket, pool);
                    inner.persist();
                    Resp::ok(declare_view(inner, &ticket))
                }
                None => {
                    let l = inner.leases.get_mut(&ticket).unwrap();
                    l.state = LeaseState::Queued;
                    l.queued_at = Some(now);
                    l.offer_deadline = None;
                    inner.queue.insert(0, ticket.clone());
                    inner.dirty = true;
                    inner.persist();
                    Resp::ok(declare_view(inner, &ticket))
                }
            }
        }
        Req::Bind { ticket, pid } => match do_bind(inner, &ticket, pid) {
            Ok(()) => {
                inner.persist();
                Resp::ok(declare_view(inner, &ticket))
            }
            Err(e) => Resp::err(e.to_string()),
        },
        Req::Report { ticket, ram_mb } => match inner.leases.get_mut(&ticket) {
            Some(l) if l.state == LeaseState::Bound => {
                l.actual_last_mb = ram_mb;
                l.actual_peak_mb = l.actual_peak_mb.max(ram_mb);
                inner.dirty = true;
                Resp::ok(declare_view(inner, &ticket))
            }
            _ => Resp::err("ticket not bound"),
        },
        Req::Release {
            ticket,
            note,
            checkpoint: payload,
            kill,
            exit_code,
        } => {
            let l = match inner.leases.get(&ticket) {
                Some(l) => l.clone(),
                None => return Resp::err(format!("unknown ticket {ticket}")),
            };
            if l.state == LeaseState::Released {
                return Resp::ok(declare_view(inner, &ticket)); // idempotent
            }
            if !l.state.is_active() {
                return Resp::err(format!("ticket already ended (state {:?})", l.state));
            }
            if l.state == LeaseState::Bound {
                if let Some(pid) = l.pid {
                    if inner.metrics.process_alive(pid) {
                        if !kill {
                            return Resp::err(
                                "process still running; stop it first or pass --kill",
                            );
                        }
                        inner.metrics.terminate(pid);
                        inner.metrics.kill(pid);
                    }
                }
            }
            inner.end(
                &ticket,
                LeaseState::Released,
                "released",
                true,
                note,
                payload,
                exit_code,
            );
            inner.promote();
            inner.persist();
            Resp::ok(declare_view(inner, &ticket))
        }
        Req::Status => Resp::ok(status_view(inner)),
        Req::Ticket { ticket } => match inner.leases.get(&ticket) {
            Some(l) => Resp::ok(l.public_view(now)),
            None => Resp::err(format!("unknown ticket {ticket}")),
        },
        Req::Explain { ticket } => match inner.leases.get(&ticket) {
            Some(l) => {
                let mut v = l.public_view(now);
                v["position"] =
                    serde_json::json!(inner.queue.iter().position(|t| t == &ticket).map(|p| p + 1));
                let decision = inner.evaluate(&l.name, l.ram_mb, l.disk_mb, &l.workdir);
                let ram_blocked = decision.blocked_by.iter().any(|reason| reason == "ram");
                v["admission"] = serde_json::to_value(&decision).unwrap_or(serde_json::Value::Null);
                v["optimizer"] = inner.optimizer_view();
                v["optimizer"]["ram_blocked"] = serde_json::json!(ram_blocked);
                v["optimizer"]["recommended"] = if ram_blocked {
                    serde_json::json!("resctl optimize plan --preset conservative")
                } else {
                    serde_json::Value::Null
                };
                let disk_blocked = decision
                    .blocked_by
                    .iter()
                    .any(|reason| reason == "disk" || reason == "system_disk");
                v["optimizer"]["cleanup"]["disk_blocked"] = serde_json::json!(disk_blocked);
                v["optimizer"]["cleanup"]["recommended"] = if disk_blocked {
                    serde_json::json!("resctl clean scan --profile deep")
                } else {
                    serde_json::Value::Null
                };
                Resp::ok(v)
            }
            None => Resp::err(format!("unknown ticket {ticket}")),
        },
        Req::Confirm { code, caller_pid } => {
            inner
                .confirm_attempts
                .retain(|t| now.saturating_sub(*t) < 60);
            if inner.confirm_attempts.len() >= 5 {
                return Resp::err("too many confirm attempts; wait 60s");
            }
            let code_l = code.to_lowercase();
            let found = inner
                .leases
                .values()
                .find(|l| {
                    l.state == LeaseState::AwaitingConfirm
                        && l.code.as_deref().map(|c| c.to_lowercase()) == Some(code_l.clone())
                })
                .map(|l| l.id.clone());
            match found {
                None => {
                    inner.confirm_attempts.push(now);
                    inner.event(
                        "confirm_invalid",
                        "-",
                        serde_json::json!({"caller_pid": caller_pid}),
                    );
                    Resp::err("invalid code")
                }
                Some(ticket) => {
                    let l = inner.leases[&ticket].clone();
                    match inner
                        .evaluate(&l.name, l.ram_mb, l.disk_mb, &l.workdir)
                        .pool
                    {
                        Some(pool) => {
                            inner.grant(&ticket, pool);
                            inner.event(
                                "owner_confirmed",
                                &ticket,
                                serde_json::json!({"caller_pid": caller_pid}),
                            );
                            inner.persist();
                            Resp::ok(declare_view(inner, &ticket))
                        }
                        None => Resp::err(
                            "capacity insufficient right now; code stays valid, retry shortly",
                        ),
                    }
                }
            }
        }
        Req::Deny { code, caller_pid } => {
            let code_l = code.to_lowercase();
            let found = inner
                .leases
                .values()
                .find(|l| {
                    l.state == LeaseState::AwaitingConfirm
                        && l.code.as_deref().map(|c| c.to_lowercase()) == Some(code_l.clone())
                })
                .map(|l| l.id.clone());
            match found {
                Some(ticket) => {
                    inner.end(
                        &ticket,
                        LeaseState::Denied,
                        "owner_denied",
                        false,
                        None,
                        None,
                        None,
                    );
                    inner.event(
                        "owner_denied",
                        &ticket,
                        serde_json::json!({"caller_pid": caller_pid}),
                    );
                    inner.persist();
                    Resp::ok(declare_view(inner, &ticket))
                }
                None => Resp::err("invalid code"),
            }
        }
        Req::CheckpointList => match checkpoint::list(&inner.paths) {
            Ok(v) => Resp::ok(v),
            Err(e) => Resp::err(e.to_string()),
        },
        Req::CheckpointShow { ticket } => match checkpoint::show(&inner.paths, &ticket) {
            Ok(v) => Resp::ok(v),
            Err(e) => Resp::err(e.to_string()),
        },
        Req::ConfigGet { key } => {
            let v = toml::Value::try_from(&inner.cfg).unwrap();
            match key {
                None => Resp::ok(serde_json::to_value(v).unwrap()),
                Some(k) => match crate::config::dotted_get(&v, &k) {
                    Some(x) => Resp::ok(serde_json::to_value(x).unwrap()),
                    None => Resp::err(format!("unknown key {k}")),
                },
            }
        }
        Req::ConfigSet { key, value } => {
            let mut v = toml::Value::try_from(&inner.cfg).unwrap();
            if let Err(e) =
                crate::config::dotted_set(&mut v, &key, crate::config::parse_value(&value))
            {
                return Resp::err(e.to_string());
            }
            match v.clone().try_into::<Config>() {
                Ok(cfg) => {
                    if let Err(e) = cfg.save(&inner.paths.config) {
                        return Resp::err(e.to_string());
                    }
                    inner.cfg = cfg;
                    inner.event(
                        "config_set",
                        "-",
                        serde_json::json!({"key": key, "value": value}),
                    );
                    Resp::ok(serde_json::json!({"set": key, "value": value}))
                }
                Err(e) => Resp::err(format!("invalid config: {e}")),
            }
        }
        Req::Stop => {
            inner.persist();
            if let Some(mut b) = inner.ballast.take() {
                b.shutdown();
            }
            std::thread::spawn(|| {
                std::thread::sleep(std::time::Duration::from_millis(150));
                std::process::exit(0);
            });
            Resp::ok(serde_json::json!({"stopping": true}))
        }
    }
}

fn disk_blockers(
    target_free_after: u64,
    system_free_after: u64,
    same_disk: bool,
    min_free: u64,
) -> Vec<String> {
    let mut blocked = Vec::new();
    if target_free_after < min_free {
        blocked.push("disk".to_string());
    }
    if !same_disk && system_free_after < min_free {
        blocked.push("system_disk".to_string());
    }
    blocked
}

fn do_bind(inner: &mut Inner, ticket: &str, pid: u32) -> Result<()> {
    let l = inner
        .leases
        .get(ticket)
        .cloned()
        .ok_or_else(|| anyhow::anyhow!("unknown ticket"))?;
    if l.state == LeaseState::Bound && l.pid == Some(pid) {
        return Ok(());
    }
    if l.state != LeaseState::Granted {
        anyhow::bail!("ticket not granted (state {:?})", l.state);
    }
    if inner
        .leases
        .values()
        .any(|o| o.id != ticket && o.state == LeaseState::Bound && o.pid == Some(pid))
    {
        anyhow::bail!("pid {pid} already bound to another lease");
    }
    let (rss, start) = inner
        .metrics
        .process_info(pid)
        .ok_or_else(|| anyhow::anyhow!("process {pid} not found"))?;
    let actual = inner.metrics.process_name(pid).unwrap_or_default();
    if !name_matches(&l.name, &actual) {
        anyhow::bail!(
            "process name mismatch: declared '{}', actual '{}'",
            l.name,
            actual
        );
    }
    let now = now_secs();
    let grace = inner.cfg.lease.grace_secs;
    let l = inner.leases.get_mut(ticket).unwrap();
    l.pid = Some(pid);
    l.pid_start = Some(start);
    l.state = LeaseState::Bound;
    l.bound_at = Some(now);
    l.actual_last_mb = rss;
    l.actual_peak_mb = rss;
    if l.kind == Kind::OneShot {
        l.ttl_deadline = Some(now + l.eta_secs + grace);
    }
    inner.event(
        "bound",
        ticket,
        serde_json::json!({"pid": pid, "rss_mb": rss}),
    );
    inner.dirty = true;
    Ok(())
}

fn declare_view(inner: &Inner, ticket: &str) -> serde_json::Value {
    let l = &inner.leases[ticket];
    let mut v = l.public_view(now_secs());
    v["admission"] = serde_json::to_value(inner.evaluate(&l.name, l.ram_mb, l.disk_mb, &l.workdir))
        .unwrap_or(serde_json::Value::Null);
    v["status"] = serde_json::json!(l.state);
    if l.state == LeaseState::Queued {
        v["position"] =
            serde_json::json!(inner.queue.iter().position(|t| t == ticket).map(|p| p + 1));
        v["offer_window_secs"] = serde_json::json!(inner.cfg.queue.offer_window_secs);
    }
    if l.state == LeaseState::Granted {
        v["bind_window_secs"] = serde_json::json!(inner.cfg.queue.bind_window_secs);
    }
    if let Some(cp) = &l.checkpoint_path {
        v["checkpoint"] = serde_json::json!(cp);
    }
    v
}

fn status_view(inner: &Inner) -> serde_json::Value {
    let now = now_secs();
    let total = inner.metrics.total_ram_mb();
    let queue: Vec<serde_json::Value> = inner
        .queue
        .iter()
        .enumerate()
        .filter_map(|(i, t)| {
            inner.leases.get(t).map(|l| {
            serde_json::json!({"ticket": t, "position": i + 1, "name": l.name, "ram_mb": l.ram_mb,
                "disk_mb": l.disk_mb, "workdir": l.workdir,
                "waiting_secs": l.queued_at.map(|q| now.saturating_sub(q))})
        })
        })
        .collect();
    let awaiting: Vec<serde_json::Value> = inner
        .leases
        .values()
        .filter(|l| l.state == LeaseState::AwaitingConfirm)
        .map(|l| serde_json::json!({"ticket": l.id, "name": l.name, "session": l.session, "created_at": l.created_at}))
        .collect();
    let leases: Vec<serde_json::Value> = inner
        .leases
        .values()
        .filter(|l| l.state.is_active())
        .map(|l| l.public_view(now))
        .collect();
    let mut roots = vec![inner.paths.state.to_string_lossy().into_owned()];
    roots.extend(
        inner
            .leases
            .values()
            .filter(|l| l.state.is_active())
            .map(|l| l.workdir.clone()),
    );
    let mut disk_roots: Vec<(Option<String>, String)> = Vec::new();
    for root in roots {
        let key = inner.metrics.disk_key(Path::new(&root));
        let already_seen = disk_roots
            .iter()
            .any(|(existing, sample)| match (&key, existing) {
                (Some(current), Some(previous)) => current == previous,
                (None, None) => &root == sample,
                _ => false,
            });
        if !already_seen {
            disk_roots.push((key, root));
        }
    }
    let disks: Vec<serde_json::Value> = disk_roots
        .into_iter()
        .map(|(key, root)| {
            let disk_root = key.unwrap_or_else(|| root.clone());
            serde_json::json!({
                "root": disk_root,
                "sample_path": root,
                "available_mb": inner.metrics.disk_avail_mb(Path::new(&root)),
                "min_free_mb": inner.cfg.thresholds.disk_min_free_mb,
            })
        })
        .collect();
    serde_json::json!({
        "daemon_pid": std::process::id(),
        "ram": {"total_mb": total, "used_mb": inner.metrics.used_ram_mb(),
                "available_mb": inner.metrics.available_ram_mb(), "budget_mb": inner.cfg.ram_budget_mb(total)},
        "disk": {"available_mb": inner.metrics.disk_avail_mb(&inner.paths.state),
                 "min_free_mb": inner.cfg.thresholds.disk_min_free_mb},
        "disks": disks,
        "optimizer": inner.optimizer_view(),
        "ballast": {"held_mb": inner.ballast.as_ref().map(|b| b.held_mb).unwrap_or(0),
                    "desired_mb": inner.ballast_desired(),
                    "enabled": inner.cfg.prealloc.enabled,
                    "fill_to_threshold": inner.cfg.prealloc.fill_to_threshold},
        "prealloc": {"enabled": inner.cfg.prealloc.enabled, "ram_mb": inner.cfg.prealloc.ram_mb,
                     "whitelist": inner.cfg.prealloc.whitelist},
        "queue_policy": inner.cfg.queue.policy,
        "offer_window_secs": inner.cfg.queue.offer_window_secs,
        "queue": queue,
        "awaiting_confirm": awaiting,
        "leases": leases,
    })
}

fn recover(inner: &mut Inner) {
    let now = now_secs();
    inner.metrics.refresh_memory();
    inner.metrics.refresh_processes();
    let ids: Vec<String> = inner.leases.keys().cloned().collect();
    for id in ids {
        let l = inner.leases[&id].clone();
        match l.state {
            LeaseState::Bound => {
                let alive = l
                    .pid
                    .map(|p| {
                        inner
                            .metrics
                            .process_info(p)
                            .map(|(_, s)| l.pid_start.map(|ps| ps == s).unwrap_or(true))
                            .unwrap_or(false)
                    })
                    .unwrap_or(false);
                if alive {
                    if let Some((rss, _)) = l.pid.and_then(|p| inner.metrics.process_info(p)) {
                        let m = inner.leases.get_mut(&id).unwrap();
                        m.actual_last_mb = rss;
                        m.actual_peak_mb = m.actual_peak_mb.max(rss);
                    }
                } else {
                    inner.end(
                        &id,
                        LeaseState::Released,
                        "recovered",
                        true,
                        None,
                        None,
                        None,
                    );
                }
            }
            LeaseState::Granted => {
                if l.granted_at
                    .map(|g| now > g + inner.cfg.queue.bind_window_secs)
                    .unwrap_or(true)
                {
                    inner.end(
                        &id,
                        LeaseState::Forfeited,
                        "bind_window_expired",
                        false,
                        None,
                        None,
                        None,
                    );
                }
            }
            LeaseState::Offered => {
                if l.offer_deadline.map(|d| now > d).unwrap_or(true) {
                    inner.end(
                        &id,
                        LeaseState::Forfeited,
                        "offer_window_expired",
                        false,
                        None,
                        None,
                        None,
                    );
                }
            }
            LeaseState::AwaitingConfirm => {
                if now > l.created_at + inner.cfg.persistent.confirm_timeout_secs {
                    inner.end(
                        &id,
                        LeaseState::Denied,
                        "confirm_timeout",
                        false,
                        None,
                        None,
                        None,
                    );
                }
            }
            LeaseState::Expired => {
                if let Some(p) = l.pid {
                    inner.metrics.kill(p);
                }
                inner.end(
                    &id,
                    LeaseState::Released,
                    "recovered",
                    true,
                    None,
                    None,
                    None,
                );
            }
            _ => {}
        }
    }
    // rebuild queue order from queued_at
    let mut q: Vec<(u64, String)> = inner
        .leases
        .values()
        .filter(|l| l.state == LeaseState::Queued)
        .map(|l| (l.queued_at.unwrap_or(l.created_at), l.id.clone()))
        .collect();
    q.sort();
    inner.queue = q.into_iter().map(|(_, t)| t).collect();
    inner.dirty = true;
    inner.persist();
}

fn serve_conn(inner: &Arc<Mutex<Inner>>, mut stream: TcpStream) {
    let mut line = String::new();
    if BufReader::new(&mut stream).read_line(&mut line).is_err() {
        return;
    }
    let resp = match serde_json::from_str::<Envelope>(line.trim()) {
        Ok(env) => {
            let mut g = inner.lock().unwrap_or_else(|e| e.into_inner());
            if env.token != g.token {
                Resp::err("bad token")
            } else {
                handle(&mut g, env.req)
            }
        }
        Err(e) => Resp::err(format!("bad request: {e}")),
    };
    let _ = writeln!(stream, "{}", serde_json::to_string(&resp).unwrap());
    let _ = stream.flush();
}

pub fn run() -> Result<()> {
    let paths = Paths::discover();
    paths.ensure_dirs()?;
    let lock_file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&paths.lock)?;
    if lock_file.try_lock_exclusive().is_err() {
        return Ok(()); // another daemon owns this home
    }
    let cfg = Config::load(&paths.config)?;
    let mut leases = HashMap::new();
    let mut queue = Vec::new();
    if paths.state.exists() {
        if let Ok(s) = std::fs::read_to_string(&paths.state) {
            if let Ok(p) = serde_json::from_str::<Persisted>(&s) {
                for l in p.leases {
                    leases.insert(l.id.clone(), l);
                }
                queue = p.queue;
            }
        }
    }
    let token = gen_token();
    let inner = Arc::new(Mutex::new(Inner {
        cfg,
        leases,
        queue,
        metrics: Metrics::new(),
        ballast: None,
        confirm_attempts: Vec::new(),
        paths: paths.clone(),
        token: token.clone(),
        dirty: true,
        last_optimizer_at: 0,
        last_optimizer: None,
        last_cleanup_at: 0,
        last_cleanup: None,
    }));
    {
        let mut g = inner.lock().unwrap_or_else(|e| e.into_inner());
        recover(&mut g);
    }
    let listener = TcpListener::bind(("127.0.0.1", 0))?;
    let port = listener.local_addr()?.port();
    let info = serde_json::json!({"port": port, "token": token, "pid": std::process::id()});
    std::fs::write(&paths.daemon_info, serde_json::to_string(&info)?)?;
    {
        let g = inner.lock().unwrap_or_else(|e| e.into_inner());
        g.event(
            "daemon_start",
            "-",
            serde_json::json!({"port": port, "pid": std::process::id()}),
        );
    }

    let ticker = Arc::clone(&inner);
    std::thread::spawn(move || loop {
        std::thread::sleep(std::time::Duration::from_secs(1));
        let mut g = ticker.lock().unwrap_or_else(|e| e.into_inner());
        g.tick();
    });

    for conn in listener.incoming() {
        match conn {
            Ok(stream) => {
                let inner = Arc::clone(&inner);
                std::thread::spawn(move || serve_conn(&inner, stream));
            }
            Err(_) => continue,
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::disk_blockers;

    #[test]
    fn same_volume_disk_floor_is_reported_once() {
        assert_eq!(
            disk_blockers(100, 100, true, 2048),
            vec!["disk".to_string()]
        );
    }

    #[test]
    fn distinct_target_and_system_volumes_are_reported_separately() {
        assert_eq!(
            disk_blockers(100, 100, false, 2048),
            vec!["disk".to_string(), "system_disk".to_string()]
        );
        assert_eq!(
            disk_blockers(4096, 100, false, 2048),
            vec!["system_disk".to_string()]
        );
        assert_eq!(
            disk_blockers(100, 4096, false, 2048),
            vec!["disk".to_string()]
        );
        assert!(disk_blockers(4096, 4096, false, 2048).is_empty());
    }
}
