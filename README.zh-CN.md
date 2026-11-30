# resctl

**面向多会话机器的 Agent 资源申报与排队 CLI。**

一台机器上跑着多个 Agent 会话（ChatGPT、Codex、Claude Code、CCSwitch 路由客户端、
NewAPI 服务、自研 Harness），各自拉起进程，彼此对内存和磁盘毫无感知。`resctl` 就是协调层：
一个注册进 PATH 的 CLI，加上一段简短的提示词契约，让 Agent **申报 → 等待 → 运行 → 释放**，
使有限资源被准入、排队、回收，而不是被耗尽。

- Rust 单二进制，**Linux + Windows**
- 许可证：**GPL-3.0-or-later** · 版权所有 © 2026 **StarsailsClover**
- 状态：v0.1 MVP

> 这是协调协议，不是沙箱。同用户 Agent 理论上可绕过；提示词契约与守护进程的各个时钟
> 让合规成为阻力最小的路径。硬隔离（cgroups / Job Objects）留作 MVP 后选项。

## 快速开始

```sh
cargo build --release
export PATH="$PWD/target/release:$PATH"

resctl init                      # 写默认配置、建目录、检查 PATH
resctl prompt --lang zh          # 把这段贴进 Agent 的系统提示词

# 一条命令合规（首选）；workdir 决定磁盘余量核算所在卷：
resctl run --ram 2048 --disk 512 --workdir "D:\\Workspace" --eta 600 --purpose "release 构建" -- cargo build --release

# 手动生命周期：
resctl declare --name cargo --ram 2048 --eta 600 --purpose "release 构建"
resctl wait t-xxxxxxxx           # 阻塞；排到时自动 claim
resctl bind t-xxxxxxxx --pid 4242
resctl release t-xxxxxxxx --note "构建完成；产物在 target/"
```

守护进程首次调用自动拉起（按用户隔离，回环 TCP + 令牌），无需安装服务。

## 工作原理

1. **申报**租约：进程名、预计 RAM/磁盘、用途、预计时长和 `workdir`。申报时 PID 可选（通常先申报后拉进程），之后绑定。
2. **准入**判断*投影*系统占用——当前 + 已承诺额度 + 本次申请——是否超 Owner 阈值；磁盘余量按 `workdir` 所在卷计算，同时 resctl 状态卷必须独立保持同一磁盘保底。可容纳 → `granted`；超 → `queued`。
3. **队列**提升首个可容纳的任务（可配严格 FIFO）。被排到的任务有 **120 s 应答窗口**去 `claim`；无应答则作废并提升下一位。
4. **运行并绑定**进程；守护进程持续实测 RSS。
5. **释放**校验进程已退出、写 **Checkpoint**、释放额度、提升队列。超 TTL 的弃管单点进程自动回收。

### 阈值（两种形式）

```toml
[thresholds]
ram_max_used_pct = 95        # 比值形式……
# ram_min_free_mb = 2048     # ……或剩余量形式（优先）
disk_min_free_mb = 2048      # 磁盘剩余空间下限
```

### 持久进程 —— Owner 申请码确认

长驻服务需要人类闸门：

```sh
resctl declare --name NewAPI --ram 512 --eta 86400 --purpose "网关" --persistent
# -> {"status":"awaiting_confirm","code":"k7f", ...}
```

Agent 把 **3 字符申请码**展示给 Owner，Owner 在*任意*终端批准：

```sh
resctl confirm k7f           # 或：resctl deny k7f
```

申请码 120 s 过期；错误猜测受限流。Agent 绝不能自我确认。持久租约无 TTL，但仍计入阈值、仍可释放。
`resctl run --persistent` 会把服务放入独立进程组，并把 stdout/stderr 写入
`<data-dir>/logs/<ticket>.log`。关闭调用终端或重启 daemon 不会停止服务；
只能通过 `resctl release <ticket> --kill` 显式停止。

### 预占用（ballast）+ 白名单

工具自身在牺牲式 ballast 进程里空占真实内存，使白名单进程类型申报时**即时获配**：

```toml
[prealloc]
enabled = true
ram_mb = 4096                # ballast 空占的预留池
# fill_to_threshold = true   # 或占满至阈值的全部余量
whitelist = ["ChatGPT*", "Codex*", "CCSwitch*", "NewAPI*"]
```

白名单申报释放 ballast 内存、从预占用池即时放行；池满则溢出到通用预算并**照常排队**。
非白名单只能用通用预算。Linux 上 ballast 设 `oom_score_adj=1000`，OOM 时先被杀。

### 自动 Windows 维护

维护管线接入已核验的 Microsoft PC Manager 3.23.3.0 与 RAMMap 1.63 行为，证据来源：
`C:\Users\Sails\Documents\Workspace\02-Research\MicrosoftPCManager-RAMMap-REA-2026-11-28`。

```sh
resctl optimize plan --preset conservative
resctl clean scan --profile deep --output .\clean-plan.json
```

`full` 与 `rammap` 只能人工执行，且必须使用 `--confirm APPLY-HIGH-RISK`。
所有预设都不会结束进程，也不会执行 PC Manager mask=0 时的逐进程工作集收缩 fallback。
`optimize apply` 需要管理员提权令牌。

```toml
[optimizer]
enabled = true               # 阈值自动维护
preset = "conservative"      # 自动模式只接受该预设
cooldown_secs = 300
min_shortfall_mb = 64
cleanup_enabled = true
cleanup_profile = "deep"
cleanup_cooldown_secs = 900
cleanup_max_candidates = 50000
```

RAM 触及预警阈值时，daemon 会尝试清理 priority-0 standby；磁盘触及保底线时，会扫描并永久删除
已核验的临时文件/缓存候选。**电脑使用痕迹整类硬排除**：cookies、历史记录、Session、
剪贴板、最近访问、事件日志、Windows 日志目录和 Prefetch 在计划生成前被过滤，执行前还会再次验证。

内存动作需要提权 daemon；文件清理按当前权限运行，未提权时自动跳过系统级规则。
`status` 和 `explain` 会展示两条自动维护策略及上次结果。

## 命令

| 命令 | 用途 |
|---|---|
| `run --ram <MB> [--disk <MB>] [--workdir <目录>] --eta <秒> --purpose "<文本>" [--persistent] -- <命令...>` | 申报→等待→运行→释放+Checkpoint；persistent 子进程写入独立日志，并跨终端/daemon 重启存活 |
| `declare --name <名> --ram <MB> [--disk <MB>] [--workdir <目录>] --eta <秒> --purpose "<文本>" [--pid <p>] [--persistent]` | 创建租约；不指定 workdir 时使用调用者当前目录 |
| `wait <ticket> [--timeout <秒>]` / `claim <ticket>` | 等待 / 应答复活 |
| `bind <ticket> --pid <p>` / `report <ticket> --ram <MB>` | 绑定进程 / 覆盖实际占用 |
| `release <ticket> [--note "<文本>"] [--checkpoint <路径>] [--kill]` | 收尾 + Checkpoint |
| `status` / `ticket <ticket>` / `explain <ticket>` | 查看资源池、租约、队列；explain 用 `ram`、`disk`、`system_disk` 标明阻塞项与缺口 |
| `optimize plan [--preset conservative\|balanced\|full\|rammap]` | 只输出准确的 Windows 内存操作计划，不改变系统 |
| `optimize apply --preset <预设> --confirm <确认词>` | 提权后显式执行内存维护，并逐项返回状态 |
| `clean scan [--profile quick\|deep] [--output <json>]` | 扫描已核验清理规则；电脑使用痕迹在规则层硬排除 |
| `clean apply --plan <json> --confirm CLEAN` | 对复核后的计划做二次边界验证并永久删除 |
| `confirm <码>` / `deny <码>` | Owner 批准 / 拒绝持久租约 |
| `checkpoint list` / `checkpoint show <ticket>` | 续作记录 |
| `config get [键]` / `config set <键> <值>` / `config path` | Owner 配置 |
| `init` / `prompt [--lang zh]` / `daemon start\|stop\|status` | 初始化与提示词套件 |

退出码：`0` 成功/已放行 · `1` 错误 · `2` 已排队 · `3` 被拒 · `4` 作废/到期 · `5` 等待 Owner 确认。
默认单行 JSON 输出（`--pretty` 给人看）。

## 配置与路径

`resctl config path` 显示 TOML 位置。`RESCTL_HOME` 可整体覆盖（测试用）。
默认：Linux `~/.config/resctl` + `~/.local/share/resctl`；Windows `%APPDATA%\resctl` + `%LOCALAPPDATA%\resctl`。
状态、追加式审计日志（`events.jsonl`）、Checkpoint 均存于此；守护进程重启时恢复租约。

## 构建与测试

```sh
cargo build --release
cargo test            # 共 30 项：16 个单元测试 + 14 个集成测试
cargo clippy --all-targets -- -D warnings
```

CI 在 `ubuntu-latest` 与 `windows-latest` 上跑 fmt + clippy + build + test。

## 许可证

GPL-3.0-or-later，见 [LICENSE](LICENSE)。版权所有 © 2026 StarsailsClover。
