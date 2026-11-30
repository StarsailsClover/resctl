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
        // Keep admission tests independent of the host's live RAM/disk pressure.
        // Individual tests override these values when they exercise thresholds.
        h.set("thresholds.ram_max_used_pct", "100");
        h.set("thresholds.disk_min_free_mb", "1");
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
        if std::env::var_os("RESCTL_KEEP_TEST_HOME").is_none() {
            let _ = std::fs::remove_dir_all(&self.home);
        }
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

#[test]
fn explain_reports_blocker_and_workdir() {
    let h = H::new("explain");
    let (total, _) = h.ram();
    h.set("thresholds.ram_min_free_mb", &total.to_string());
    let workdir = h.home.to_string_lossy().into_owned();
    let v = h.json(&[
        "declare",
        "--name",
        "explain-job",
        "--ram",
        "64",
        "--eta",
        "60",
        "--purpose",
        "explain",
        "--workdir",
        &workdir,
    ]);
    let ticket = v["ticket"].as_str().unwrap().to_string();
    let e = h.json(&["explain", &ticket]);
    assert_eq!(e["state"], "queued");
    assert_eq!(e["workdir"], workdir);
    assert!(
        e["admission"]["blocked_by"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v == "ram"),
        "explain should report RAM blocking: {}",
        e["admission"]
    );
    assert_eq!(
        e["admission"]["disk_root"],
        e["admission"]["system_disk_root"]
    );
    assert!(e["admission"]["disk_free_after_mb"].is_u64());
    assert!(e["admission"]["system_disk_available_mb"].is_u64());
    assert!(e["admission"]["system_disk_free_after_mb"].is_u64());
    assert!(e["admission"]["system_disk_shortfall_mb"].is_u64());
    assert_eq!(e["optimizer"]["auto_policy"], "conservative-only");
    assert_eq!(e["optimizer"]["ram_blocked"], true);
}

#[test]
fn optimize_plan_exposes_recovered_operations() {
    let h = H::new("optimize-plan");
    let v = h.json(&["optimize", "plan", "--preset", "conservative"]);
    assert_eq!(v["schema"], "resctl.optimize.plan/v1");
    assert_eq!(v["preset"], "conservative");
    assert_eq!(v["mask"], "0x08");
    assert_eq!(v["process_fallback"], false);
    assert_eq!(v["confirmation_required"], "APPLY");
    assert_eq!(v["actions"][0]["id"], "purge-low-priority-standby");
    assert_eq!(v["actions"][0]["operation"]["kind"], "memory_list");
    assert_eq!(v["actions"][0]["operation"]["command"], 5);
}

#[test]
fn optimize_high_risk_plan_requires_strong_token_before_platform_work() {
    let h = H::new("optimize-confirm");
    let o = h.run(&[
        "optimize",
        "apply",
        "--preset",
        "rammap",
        "--confirm",
        "APPLY",
    ]);
    assert_eq!(o.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&o.stderr);
    assert!(
        stderr.contains("APPLY-HIGH-RISK"),
        "unexpected stderr: {stderr}"
    );
}

#[test]
fn status_and_config_expose_optimizer_policy() {
    let h = H::new("optimize-status");
    h.set("optimizer.preset", "rammap");
    h.set("optimizer.enabled", "true");
    let status = h.json(&["status"]);
    assert_eq!(status["optimizer"]["preset"], "rammap");
    assert_eq!(status["optimizer"]["enabled"], true);
    assert_eq!(status["optimizer"]["auto_policy"], "conservative-only");
}

#[test]
fn auto_optimizer_refuses_high_risk_preset_before_platform_work() {
    let h = H::new("optimize-auto");
    let (total, _) = h.ram();
    h.set("optimizer.enabled", "true");
    h.set("optimizer.preset", "full");
    h.set("thresholds.ram_min_free_mb", &total.to_string());
    h.json(&[
        "declare",
        "--name",
        "ram-blocked",
        "--ram",
        "64",
        "--eta",
        "60",
        "--purpose",
        "auto-optimizer-test",
    ]);
    sleep_secs(3.0);
    let status = h.json(&["status"]);
    assert!(status["optimizer"]["last_attempt_at"].as_u64().unwrap() > 0);
    let error = status["optimizer"]["last_result"]["error"]
        .as_str()
        .unwrap_or("");
    assert!(
        error.contains("restricted to conservative"),
        "unexpected optimizer result: {}",
        status["optimizer"]
    );
}

#[cfg(not(windows))]
#[test]
fn clean_plan_excludes_computer_usage_traces() {
    let h = H::new("clean-protected");
    let v = h.json(&[
        "clean",
        "scan",
        "--profile",
        "deep",
        "--max-candidates",
        "1",
    ]);
    assert_eq!(v["protected_category"], "computer_usage_traces");
    assert_eq!(v["permanent_delete"], true);
    assert_eq!(v["confirmation_required"], "CLEAN");
    let excluded = v["excluded_rules"].as_array().unwrap();
    for expected in [
        "recent_*",
        "edge_session_*",
        "chrome_session_*",
        "event_trace_*",
        "clipboard_*",
        "prefetch_1",
        "web_cache_2",
    ] {
        assert!(
            excluded.iter().any(|value| value == expected),
            "missing protected rule {expected}: {excluded:?}"
        );
    }
}

#[test]
fn clean_apply_requires_exact_confirmation_before_reading_plan() {
    let h = H::new("clean-confirm");
    let missing = h.home.join("missing-plan.json");
    let o = h.run(&[
        "clean",
        "apply",
        "--plan",
        &missing.to_string_lossy(),
        "--confirm",
        "DELETE",
    ]);
    assert_eq!(o.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&o.stderr).contains("must be exactly CLEAN"),
        "unexpected stderr: {}",
        String::from_utf8_lossy(&o.stderr)
    );
}

#[test]
fn explain_deduplicates_same_volume_disk_blocker() {
    let h = H::new("same-disk");
    h.set("thresholds.disk_min_free_mb", "1000000000");
    let workdir = h.home.to_string_lossy().into_owned();
    let v = h.json(&[
        "declare",
        "--name",
        "disk-job",
        "--ram",
        "0",
        "--eta",
        "60",
        "--purpose",
        "same-volume",
        "--workdir",
        &workdir,
    ]);
    let ticket = v["ticket"].as_str().unwrap().to_string();
    let e = h.json(&["explain", &ticket]);
    let blockers = e["admission"]["blocked_by"].as_array().unwrap();
    assert!(blockers.iter().any(|v| v == "disk"), "{}", e["admission"]);
    assert!(
        !blockers.iter().any(|v| v == "system_disk"),
        "same-volume floor must not be reported twice: {}",
        e["admission"]
    );
    assert_eq!(
        e["admission"]["disk_root"],
        e["admission"]["system_disk_root"]
    );
}

#[cfg(target_os = "linux")]
#[test]
fn explain_reports_separate_system_disk_blocker() {
    let tmpfs = std::path::Path::new("/dev/shm");
    if !tmpfs.is_dir() {
        return;
    }
    let h = H::new("system-disk");
    h.set("thresholds.disk_min_free_mb", "1000000000");
    let workdir = tmpfs.to_string_lossy().into_owned();
    let v = h.json(&[
        "declare",
        "--name",
        "disk-job",
        "--ram",
        "0",
        "--eta",
        "60",
        "--purpose",
        "separate-volume",
        "--workdir",
        &workdir,
    ]);
    let ticket = v["ticket"].as_str().unwrap().to_string();
    let e = h.json(&["explain", &ticket]);
    if e["admission"]["disk_root"] == e["admission"]["system_disk_root"] {
        // Some containers expose /dev/shm through the root overlay. The
        // distinct-volume policy is covered by the daemon unit tests.
        return;
    }
    let blockers = e["admission"]["blocked_by"].as_array().unwrap();
    assert!(blockers.iter().any(|v| v == "disk"), "{}", e["admission"]);
    assert!(
        blockers.iter().any(|v| v == "system_disk"),
        "separate system-volume floor must be reported: {}",
        e["admission"]
    );
    assert_ne!(
        e["admission"]["disk_root"],
        e["admission"]["system_disk_root"]
    );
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

#[test]
fn persistent_run_detaches_and_survives_daemon_restart() {
    let h = H::new("persistent-detach");
    h.set("thresholds.ram_min_free_mb", "1");
    let wrapper_out = h.home.join("persistent-wrapper.out");
    let wrapper_err = h.home.join("persistent-wrapper.err");
    #[cfg(unix)]
    let (program, child_args) = (
        "sh",
        vec![
            "-c".to_string(),
            "echo persistent-log-started; sleep 1; exec sleep 30".to_string(),
        ],
    );
    #[cfg(windows)]
    let (program, child_args) = (
        "cmd.exe",
        vec![
            "/C".to_string(),
            "echo persistent-log-started& ping.exe -n 30 127.0.0.1 >nul".to_string(),
        ],
    );
    let workdir = h.home.to_string_lossy().into_owned();
    let mut args = vec![
        "run".to_string(),
        "--persistent".to_string(),
        "--ram".to_string(),
        "64".to_string(),
        "--disk".to_string(),
        "1".to_string(),
        "--workdir".to_string(),
        workdir,
        "--eta".to_string(),
        "60".to_string(),
        "--purpose".to_string(),
        "persistent-detach".to_string(),
        "--".to_string(),
        program.to_string(),
    ];
    args.extend(child_args);
    let arg_refs = args.iter().map(String::as_str).collect::<Vec<_>>();
    let mut wrapper = h
        .cmd(&arg_refs)
        .stdout(std::fs::File::create(&wrapper_out).unwrap())
        .stderr(std::fs::File::create(&wrapper_err).unwrap())
        .spawn()
        .unwrap();

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    let code = loop {
        let stderr = std::fs::read_to_string(&wrapper_err).unwrap_or_default();
        if let Some(pos) = stderr.find("resctl confirm ") {
            let code = stderr[pos + "resctl confirm ".len()..]
                .chars()
                .take(3)
                .collect::<String>();
            if code.len() == 3 {
                break code;
            }
        }
        assert!(
            wrapper.try_wait().unwrap().is_none(),
            "persistent wrapper exited before confirmation: {}",
            stderr
        );
        assert!(
            std::time::Instant::now() < deadline,
            "confirmation code was not emitted: {stderr}"
        );
        sleep_secs(0.05);
    };
    h.json(&["confirm", &code]);

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    let (ticket, pid) = loop {
        let status = h.json(&["status"]);
        if let Some(lease) = status["leases"].as_array().and_then(|leases| {
            leases
                .iter()
                .find(|lease| lease["purpose"] == "persistent-detach")
        }) {
            if lease["state"] == "bound" {
                break (
                    lease["ticket"].as_str().unwrap().to_string(),
                    lease["pid"].as_u64().unwrap() as u32,
                );
            }
        }
        if let Some(status) = wrapper.try_wait().unwrap() {
            panic!(
                "persistent wrapper exited before bind: status={status}; stderr={}; log={}",
                std::fs::read_to_string(&wrapper_err).unwrap_or_default(),
                std::fs::read_dir(h.home.join("logs"))
                    .ok()
                    .into_iter()
                    .flatten()
                    .filter_map(Result::ok)
                    .filter_map(|entry| std::fs::read_to_string(entry.path()).ok())
                    .collect::<Vec<_>>()
                    .join("\n")
            );
        }
        assert!(
            std::time::Instant::now() < deadline,
            "persistent lease did not bind"
        );
        sleep_secs(0.05);
    };

    let log_path = h.home.join("logs").join(format!("{ticket}.log"));
    let log_deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        let log_has_output = std::fs::read_to_string(&log_path)
            .map(|log| log.contains("persistent-log-started"))
            .unwrap_or(false);
        if log_has_output {
            break;
        }
        assert!(
            std::time::Instant::now() < log_deadline,
            "persistent log did not receive child output"
        );
        sleep_secs(0.05);
    }

    h.run(&["daemon", "stop"]);
    sleep_secs(0.5);
    let status = h.json(&["status"]);
    let recovered = status["leases"]
        .as_array()
        .unwrap()
        .iter()
        .find(|lease| lease["ticket"] == ticket)
        .expect("persistent lease missing after daemon restart");
    assert_eq!(recovered["state"], "bound");
    assert_eq!(recovered["pid"].as_u64().unwrap() as u32, pid);

    wrapper.kill().unwrap();
    let _ = wrapper.wait();
    sleep_secs(2.0);
    let after_wrapper = h.json(&["status"]);
    let after_wrapper_lease = after_wrapper["leases"]
        .as_array()
        .unwrap()
        .iter()
        .find(|lease| lease["ticket"] == ticket)
        .expect("persistent lease missing after wrapper exit");
    assert_eq!(
        after_wrapper_lease["state"], "bound",
        "persistent child died with the wrapper: {after_wrapper_lease}"
    );

    #[cfg(windows)]
    {
        let pid_arg = pid.to_string();
        let tree = Command::new("taskkill.exe")
            .args(["/PID", pid_arg.as_str(), "/T", "/F"])
            .output()
            .expect("run taskkill");
        assert!(
            tree.status.success(),
            "persistent test process tree cleanup failed: {}",
            String::from_utf8_lossy(&tree.stderr)
        );
    }
    h.json(&[
        "release",
        &ticket,
        "--kill",
        "--note",
        "persistent detachment test cleanup",
    ]);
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
unsafe fn libc_kill(pid: i32, sig: i32) -> i32 {
    kill(pid, sig)
}
