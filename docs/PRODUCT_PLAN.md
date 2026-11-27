# resctl — Product Plan (v0.2)

**Agent resource declaration & queueing CLI — minimal product**

- Maintainer: GitHub @StarsailsClover
- Date: 2026-11-27 · Status: **owner decisions locked; MVP implemented & tested**
- Stack: Rust, single binary, Linux + Windows
- License: GPL-3.0-or-later · Copyright © 2026 StarsailsClover
- Repo: github.com/StarsailsClover/resctl

---

## 0. v0.2 — locked decisions & implementation status

Owner resolved all six open questions; the MVP is built and green. This section
supersedes the corresponding v0.1 design details below.

| # | Decision (locked) |
|---|---|
| Q1 | "剩余 2GB ROM" = **disk free-space floor** (`disk_min_free_mb`). Confirmed. |
| Q2 | Pre-occupation = **the tool itself idly holds real RAM** (a sacrificial *ballast* child process) up to the reserved size / threshold. A whitelisted declaration releases ballast and is **allocated immediately**; pool exhaustion spills to the general budget and still queues. (Replaces the v0.1 accounting-only pool.) |
| Q3 | One-shot lease expiry **auto-kills** after grace (`on_expire = "kill"`); persistent exempt. Confirmed. |
| Q4 | Queue policy = **first-fit with head-of-line aging** (`starvation_secs`, default 300 s): promote the first task that fits; once the head waits past the aging threshold, capacity is held for it. Strict `fifo` remains configurable. (Owner deferred to recommendation.) |
| Q5 | Name **`resctl`** confirmed. **GPL-3.0-or-later**, open-sourced under **StarsailsClover**. |
| Q6 | Persistent confirmation = **3-character alphanumeric code**. Agent receives the code; the owner runs `resctl confirm <code>` from *any* terminal (`resctl deny <code>` to reject). 120 s expiry + rate-limited guesses. **Replaces the v0.1 native popup**; `native-dialog` dependency dropped. |

Implementation deviations from the v0.1 architecture (both improve portability):

- **IPC**: loopback **TCP + per-install token** (std-only, identical on Linux/Windows)
  instead of UDS / named pipe. Caller PID is self-reported for the audit log.
- **Ballast** lives in a child process driven over stdin/stdout (`grow`/`free`/`stat`);
  Linux sets `oom_score_adj=1000` so it is the first OOM victim. Chunk granularity 64 MiB;
  growth capped at 512 MiB/tick; crash backoff 30 s.
- Zombie processes are treated as dead so reaping does not stall on unreaped children.

**Status**: `cargo build` clean; `cargo clippy --all-targets -- -D warnings` clean;
**11/11 integration tests pass** on Linux (6 cross-platform, 5 Unix-gated). CI matrix
configured for ubuntu-latest + windows-latest. Windows path is compile-gated and
CI-covered; native Windows runtime validation pending a Windows host.

---

## 1. Problem

One machine hosts multiple concurrent agent sessions (ChatGPT desktop, Codex, Claude Code, CCSwitch-routed clients, NewAPI-backed services, custom harnesses). Each session spawns processes — builds, tests, crawlers, model servers — with no shared view of RAM, disk, or each other. Result: memory exhaustion, OOM kills, full disks, thrashing, and dead sessions holding resources nobody reclaims.

Agents are prompt-driven. If a resource CLI is registered on PATH and the system prompt defines a short, deterministic contract, agents will declare, wait, and clean up. The product is that contract plus the smallest daemon that makes it work.

## 2. Goals and non-goals

Goals, traceable to owner requirements R1–R6 (§3):

- G1 Declaration: PID + process name + estimated usage + purpose + actual usage + expected duration.
- G2 System-wide thresholds, absolute-free or percentage-used form (e.g. RAM used ≤ 95%, disk free ≥ 2 GB).
- G3 Queue when thresholds are reached; a 120 s offer window once a task is promoted; silence = forfeit.
- G4 One-shot tasks must close their process on completion and leave a checkpoint; the daemon reaps what agents abandon.
- G5 Persistent processes allowed only after owner second confirmation (popup).
- G6 Pre-reserved pool + process-type whitelist (ChatGPT / Codex / CCSwitch / NewAPI …); queueing still applies.

Non-goals for the MVP: hard isolation (cgroups / Windows Job Objects), multi-machine coordination, network API and auth, GPU accounting, priority or preemptive scheduling, GUI dashboard, macOS. This is a coordination protocol, not a sandbox (§12).

## 3. Requirement interpretation

| # | Owner wording | Design decision |
|---|---|---|
| R1 | 进程 PID + Name + 预计占用 + 用途描述 + 实际占用 + 预计占用时间 | Two-phase lease: `declare` (estimate, purpose, eta; PID optional) → `bind` PID after launch. Actual usage is measured by the daemon via `sysinfo`; manual `report` is an override. Declaring before launch is the normal path, so PID cannot be mandatory at declare time. |
| R2 | 阈值可设剩余量或比值，如 95% RAM / 剩余 2GB ROM | Per-resource threshold in either form: `ram_max_used_pct` or `ram_min_free_mb`; `disk_min_free_mb`. "ROM" is read as disk/storage (Q1). Admission checks **projected** system usage (current + commitments + request), not just current usage. |
| R3 | 抵达阈值后后续申报排队；排到后 120 s 无应答视为放弃 | FIFO queue. Head is offered when projected usage fits; the agent must `claim` within `offer_window_secs = 120`, otherwise the ticket is forfeited and the next task is promoted. |
| R4 | 责令完成单点任务后随手关闭进程并保留 Checkpoint | `release` verifies process exit (optional `--kill`); the daemon always writes a structured checkpoint. Lease TTL = eta + grace; on expiry the daemon reaps the one-shot process and writes an auto-checkpoint (Q3). |
| R5 | 持久任务需 Owner 二次确认，方式如弹窗 | `declare --persistent` → native popup (Windows MessageBox / Linux zenity or kdialog). Confirm timeout = deny. Headless fallback: deny + owner terminal path `resctl confirm` (Q6). |
| R6 | 预占用模式 + 预占用白名单，白名单进程类型可用预占用资源；排队机制仍生效 | Owner-configured reserved pool (`prealloc.ram_mb`). Whitelisted process types charge the prealloc pool first, then spill to the general budget; non-whitelisted tasks use the general budget only. Everyone queues when their pool is exhausted. |

Assumptions to confirm at review: Q1 ROM = disk · Q2 prealloc semantics · Q3 auto-kill default · Q4 strict FIFO · Q5 product name · Q6 headless deny (§14).

## 4. Concepts and data model

- **Session** — one agent conversation. Id from `--session` or env `RESCTL_SESSION`. Groups leases in `status` and the audit log.
- **Lease (ticket)** — the unit of accounting. Fields: `id, session, kind (one-shot | persistent), state, name, pid, estimate {ram_mb, disk_mb}, purpose, eta_secs, actual {ram_peak_mb, ram_last_mb}, pool (general | prealloc), created / offered / granted / bound / ended timestamps, checkpoint_path, caller_pid`.
- **Pools** — `general` = threshold budget minus prealloc size; `prealloc` = owner-reserved capacity for the whitelist. A lease charges exactly one pool at admission (whitelist tries prealloc first, spills to general).
- **Checkpoint** — a JSON record per finished or reaped lease, plus an optional agent payload file. Serves as resume context for the next session.
- **Four clocks** — offer window (queued → claim, 120 s), bind window (granted → PID, 60 s), lease TTL (bound → release, eta + grace), confirm timeout (popup, 120 s). Each covers a distinct way an agent can die or stall.

### Lease state machine

```mermaid
stateDiagram-v2
    [*] --> granted: declare, capacity fits
    [*] --> queued: declare, threshold reached
    [*] --> awaiting_confirm: declare --persistent
    awaiting_confirm --> granted: owner approves
    awaiting_confirm --> denied: owner denies / timeout
    queued --> offered: head of queue, capacity fits
    offered --> granted: claim within 120s
    offered --> forfeited: 120s silence
    granted --> bound: bind PID within bind window
    granted --> forfeited: bind window expired
    bound --> released: release + checkpoint
    bound --> expired: lease TTL exceeded
    expired --> released: daemon reaps + auto checkpoint
    released --> [*]
    forfeited --> [*]
    denied --> [*]
```

## 5. Core flows

### 5.1 Admission

```mermaid
flowchart TD
    A[declare: name / ram / disk / purpose / eta] --> B{name matches prealloc whitelist?}
    B -- yes --> C[try prealloc pool]
    C -- fits --> G[granted: reservation held]
    C -- full --> D[try general budget]
    B -- no --> D
    D -- projected within thresholds --> G
    D -- exceeds --> Q[queued: FIFO + 120s offer window]
```

Accounting, avoiding double counting (a bound process already appears in system metrics; only its unused headroom is added):

```
projected_used = system_used
               + Σ unbound leases.estimate
               + Σ bound leases.max(estimate − actual_last, 0)
```

Grant iff projected usage stays within every configured threshold **and** the chosen pool has room. Disk is checked as a free-space floor after subtracting the requested `disk_mb`. Thresholds apply to system-wide totals, including processes never registered with resctl — that is the point of a system-level cap.

### 5.2 Queue promotion

Daemon tick (2 s): take the FIFO head, run admission; if it fits, mark `offered` with deadline = now + 120 s. The agent responds with `claim` (or the blocking `wait` helper auto-claims); admission is re-checked atomically at claim time. Deadline passes → `forfeited`, promote the next ticket. Strict FIFO can head-of-line block (Q4); `queue.policy = "first_fit"` is the configured alternative.

### 5.3 One-shot lifecycle

Preferred path is the `run` wrapper (§6): declare → admit/queue → spawn child → bind → monitor → on exit write checkpoint + release, in one command. Manual path for interactive or detached work: `declare → bind → report → release`. `release` verifies the PID is gone (kills it if `--kill` or policy says so), writes the checkpoint, frees quota, and promotes the queue — one daemon transaction.

### 5.4 Persistent confirmation

```mermaid
sequenceDiagram
    participant A as Agent session
    participant C as resctl CLI
    participant D as daemon
    participant O as Owner (popup)
    A->>C: declare --persistent --name NewAPI ...
    C->>D: request persistent lease
    D->>O: native dialog (name, ram, purpose)
    O-->>D: approve / deny (120s timeout = deny)
    D-->>C: granted / denied (JSON)
    C-->>A: exit 0 / exit 3
```

Persistent leases have no TTL, are still threshold-accounted, still require `release`, and are never auto-killed. They survive a daemon restart if the PID is alive.

### 5.5 Crash recovery

On daemon restart: load `state.json`; bound lease with a dead PID → auto-release + checkpoint (`reason = recovered`); unbound lease past its bind window → forfeited; offered ticket past its deadline → forfeited; metrics are re-sampled fresh. No lease is silently lost.

## 6. CLI contract

Design rules: single-line JSON on stdout by default (agent-first), `--pretty` for humans; stable exit codes; every mutation idempotent by ticket; `--session` accepted everywhere.

| Command | Purpose |
|---|---|
| `resctl run --ram <MB> [--disk <MB>] --eta <s> --purpose "<text>" [--persistent] -- <cmd...>` | Wrapper: declare, wait for admission, spawn, bind, monitor, release + checkpoint on exit. Propagates the child exit code. |
| `resctl declare --name <n> --ram <MB> [--disk <MB>] --eta <s> --purpose "<text>" [--pid <pid>] [--persistent]` | Create a lease. Returns `granted / queued / awaiting_confirm`. |
| `resctl wait <ticket> [--timeout <s>]` | Blocking helper: waits for the offer and auto-claims. Exit 4 if forfeited. |
| `resctl claim <ticket>` | Explicitly respond to an offer within the window. |
| `resctl bind <ticket> --pid <pid>` | Attach the launched process; daemon verifies name + start time. |
| `resctl report <ticket> [--ram <MB>]` | Optional manual actual-usage override; daemon measures continuously anyway. |
| `resctl release <ticket> [--note "<text>"] [--checkpoint <path>] [--kill]` | Close out: verify/kill process, write checkpoint, free quota. |
| `resctl status [--pretty]` | Thresholds, pools, active leases, queue with positions and deadlines. |
| `resctl checkpoint list / show <ticket>` | Inspect resume records. |
| `resctl confirm <ticket> --approve / --deny` | Owner terminal path (popup is primary). |
| `resctl config get / set / path` · `resctl init` | Owner configuration; init writes defaults, checks PATH, prints the prompt snippet. |
| `resctl prompt` | Print the agent system-prompt contract (§9). |
| `resctl daemon start / stop / status` | Normally auto-spawned on first CLI call; explicit control for debugging. |

Exit codes: `0` ok/granted · `1` usage or internal error · `2` queued (ticket returned) · `3` denied by owner · `4` forfeited/expired · `5` awaiting owner confirmation.

Example:

```
$ resctl declare --name cargo --ram 2048 --eta 600 --purpose "release build of resctl"
{"ticket":"t-9f3a","status":"queued","position":2,"pool":"general","offer_window_secs":120}

$ resctl wait t-9f3a
{"ticket":"t-9f3a","status":"granted","pool":"general","bind_window_secs":60}

$ resctl run --ram 512 --eta 120 --purpose "unit tests" -- cargo test
... child output ...
{"ticket":"t-1b7c","status":"released","checkpoint":"~/.local/share/resctl/checkpoints/t-1b7c.json","ram_peak_mb":487}
```

## 7. Configuration

`config.toml`, owner-editable; defaults match the owner's examples:

```toml
[thresholds]
ram_max_used_pct = 95        # percentage form; alternative: ram_min_free_mb = 2048
disk_min_free_mb = 2048      # "剩余 2GB ROM" -> disk free-space floor

[queue]
offer_window_secs = 120      # promoted task must claim within this window
policy = "fifo"              # fifo | first_fit
bind_window_secs = 60        # granted -> must bind a PID

[lease]
grace_secs = 60              # lease TTL = eta + grace
on_expire = "kill"           # kill | notify ; one-shot only, persistent exempt

[persistent]
confirm = "popup"            # popup | deny
confirm_timeout_secs = 120

[prealloc]
enabled = false              # off until the owner sizes the pool
ram_mb = 0
whitelist = ["ChatGPT*", "Codex*", "CCSwitch*", "NewAPI*"]

[daemon]
poll_secs = 2
```

Paths:

| Item | Linux | Windows |
|---|---|---|
| Config | `~/.config/resctl/config.toml` | `%APPDATA%\resctl\config.toml` |
| State / audit | `~/.local/share/resctl/{state.json, events.jsonl}` | `%LOCALAPPDATA%\resctl\{state.json, events.jsonl}` |
| Checkpoints | `~/.local/share/resctl/checkpoints/` | `%LOCALAPPDATA%\resctl\checkpoints\` |
| IPC | Unix domain socket | Named pipe |

## 8. Architecture

- **One binary, two roles.** Thin CLI client; `resctl daemon` is auto-spawned on first call, single-instance via lock file. A daemon is required because offer windows, bind windows and TTLs must fire even when no agent is calling the CLI.
- **IPC**: `interprocess` local socket — UDS on Linux, named pipe on Windows. Caller PID is captured (SO_PEERCRED / pipe client PID) and written to the audit log.
- **Metrics**: `sysinfo` — system RAM, disk free, per-PID RSS; RAM polled every 2 s, disk every 10 s. At `bind`, process name + start time are verified to defeat PID reuse.
- **Owner popup**: `native-dialog` (synchronous; Windows MessageBox, Linux zenity/kdialog). Agents cannot self-approve: there is no stdin approval path on the declaring session; the terminal path is the explicit owner command `resctl confirm`. Headless without owner action → deny.
- **Persistence**: `state.json` written atomically; `events.jsonl` append-only audit of every transition; `checkpoints/` per lease.
- **Reaping**: Linux SIGTERM → grace → SIGKILL; Windows TerminateProcess (best-effort graceful close first). One-shot processes only.
- **Dependencies (~10)**: clap, serde, serde_json, toml, sysinfo, interprocess, native-dialog, uuid, anyhow, fs2.
- **Size estimate**: 3–4 kLOC Rust; static binary < 8 MB; MSRV stable; CI matrix ubuntu-22.04+ / windows-2022.

## 9. Agent integration — the prompt kit

The product ships its own adoption mechanism: `resctl prompt` prints a system-prompt addendum (English + Chinese, Appendix A). Contract in one breath: prefer `resctl run`; otherwise declare → parse JSON → queued means `wait` → granted means launch then `bind`; always `release` with a checkpoint; persistent needs the human owner; never bypass, never kill processes you do not own. Deterministic JSON and exit codes exist so a prompt alone is sufficient for compliance.

## 10. Platform notes

| Concern | Linux | Windows |
|---|---|---|
| IPC | UDS + SO_PEERCRED | Named pipe + client PID |
| Popup | zenity / kdialog; headless → deny | MessageBoxW via native-dialog |
| Kill | SIGTERM → SIGKILL | graceful close → TerminateProcess |
| Autostart of daemon | spawned by CLI, lock file | same |
| Path registration | `~/.local/bin` or `/usr/local/bin` | installer appends to user PATH |

## 11. Milestones

| Stage | Scope | Estimate |
|---|---|---|
| M0 | Scaffold, config, metrics, state store, `declare/status/release` happy path | 0.5 d |
| M1 | Admission math, FIFO queue, offer window, `wait/claim` | 1 d |
| M2 | `bind/report`, TTL, reaping, checkpoints, crash recovery, `run` wrapper | 1 d |
| M3 | Persistent leases + owner popup + `confirm` | 0.5 d |
| M4 | Prealloc pool + whitelist matching | 0.5 d |
| M5 | Windows hardening, CI matrix, prompt kit, README, PATH install | 1 d |

MVP = M0–M4; v0.1 ships after M5.

## 12. Risks and limitations

1. **Advisory, not enforcing.** Same-user agents can bypass the CLI; nothing in the MVP hard-limits a rogue allocation. Mitigation: prompt contract + optional watchdog mode (daemon flags unregistered heavy processes to the owner; no auto-kill). Hard isolation via cgroups v2 / Job Objects is a post-MVP option.
2. **Head-of-line blocking** under strict FIFO (Q4).
3. **Metric lag** (2 s poll) leaves a small race window; claim-time atomic re-check plus a future hysteresis buffer reduce thrash.
4. **PID reuse** — mitigated by name + start-time verification at bind.
5. **Headless servers** — persistent requests deny by default; owner uses `resctl confirm`.
6. **Windows graceful-kill semantics** are weaker than POSIX signals; documented behavior.
7. **Same-user state tampering** is possible; audit log + caller PID make it visible, not preventable. Future: session binding via peer credentials.
8. **Agent death mid-task** — bind window, lease TTL and offer window cover all three gaps; checkpoints preserve resume context.

## 13. Acceptance criteria (traceability)

| Req | Test |
|---|---|
| R1 | Declare without PID succeeds; bind attaches; `status` shows estimate, measured actual, purpose, eta. |
| R2 | On an 8 GB box with `ram_max_used_pct = 95`, N simulated agents × 1 GB never push projected usage past the cap; `disk_min_free_mb` blocks a 3 GB request when 2.5 GB is free. |
| R3 | Over-threshold declarations queue FIFO; a promoted ticket with no `claim` is forfeited at 120 s ± 1 s and the next is promoted. |
| R4 | `release` frees quota within 1 s and promotes the queue; checkpoint file exists; an abandoned one-shot past TTL is reaped with an auto-checkpoint. |
| R5 | A persistent declare is never granted without owner approval; wrong code rejected; `deny` or timeout → exit 3. |
| R6 | With the general budget exhausted, a whitelisted `NewAPI` declare draws the prealloc pool; a non-whitelisted declare queues; prealloc exhaustion also queues. |
| Recovery | `kill -9` the daemon → restart recovers leases, reaps dead PIDs, forfeits stale offers. |
| Platform | Single binary on PATH; CI green on Linux and Windows; `resctl prompt` emits the contract. |

## 14. Owner decisions (resolved 2026-11-27)

| # | Question | Resolution |
|---|---|---|
| Q1 | "剩余 2GB ROM" — ROM means disk/storage? | **Yes** — disk free-space floor |
| Q2 | Prealloc semantics | **Tool itself idle-occupies real RAM (ballast); whitelist allocated immediately on declare** |
| Q3 | One-shot expiry auto-kill after grace? | **Yes**; persistent exempt |
| Q4 | FIFO vs first-fit | **First-fit + head-of-line aging** (owner deferred to recommendation); `fifo` configurable |
| Q5 | Name & license | **`resctl`**, **GPL-3.0-or-later** under **StarsailsClover** |
| Q6 | Persistent confirmation | **3-char code**, owner runs `resctl confirm <code>` in any terminal |

## Appendix A — agent prompt snippet (English; Chinese ships alongside)

```
You are on a shared machine with a resource governor. BEFORE starting any process
that uses significant RAM or disk, or runs longer than a few seconds, use resctl (on PATH):

1. Preferred: resctl run --ram <MB> --eta <secs> --purpose "<why>" -- <command...>
   It declares, waits for admission, runs, and releases with a checkpoint automatically.
2. Manual: resctl declare --name <n> --ram <MB> --eta <s> --purpose "<why>"
   Parse the JSON. status=queued -> resctl wait <ticket> (auto-claims the offer;
   exit 4 means forfeited: re-declare or abort). status=granted -> launch the process,
   then resctl bind <ticket> --pid <pid> within 60s.
3. When done: stop the process, then
   resctl release <ticket> --note "<what was done, where outputs are>" [--checkpoint <path>]
   Always release. Always leave a checkpoint.
4. Long-lived services: add --persistent. The human owner must approve a popup.
   If denied (exit 3), do not retry more than once.
Never bypass resctl. Never kill processes you do not own. Never fabricate PIDs.
If resctl is unavailable, stop and report.
```

## Appendix B — checkpoint record sketch

```json
{
  "ticket": "t-1b7c",
  "session": "codex-2026-11-27-a",
  "name": "cargo",
  "pid": 4242,
  "purpose": "unit tests",
  "note": "all 38 tests passed; target/ artifacts kept",
  "estimate": {"ram_mb": 512, "disk_mb": 0},
  "actual": {"ram_peak_mb": 487, "ram_last_mb": 12},
  "started_at": "2026-11-27T16:40:02+08:00",
  "ended_at": "2026-11-27T16:41:55+08:00",
  "exit_code": 0,
  "payload_path": null,
  "reason": "released"
}
```

---

*Maintainer: GitHub @StarsailsClover · Draft v0.1 · 2026-11-27*