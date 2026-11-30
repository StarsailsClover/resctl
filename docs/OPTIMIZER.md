# Windows Memory Optimizer

## Provenance

The Windows memory-maintenance commands are based on the read-only REA package:

`C:\Users\Sails\Documents\Workspace\02-Research\MicrosoftPCManager-RAMMap-REA-2026-11-28`

The mapping is covered by REA evidence IDs `PCM-07`, `PCM-08`, `PCM-09`,
`RAM-01`, `RAM-03`, and `RAM-04`.

## Presets

| Preset | Recovered actions | Confirmation |
|---|---|---|
| `conservative` | priority-0 standby purge, class 80 command 5 | `APPLY` |
| `balanced` | process working sets, then priority-0 standby | `APPLY` |
| `full` | PC Manager mask `0x7F`; all seven recovered actions | `APPLY-HIGH-RISK` |
| `rammap` | RAMMap order: `-Ew`, `-Es`, `-Em`, `-Et`, `-E0` | `APPLY-HIGH-RISK` |

`optimize plan` is read-only. `optimize apply` requires an elevated token and
enables the same privilege set used by the verified tools. Each operation reports
its own NTSTATUS or Win32 error. Manual applies are appended to `events.jsonl`.

## Deliberate Limits

- Never kills processes.
- Never performs the PC Manager `MemoryBoostMask == 0` all-process working-set fallback.
- Auto mode accepts only `conservative`.
- Auto mode runs only when queued work is blocked by RAM and the cooldown has elapsed.
- `full` and `rammap` are never automatic.
- The optimizer does not bypass queue admission or any disk floor.

## Configuration

```toml
[optimizer]
enabled = true
preset = "conservative"
cooldown_secs = 300
min_shortfall_mb = 64
cleanup_enabled = true
cleanup_profile = "deep"
cleanup_cooldown_secs = 900
cleanup_max_candidates = 50000
```

At the RAM threshold the daemon attempts the conservative memory plan. At the disk floor
it scans and deletes verified temporary/cache candidates. An auto-optimizing memory
daemon must be started from an elevated terminal; ordinary cleanup continues at the
available privilege level.

## Cleanup Exclusion

`clean scan` and automatic cleanup permanently exclude the entire computer-usage-trace
family before scanning. This includes cookies, history, browser sessions, clipboard,
recent items, event logs, Windows log trees, and prefetch. Plans are revalidated before
deletion for rule identity, root boundary, age, reparse points, and Hidden+System files.
