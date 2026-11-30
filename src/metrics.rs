// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 StarsailsClover
//! System metrics via sysinfo (Linux + Windows).

use crate::paths::simplify_path;
use std::path::Path;
use sysinfo::{Disks, Pid, ProcessStatus, ProcessesToUpdate, System};

pub struct Metrics {
    pub sys: System,
    pub disks: Disks,
    pub last_mem_refresh: u64,
    pub last_disk_refresh: u64,
}

impl Metrics {
    pub fn new() -> Metrics {
        let mut m = Metrics {
            sys: System::new(),
            disks: Disks::new_with_refreshed_list(),
            last_mem_refresh: 0,
            last_disk_refresh: 0,
        };
        m.refresh_memory();
        m.refresh_processes();
        m
    }

    pub fn refresh_memory(&mut self) {
        self.sys.refresh_memory();
        self.last_mem_refresh = crate::paths::now_secs();
    }

    pub fn refresh_processes(&mut self) {
        self.sys.refresh_processes(ProcessesToUpdate::All, true);
    }

    pub fn refresh_process(&mut self, pid: u32) {
        self.sys
            .refresh_processes(ProcessesToUpdate::Some(&[Pid::from_u32(pid)]), true);
    }

    pub fn refresh_disks(&mut self) {
        self.disks = Disks::new_with_refreshed_list();
        self.last_disk_refresh = crate::paths::now_secs();
    }

    pub fn total_ram_mb(&self) -> u64 {
        self.sys.total_memory() / 1024 / 1024
    }

    pub fn available_ram_mb(&self) -> u64 {
        self.sys.available_memory() / 1024 / 1024
    }

    pub fn used_ram_mb(&self) -> u64 {
        self.total_ram_mb().saturating_sub(self.available_ram_mb())
    }

    /// Free space (MB) on the disk holding `path` (longest mount-point match).
    pub fn disk_avail_mb(&self, path: &Path) -> u64 {
        let path = simplify_path(path);
        let mut best: Option<(usize, u64)> = None;
        for d in self.disks.list() {
            let mp = simplify_path(d.mount_point());
            let matches = path.starts_with(mp.as_ref()) || mp == Path::new("/");
            if matches {
                let len = mp.as_os_str().len();
                if best.map(|(l, _)| len > l).unwrap_or(true) {
                    best = Some((len, d.available_space() / 1024 / 1024));
                }
            }
        }
        // Unknown mounts must fail closed; treating them as unlimited would
        // let tasks bypass the disk floor.
        best.map(|(_, v)| v).unwrap_or(0)
    }

    /// Stable key for the volume holding `path` (longest mount-point match).
    pub fn disk_key(&self, path: &Path) -> Option<String> {
        let path = simplify_path(path);
        let mut best: Option<(usize, String)> = None;
        for d in self.disks.list() {
            let mp = simplify_path(d.mount_point());
            let matches = path.starts_with(mp.as_ref()) || mp == Path::new("/");
            if matches {
                let len = mp.as_os_str().len();
                if best.as_ref().map(|(l, _)| len > *l).unwrap_or(true) {
                    best = Some((len, mp.to_string_lossy().into_owned()));
                }
            }
        }
        best.map(|(_, key)| key)
    }

    /// (rss_mb, start_time_secs) if the process exists and is not a zombie.
    pub fn process_info(&mut self, pid: u32) -> Option<(u64, u64)> {
        self.refresh_process(pid);
        let p = self.sys.process(Pid::from_u32(pid))?;
        if p.status() == ProcessStatus::Zombie {
            return None;
        }
        Some((p.memory() / 1024 / 1024, p.start_time()))
    }

    pub fn process_name(&self, pid: u32) -> Option<String> {
        let p = self.sys.process(Pid::from_u32(pid))?;
        Some(p.name().to_string_lossy().into_owned())
    }

    pub fn process_alive(&mut self, pid: u32) -> bool {
        self.refresh_process(pid);
        match self.sys.process(Pid::from_u32(pid)) {
            Some(p) => p.status() != ProcessStatus::Zombie,
            None => false,
        }
    }

    /// Graceful terminate, then hard kill after the caller's grace loop.
    pub fn terminate(&mut self, pid: u32) -> bool {
        self.refresh_process(pid);
        match self.sys.process(Pid::from_u32(pid)) {
            Some(p) => p.kill_with(sysinfo::Signal::Term).unwrap_or(false) || p.kill(),
            None => true,
        }
    }

    pub fn kill(&mut self, pid: u32) -> bool {
        self.refresh_process(pid);
        match self.sys.process(Pid::from_u32(pid)) {
            Some(p) => p.kill(),
            None => true,
        }
    }
}
