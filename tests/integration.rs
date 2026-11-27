// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 StarsailsClover
//! Black-box integration tests. Each test gets an isolated RESCTL_HOME and
//! drives the real CLI binary (which auto-spawns its own daemon).

use serde_json::Value;
use std::path::PathBuf;
use std::process::{Command, Output};

const BIN: &str = env!("CARGO_BIN_EXE_resctl");

struct H {
    home: PathBuf,
}

impl H {
    fn new(tag: &str) -> H {
        let home = std::env::temp_dir().join(format!("resctl-it-{}-{}", tag, std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(&home).unwrap();
        let h = H { home };
        h.run(&["init"]);
        h
    }

    fn cmd(&self, args: &[&str]) -> Command {
        let mut c = Command::new(BIN);
        c.args(args)
            .env("RESCTL_HOME", &self.home)
            .env("RESCTL_BIN", BIN)
            .env("RESCTL_SESSION", "it");
        c
    }

    fn run(&self, args: &[&str]) -> Output {
        // Redirect to files instead of capturing pipes: on Windows an
        // auto-spawned daemon grandchild can inherit a pipe write end, so
        // Command::output() would block waiting for an EOF that never comes.
        // Files have no such inheritance hazard; we rebuild Output from them.
        use std::sync::atomic::{AtomicU64, Ordering};
        static N: AtomicU64 = AtomicU64::new(0);
        let n = N.fetch_add(1, Ordering::Relaxed);
        let out_p = self.home.join(format!(".out-{n}"));
        let err_p = self.home.join(format!(".err-{n}"));
        let out_f = std::fs::File::create(&out_p).expect("create out file");
        let err_f = std::fs::File::create(&err_p).expect("create err file");
        let status = self
            .cmd(args)
            .stdout(std::process::Stdio::from(out_f))
            .stderr(std::process::Stdio::from(err_f))
            .status()
            .expect("spawn resctl");
        let stdout = std::fs::read(&out_p).unwrap_or_default();
        let stderr = std::fs::read(&err_p).unwrap_or_default();
        let _ = std::fs::remove_file(&out_p);
        let _ = std::fs::remove_file(&err_p);
        Output {
            status,
            stdout,
            stderr,
        }
    }

    fn json(&self, args: &[&str]) -> Value {
        let o = self.run(args);
        let s = String::from_utf8_lossy(&o.stdout);
        serde_json::from_str(s.trim()).unwrap_or_else(|e| {
            panic!(
                "bad json for {args:?}: {e}\nstdout={s}\nstderr={}",
                String::from_utf8_lossy(&o.stderr)
            )
        })
    }

    fn code(&self, args: &[&str]) -> i32 {
        self.run(args).status.code().unwrap()
    }

    fn set(&self, key: &str, val: &str) {
        let o = self.run(&["config", "set", key, val]);
        assert!(
            o.status.success(),
            "config set {key} failed: {}",
            String::from_utf8_lossy(&o.stderr)
        );
    }

    fn ram(&self) -> (u64, u64) {
        let v = self.json(&["status"]);
        (
            v["ram"]["total_mb"].as_u64().unwrap(),
            v["ram"]["used_mb"].as_u64().unwrap(),
        )
    }

    fn state(&self, ticket: &str) -> String {
        self.json(&["ticket", ticket])["state"]
            .as_str()
            .unwrap()
            .to_string()
    }
}

impl Drop for H {
    fn drop(&mut self) {
        let _ = self.run(&["daemon", "stop"]);
        let _ = std::fs::remove_dir_all(&self.home);
    }
}

fn sleep_secs(s: f64) {
    std::thread::sleep(std::time::Duration::from_secs_f64(s));
}

// R1 + R4: declare -> bind -> release leaves a checkpoint.
#[cfg(unix)]
#[test]
fn declare_bind_release_checkpoint() {
    let h = H::new("r1");
    let v = h.json(&[
        "declare",
        "--name",
        "sleep",
        "--ram",
        "64",
        "--eta",
        "60",
        "--purpose",
        "test",
    ]);
    assert_eq!(v["status"], "granted");
    let ticket = v["ticket"].as_str().unwrap().to_string();
    let mut child = Command::new("sleep").arg("30").spawn().unwrap();
    let pid = child.id().to_string();
    let b = h.json(&["bind", &ticket, "--pid", &pid]);
    assert_eq!(b["state"], "bound");
    let r = h.json(&["release", &ticket, "--kill", "--note", "done"]);
    assert_eq!(r["state"], "released");
    let cp = r["checkpoint"].as_str().unwrap();
    assert!(
        std::path::Path::new(cp).exists(),
        "checkpoint file must exist"
    );
    let shown = h.json(&["checkpoint", "show", &ticket]);
    assert_eq!(shown["reason"], "released");
    let _ = child.wait();
}

// R1: run wrapper does the whole loop and propagates exit code.
#[cfg(unix)]
#[test]
fn run_wrapper() {
    let h = H::new("run");
    let o = h.run(&[
        "run",
        "--ram",
        "32",
        "--eta",
        "30",
        "--purpose",
        "wrap",
        "--",
        "sleep",
        "0.2",
    ]);
    assert_eq!(o.status.code(), Some(0));
    let v: Value = serde_json::from_str(String::from_utf8_lossy(&o.stdout).trim()).unwrap();
    assert_eq!(v["state"], "released");
    assert!(v["checkpoint"].as_str().unwrap().contains("checkpoints"));
    // non-zero child exit propagates
    let o2 = h.run(&[
        "run",
        "--ram",
        "32",
        "--eta",
        "30",
        "--purpose",
        "fail",
        "--",
        "sh",
        "-c",
        "exit 7",
    ]);
    assert_eq!(o2.status.code(), Some(7));
}

// R2 + R3: over-threshold declaration queues (exit 2).
#[test]
fn threshold_queues() {
    let h = H::new("queue");
    let (total, _) = h.ram();
    h.set("thresholds.ram_min_free_mb", &total.to_string()); // budget = 0
    let o = h.run(&[
        "declare",
        "--name",
        "big",
        "--ram",
        "256",
        "--eta",
        "60",
        "--purpose",
        "q",
    ]);
    assert_eq!(o.status.code(), Some(2));
    let v: Value = serde_json::from_str(String::from_utf8_lossy(&o.stdout).trim()).unwrap();
    assert_eq!(v["status"], "queued");
    assert_eq!(v["position"], 1);
}

// R3: promoted ticket can be claimed -> granted.
#[test]
fn offer_then_claim() {
    let h = H::new("claim");
    let (total, _) = h.ram();
    h.set("thresholds.ram_min_free_mb", &total.to_string());
    let v = h.json(&[
        "declare",
        "--name",
        "job",
        "--ram",
        "64",
        "--eta",
        "60",
        "--purpose",
        "c",
    ]);
    let ticket = v["ticket"].as_str().unwrap().to_string();
    assert_eq!(v["status"], "queued");
    h.set("thresholds.ram_min_free_mb", "1"); // free capacity
    sleep_secs(2.5); // ticker promotes to offered
    assert_eq!(h.state(&ticket), "offered");
    let c = h.json(&["claim", &ticket]);
    assert_eq!(c["status"], "granted");
}

// R3: silence past the offer window forfeits the ticket.
#[test]
fn offer_window_forfeit() {
    let h = H::new("forfeit");
    h.set("queue.offer_window_secs", "1");
    let (total, _) = h.ram();
    h.set("thresholds.ram_min_free_mb", &total.to_string());
    let v = h.json(&[
        "declare",
        "--name",
        "job",
        "--ram",
        "64",
        "--eta",
        "60",
        "--purpose",
        "f",
    ]);
    let ticket = v["ticket"].as_str().unwrap().to_string();
    h.set("thresholds.ram_min_free_mb", "1");
    sleep_secs(3.5); // offered then window expires
    assert_eq!(h.state(&ticket), "forfeited");
}

// R5: persistent lease needs the 3-char owner code; wrong code rejected.
#[test]
fn persistent_confirm_code() {
    let h = H::new("confirm");
    h.set("thresholds.ram_min_free_mb", "1");
    let o = h.run(&[
        "declare",
        "--name",
        "NewAPI",
        "--ram",
        "64",
        "--eta",
        "3600",
        "--purpose",
        "svc",
        "--persistent",
    ]);
    assert_eq!(o.status.code(), Some(5));
    let v: Value = serde_json::from_str(String::from_utf8_lossy(&o.stdout).trim()).unwrap();
    assert_eq!(v["status"], "awaiting_confirm");
    let code = v["code"].as_str().unwrap().to_string();
    let ticket = v["ticket"].as_str().unwrap().to_string();
    assert_eq!(code.len(), 3);
    assert_eq!(h.code(&["confirm", "zzz"]), 1); // wrong code
    let c = h.json(&["confirm", &code]);
    assert_eq!(c["status"], "granted");
    assert_eq!(h.state(&ticket), "granted");
}

// R5: owner can deny; denied lease never grants.
#[test]
fn persistent_deny() {
    let h = H::new("deny");
    let v = h.json(&[
        "declare",
        "--name",
        "svc",
        "--ram",
        "32",
        "--eta",
        "3600",
        "--purpose",
        "d",
        "--persistent",
    ]);
    let code = v["code"].as_str().unwrap().to_string();
    let ticket = v["ticket"].as_str().unwrap().to_string();
    h.json(&["deny", &code]);
    assert_eq!(h.state(&ticket), "denied");
}

// R6: ballast pre-occupies; whitelist draws it while general budget is full.
#[test]
fn prealloc_whitelist_ballast() {
    let h = H::new("prealloc");
    h.set("ballast.safety_mb", "0");
    h.set("prealloc.enabled", "true");
    h.set("prealloc.ram_mb", "128");
    let (total, used) = h.ram();
    // budget = baseline_used + 192: ballast(128) fits, but a 256MB general
    // request overflows while a 64MB whitelist request draws the ballast.
    let budget = used + 192;
    h.set("thresholds.ram_min_free_mb", &(total - budget).to_string());
    sleep_secs(3.0); // let ballast grow to 128
    let st = h.json(&["status"]);
    assert!(
        st["ballast"]["held_mb"].as_u64().unwrap() >= 64,
        "ballast should hold memory: {}",
        st["ballast"]
    );
    // whitelist -> prealloc grant
    let w = h.run(&[
        "declare",
        "--name",
        "Codex",
        "--ram",
        "64",
        "--eta",
        "60",
        "--purpose",
        "wl",
    ]);
    assert_eq!(
        w.status.code(),
        Some(0),
        "whitelist should draw prealloc: {}",
        String::from_utf8_lossy(&w.stdout)
    );
    let wv: Value = serde_json::from_str(String::from_utf8_lossy(&w.stdout).trim()).unwrap();
    assert_eq!(wv["pool"], "prealloc");
    // non-whitelist large request -> general queue
    let g = h.run(&[
        "declare",
        "--name",
        "randomproc",
        "--ram",
        "256",
        "--eta",
        "60",
        "--purpose",
        "gen",
    ]);
    assert_eq!(g.status.code(), Some(2), "non-whitelist should queue");
}

// R4: one-shot lease past TTL is reaped and checkpointed.
#[cfg(unix)]
#[test]
fn ttl_reap() {
    let h = H::new("ttl");
    h.set("lease.grace_secs", "1");
    h.set("thresholds.ram_min_free_mb", "1");
    let v = h.json(&[
        "declare",
        "--name",
        "sleep",
        "--ram",
        "32",
        "--eta",
        "1",
        "--purpose",
        "ttl",
    ]);
    let ticket = v["ticket"].as_str().unwrap().to_string();
    let mut child = Command::new("sleep").arg("60").spawn().unwrap();
    let pid = child.id().to_string();
    h.json(&["bind", &ticket, "--pid", &pid]);
    sleep_secs(8.0); // eta(1)+grace(1) expire, then 5s hard-kill grace elapses
    assert_eq!(h.state(&ticket), "released");
    let cp = h.json(&["checkpoint", "show", &ticket]);
    assert_eq!(cp["reason"], "expired");
    let _ = child.wait();
}

// R1: bind rejects a mismatched process name.
#[cfg(unix)]
#[test]
fn bind_name_mismatch() {
    let h = H::new("mismatch");
    let v = h.json(&[
        "declare",
        "--name",
        "python-worker",
        "--ram",
        "32",
        "--eta",
        "60",
        "--purpose",
        "m",
    ]);
    let ticket = v["ticket"].as_str().unwrap().to_string();
    let mut child = Command::new("sleep").arg("20").spawn().unwrap();
    let pid = child.id().to_string();
    assert_eq!(h.code(&["bind", &ticket, "--pid", &pid]), 1);
    let _ = child.kill();
    let _ = child.wait();
}

// Recovery: daemon restart reaps a lease whose process died.
#[cfg(unix)]
#[test]
fn crash_recovery() {
    let h = H::new("recover");
    h.set("thresholds.ram_min_free_mb", "1");
    let v = h.json(&[
        "declare",
        "--name",
        "sleep",
        "--ram",
        "32",
        "--eta",
        "300",
        "--purpose",
        "rec",
    ]);
    let ticket = v["ticket"].as_str().unwrap().to_string();
    let mut child = Command::new("sleep").arg("300").spawn().unwrap();
    let pid = child.id().to_string();
    h.json(&["bind", &ticket, "--pid", &pid]);
    // kill daemon hard, then the process
    let dpid = h.json(&["status"])["daemon_pid"].as_u64().unwrap();
    unsafe { libc_kill(dpid as i32, 9) };
    let _ = child.kill();
    let _ = child.wait();
    sleep_secs(1.0);
    // next CLI call auto-spawns a fresh daemon which recovers state
    assert_eq!(h.state(&ticket), "released");
    let cp = h.json(&["checkpoint", "show", &ticket]);
    assert_eq!(cp["reason"], "recovered");
}

#[cfg(unix)]
extern "C" {
    fn kill(pid: i32, sig: i32) -> i32;
}
#[cfg(unix)]
unsafe fn libc_kill(pid: i32, sig: i32) {
    kill(pid, sig);
}
