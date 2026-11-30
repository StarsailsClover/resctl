// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 StarsailsClover
//! Owner configuration (TOML).

use crate::cleanup::CleanProfile;
use crate::optimize::MemoryPreset;
use serde::{Deserialize, Serialize};
use std::path::Path;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Thresholds {
    /// Percentage-of-total form, e.g. 95 => RAM used must stay <= 95%.
    pub ram_max_used_pct: Option<f64>,
    /// Absolute-free form; takes precedence over the percentage when set.
    pub ram_min_free_mb: Option<u64>,
    /// Disk free-space floor ("剩余 2GB ROM").
    pub disk_min_free_mb: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct QueueCfg {
    pub offer_window_secs: u64,
    /// "first_fit" (recommended) or "fifo".
    pub policy: String,
    pub bind_window_secs: u64,
    /// first_fit only: after the head waits this long, capacity is held for it.
    pub starvation_secs: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct LeaseCfg {
    pub grace_secs: u64,
    /// "kill" | "notify" — one-shot only; persistent leases are exempt.
    pub on_expire: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct PersistentCfg {
    /// "code" (3-char terminal confirmation) | "deny".
    pub confirm: String,
    pub confirm_timeout_secs: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Prealloc {
    pub enabled: bool,
    /// Reserved pool size held idle by the daemon's ballast.
    pub ram_mb: u64,
    /// Hold ALL headroom up to the threshold (general budget ~= 0).
    pub fill_to_threshold: bool,
    pub whitelist: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct BallastCfg {
    /// Headroom kept untouched even in fill mode.
    pub safety_mb: u64,
    pub chunk_mb: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct DaemonCfg {
    pub poll_secs: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct OptimizerCfg {
    /// Auto-run maintenance when RAM or disk crosses the configured threshold.
    pub enabled: bool,
    /// Auto mode only accepts conservative; full/rammap remain manual-only.
    pub preset: MemoryPreset,
    pub cooldown_secs: u64,
    pub min_shortfall_mb: u64,
    /// Auto-delete verified cache/temp rules when a disk falls below its floor.
    pub cleanup_enabled: bool,
    pub cleanup_profile: CleanProfile,
    pub cleanup_cooldown_secs: u64,
    pub cleanup_max_candidates: usize,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub thresholds: Thresholds,
    pub queue: QueueCfg,
    pub lease: LeaseCfg,
    pub persistent: PersistentCfg,
    pub prealloc: Prealloc,
    pub ballast: BallastCfg,
    pub daemon: DaemonCfg,
    pub optimizer: OptimizerCfg,
}

impl Default for Thresholds {
    fn default() -> Self {
        Self {
            ram_max_used_pct: Some(95.0),
            ram_min_free_mb: None,
            disk_min_free_mb: 2048,
        }
    }
}
impl Default for QueueCfg {
    fn default() -> Self {
        Self {
            offer_window_secs: 120,
            policy: "first_fit".into(),
            bind_window_secs: 60,
            starvation_secs: 300,
        }
    }
}
impl Default for LeaseCfg {
    fn default() -> Self {
        Self {
            grace_secs: 60,
            on_expire: "kill".into(),
        }
    }
}
impl Default for PersistentCfg {
    fn default() -> Self {
        Self {
            confirm: "code".into(),
            confirm_timeout_secs: 120,
        }
    }
}
impl Default for Prealloc {
    fn default() -> Self {
        Self {
            enabled: false,
            ram_mb: 0,
            fill_to_threshold: false,
            whitelist: vec![
                "ChatGPT*".into(),
                "Codex*".into(),
                "CCSwitch*".into(),
                "NewAPI*".into(),
            ],
        }
    }
}
impl Default for BallastCfg {
    fn default() -> Self {
        Self {
            safety_mb: 256,
            chunk_mb: 64,
        }
    }
}
impl Default for DaemonCfg {
    fn default() -> Self {
        Self { poll_secs: 2 }
    }
}
impl Default for OptimizerCfg {
    fn default() -> Self {
        Self {
            enabled: true,
            preset: MemoryPreset::Conservative,
            cooldown_secs: 300,
            min_shortfall_mb: 64,
            cleanup_enabled: true,
            cleanup_profile: CleanProfile::Deep,
            cleanup_cooldown_secs: 900,
            cleanup_max_candidates: 50_000,
        }
    }
}

impl Config {
    pub fn load(path: &Path) -> anyhow::Result<Config> {
        if !path.exists() {
            return Ok(Config::default());
        }
        let s = std::fs::read_to_string(path)?;
        Ok(toml::from_str(&s)?)
    }

    pub fn save(&self, path: &Path) -> anyhow::Result<()> {
        let s = toml::to_string_pretty(self)?;
        std::fs::write(path, s)?;
        Ok(())
    }

    /// RAM budget in MB derived from whichever threshold form is configured.
    pub fn ram_budget_mb(&self, total_mb: u64) -> u64 {
        if let Some(free) = self.thresholds.ram_min_free_mb {
            total_mb.saturating_sub(free)
        } else {
            let pct = self
                .thresholds
                .ram_max_used_pct
                .unwrap_or(95.0)
                .clamp(1.0, 100.0);
            ((total_mb as f64) * pct / 100.0) as u64
        }
    }

    pub fn whitelist_match(&self, name: &str) -> bool {
        let n = name.to_lowercase();
        self.prealloc
            .whitelist
            .iter()
            .any(|p| glob_match(&p.to_lowercase(), &n))
    }
}

/// Case-insensitive glob with '*' only.
pub fn glob_match(pattern: &str, text: &str) -> bool {
    let parts: Vec<&str> = pattern.split('*').collect();
    if parts.len() == 1 {
        return pattern == text;
    }
    let mut pos = 0usize;
    if !parts[0].is_empty() {
        if !text.starts_with(parts[0]) {
            return false;
        }
        pos = parts[0].len();
    }
    for p in &parts[1..parts.len() - 1] {
        if p.is_empty() {
            continue;
        }
        match text[pos..].find(p) {
            Some(i) => pos += i + p.len(),
            None => return false,
        }
    }
    let last = parts[parts.len() - 1];
    if last.is_empty() {
        true
    } else {
        text[pos..].ends_with(last) && text.len() - pos >= last.len()
    }
}

pub fn dotted_get<'a>(v: &'a toml::Value, key: &str) -> Option<&'a toml::Value> {
    let mut cur = v;
    for part in key.split('.') {
        cur = cur.get(part)?;
    }
    Some(cur)
}

pub fn dotted_set(v: &mut toml::Value, key: &str, value: toml::Value) -> anyhow::Result<()> {
    let parts: Vec<&str> = key.split('.').collect();
    let mut cur = v;
    for part in &parts[..parts.len() - 1] {
        if !cur.get(part).map(|x| x.is_table()).unwrap_or(false) {
            let t = cur
                .as_table_mut()
                .ok_or_else(|| anyhow::anyhow!("config root is not a table"))?;
            t.insert(part.to_string(), toml::Value::Table(toml::map::Map::new()));
        }
        cur = cur.get_mut(part).unwrap();
    }
    let t = cur
        .as_table_mut()
        .ok_or_else(|| anyhow::anyhow!("config node is not a table"))?;
    t.insert(parts[parts.len() - 1].to_string(), value);
    Ok(())
}

/// Parse a CLI string into a TOML value (bool / int / float / array / string).
pub fn parse_value(s: &str) -> toml::Value {
    if let Ok(b) = s.parse::<bool>() {
        return toml::Value::Boolean(b);
    }
    if let Ok(i) = s.parse::<i64>() {
        return toml::Value::Integer(i);
    }
    if let Ok(f) = s.parse::<f64>() {
        return toml::Value::Float(f);
    }
    if s.starts_with('[') {
        if let Ok(v) = s.parse::<toml::Value>() {
            return v;
        }
    }
    toml::Value::String(s.to_string())
}
