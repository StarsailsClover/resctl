// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 StarsailsClover
//! Filesystem layout. `RESCTL_HOME` overrides everything (used by tests).

use std::path::PathBuf;

#[derive(Clone, Debug)]
pub struct Paths {
    pub config: PathBuf,
    pub state: PathBuf,
    pub events: PathBuf,
    pub checkpoints: PathBuf,
    pub daemon_info: PathBuf,
    pub lock: PathBuf,
}

impl Paths {
    pub fn discover() -> Paths {
        if let Ok(h) = std::env::var("RESCTL_HOME") {
            let root = PathBuf::from(h);
            return Paths {
                config: root.join("config.toml"),
                state: root.join("state.json"),
                events: root.join("events.jsonl"),
                checkpoints: root.join("checkpoints"),
                daemon_info: root.join("daemon.json"),
                lock: root.join("daemon.lock"),
            };
        }
        let cfg_root = dirs::config_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join("resctl");
        let data_root = dirs::data_local_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join("resctl");
        Paths {
            config: cfg_root.join("config.toml"),
            state: data_root.join("state.json"),
            events: data_root.join("events.jsonl"),
            checkpoints: data_root.join("checkpoints"),
            daemon_info: data_root.join("daemon.json"),
            lock: data_root.join("daemon.lock"),
        }
    }

    pub fn ensure_dirs(&self) -> anyhow::Result<()> {
        for p in [
            self.config.parent().unwrap(),
            self.state.parent().unwrap(),
            &self.checkpoints,
        ] {
            std::fs::create_dir_all(p)?;
        }
        Ok(())
    }
}

pub fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

/// Minimal UTC ISO-8601 formatter (no chrono dependency).
pub fn iso_utc(secs: u64) -> String {
    let days = (secs / 86400) as i64;
    let rem = secs % 86400;
    let (h, mi, s) = (rem / 3600, (rem % 3600) / 60, rem % 60);
    // civil-from-days (Howard Hinnant algorithm)
    let z = days + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!("{y:04}-{m:02}-{d:02}T{h:02}:{mi:02}:{s:02}Z")
}
