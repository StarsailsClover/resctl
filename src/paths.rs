// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 StarsailsClover
//! Filesystem layout. `RESCTL_HOME` overrides everything (used by tests).

use std::borrow::Cow;
use std::path::{Path, PathBuf};

/// Convert Windows verbatim paths from `canonicalize()` into normal Win32
/// paths for storage, display, and disk mount-point matching.
pub fn simplify_path(path: &Path) -> Cow<'_, Path> {
    #[cfg(windows)]
    {
        let raw = path.as_os_str().to_string_lossy();
        if let Some(rest) = raw.strip_prefix(r"\\?\UNC\") {
            return Cow::Owned(PathBuf::from(format!(r"\\{rest}")));
        }
        if let Some(rest) = raw.strip_prefix(r"\\?\") {
            return Cow::Owned(PathBuf::from(rest));
        }
        if let Some(rest) = raw.strip_prefix(r"\??\") {
            return Cow::Owned(PathBuf::from(rest));
        }
    }
    Cow::Borrowed(path)
}

#[derive(Clone, Debug)]
pub struct Paths {
    pub config: PathBuf,
    pub state: PathBuf,
    pub events: PathBuf,
    pub checkpoints: PathBuf,
    pub logs: PathBuf,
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
                logs: root.join("logs"),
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
            logs: data_root.join("logs"),
            daemon_info: data_root.join("daemon.json"),
            lock: data_root.join("daemon.lock"),
        }
    }

    pub fn ensure_dirs(&self) -> anyhow::Result<()> {
        for p in [
            self.config.parent().unwrap(),
            self.state.parent().unwrap(),
            &self.checkpoints,
            &self.logs,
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

#[cfg(all(test, windows))]
mod tests {
    use super::simplify_path;
    use std::path::Path;

    #[test]
    fn verbatim_windows_paths_are_simplified() {
        assert_eq!(
            simplify_path(Path::new(r"\\?\C:\workspace")),
            Path::new(r"C:\workspace")
        );
        assert_eq!(
            simplify_path(Path::new(r"\\?\UNC\server\share\workspace")),
            Path::new(r"\\server\share\workspace")
        );
    }
}
