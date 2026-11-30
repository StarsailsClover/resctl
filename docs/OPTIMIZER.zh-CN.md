# Windows 内存优化器

## 证据来源

Windows 内存维护命令接入以下只读 REA 成果包：

`C:\Users\Sails\Documents\Workspace\02-Research\MicrosoftPCManager-RAMMap-REA-2026-11-28`

映射依据为 `PCM-07`、`PCM-08`、`PCM-09`、`RAM-01`、`RAM-03`、`RAM-04`。

## 预设

| 预设 | 已还原动作 | 确认词 |
|---|---|---|
| `conservative` | priority-0 standby 清理，class 80 command 5 | `APPLY` |
| `balanced` | 先收缩进程工作集，再清理 priority-0 standby | `APPLY` |
| `full` | PC Manager mask `0x7F`，全部 7 个动作 | `APPLY-HIGH-RISK` |
| `rammap` | RAMMap 顺序：`-Ew`、`-Es`、`-Em`、`-Et`、`-E0` | `APPLY-HIGH-RISK` |

`optimize plan` 只读。`optimize apply` 需要管理员提权令牌，并启用与已核验工具相同的
权限集合；每个动作独立报告 NTSTATUS 或 Win32 错误，手工执行结果写入 `events.jsonl`。

## 主动限制

- 不结束任何进程。
- 不执行 PC Manager `MemoryBoostMask == 0` 时的逐进程工作集 fallback。
- 自动模式只接受 `conservative`。
- 只有队列任务确实被 RAM 阻塞且冷却时间已到时才自动执行。
- `full` 与 `rammap` 永不自动执行。
- 不允许绕过任何队列准入或磁盘保底。

## 配置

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

RAM 到阈值时，daemon 尝试保守内存计划；磁盘到保底线时，扫描并删除已核验的临时/缓存候选。
自动内存优化要求 daemon 从管理员终端启动；普通文件清理按当前权限继续执行。

## 清理排除

`clean scan` 与自动清理在扫描前永久排除整个电脑使用痕迹族，包括 cookies、历史记录、
浏览器 Session、剪贴板、最近访问、事件日志、Windows 日志目录和 Prefetch。
执行计划前再次验证规则身份、根目录边界、时间阈值、reparse point 和 Hidden+System 文件。
