# resctl

**Agent resource declaration & queueing CLI for multi-session machines.**

One machine, many agent sessions (ChatGPT, Codex, Claude Code, CCSwitch-routed clients,
NewAPI services, custom harnesses), all spawning processes with no shared view of RAM or
disk. `resctl` is the coordination layer: a PATH-registered CLI plus a short prompt
contract that makes agents **declare → wait → run → release**, so limited resources are
admitted, queued, and reclaimed instead of exhausted.

- Rust, single binary, **Linux + Windows**
- License: **GPL-3.0-or-later** · Copyright © 2026 **StarsailsClover**
- Status: v0.1 MVP

> This is a coordination protocol, not a sandbox. Same-user agents can bypass it; the
> prompt contract and the daemon's clocks make compliance the path of least resistance.
> Hard isolation (cgroups / Job Objects) is a post-MVP option.

## Quick start

```sh
cargo build --release
export PATH="$PWD/target/release:$PATH"

resctl init                      # write default config, create dirs, check PATH
resctl prompt                    # paste this into your agents' system prompt

# One-command compliance (preferred):
resctl run --ram 2048 --eta 600 --purpose "release build" -- cargo build --release

# Manual lifecycle:
resctl declare --name cargo --ram 2048 --eta 600 --purpose "release build"
resctl wait t-xxxxxxxx           # blocks; auto-claims the offer when promoted
resctl bind t-xxxxxxxx --pid 4242
resctl release t-xxxxxxxx --note "built; artifacts in target/"
```

The daemon auto-spawns on first use (per-user, loopback TCP + token). No service install.

## How it works

1. **Declare** a lease: name, estimated RAM/disk, purpose, expected duration. PID is
   optional at declare time (you usually declare *before* launching) and bound afterwards.
2. **Admission** checks *projected* system usage — current + committed reservations +
   this request — against owner thresholds. Fits → `granted`; over → `queued`.
3. **Queue** promotes the first task that fits (configurable strict FIFO). A promoted
   task has a **120 s offer window** to `claim`; silence forfeits it and promotes the next.
4. **Run & bind** the process; the daemon measures real RSS continuously.
5. **Release** verifies the process exited, writes a **checkpoint**, frees quota, and
   promotes the queue. Abandoned one-shot processes past their TTL are reaped automatically.

### Thresholds (either form)

```toml
[thresholds]
ram_max_used_pct = 95        # percentage form ...
# ram_min_free_mb = 2048     # ... or absolute-free form (takes precedence)
disk_min_free_mb = 2048      # disk free-space floor
```

### Persistent processes — owner confirmation code

Long-lived services need a human gate:

```sh
resctl declare --name NewAPI --ram 512 --eta 86400 --purpose "gateway" --persistent
# -> {"status":"awaiting_confirm","code":"k7f", ...}
```

The agent shows the **3-character code** to the owner, who approves from *any* terminal:

```sh
resctl confirm k7f           # or: resctl deny k7f
```

Codes expire after 120 s; wrong guesses are rate-limited. Agents must never confirm
themselves. Persistent leases have no TTL but are still threshold-accounted and releasable.

### Pre-occupation (ballast) + whitelist

The tool itself idly holds real RAM ("空占") in a sacrificial ballast process so
whitelisted process types get **instant allocation** when they declare:

```toml
[prealloc]
enabled = true
ram_mb = 4096                # reserved pool held idle by the ballast
# fill_to_threshold = true   # alternatively hold ALL headroom up to the threshold
whitelist = ["ChatGPT*", "Codex*", "CCSwitch*", "NewAPI*"]
```

A whitelisted declaration releases ballast memory and is granted immediately from the
prealloc pool; when the pool is exhausted it spills to the general budget and **queues
like everyone else**. Non-whitelisted tasks use the general budget only. On Linux the
ballast sets `oom_score_adj=1000` so the OOM killer takes it first.

## CLI

| Command | Purpose |
|---|---|
| `run --ram <MB> [--disk <MB>] --eta <s> --purpose "<t>" [--persistent] -- <cmd...>` | declare→wait→run→release+checkpoint, propagates child exit code |
| `declare --name <n> --ram <MB> [--disk <MB>] --eta <s> --purpose "<t>" [--pid <p>] [--persistent]` | create a lease |
| `wait <ticket> [--timeout <s>]` / `claim <ticket>` | wait for / respond to an offer |
| `bind <ticket> --pid <p>` / `report <ticket> --ram <MB>` | attach process / override actual usage |
| `release <ticket> [--note "<t>"] [--checkpoint <path>] [--kill]` | close out + checkpoint |
| `status` / `ticket <ticket>` | inspect pools, leases, queue |
| `confirm <code>` / `deny <code>` | owner approval for persistent leases |
| `checkpoint list` / `checkpoint show <ticket>` | resume records |
| `config get [key]` / `config set <key> <value>` / `config path` | owner configuration |
| `init` / `prompt [--lang zh]` / `daemon start\|stop\|status` | setup & prompt kit |

Exit codes: `0` ok/granted · `1` error · `2` queued · `3` denied · `4` forfeited/expired ·
`5` awaiting owner confirmation. Output is single-line JSON by default (`--pretty` for humans).

## Configuration & paths

`resctl config path` shows the TOML location. Override everything with `RESCTL_HOME`
(used by tests). Defaults: Linux `~/.config/resctl` + `~/.local/share/resctl`;
Windows `%APPDATA%\resctl` + `%LOCALAPPDATA%\resctl`. State, an append-only audit log
(`events.jsonl`), and checkpoints persist there; the daemon recovers leases on restart.

## Build & test

```sh
cargo build --release
cargo test            # 11 integration tests; 6 cross-platform, 5 Unix-only
cargo clippy --all-targets -- -D warnings
```

CI runs fmt + clippy + build + test on `ubuntu-latest` and `windows-latest`.

## License

GPL-3.0-or-later. See [LICENSE](LICENSE). Copyright © 2026 StarsailsClover.