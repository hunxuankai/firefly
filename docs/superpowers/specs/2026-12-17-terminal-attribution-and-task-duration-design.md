# Firefly 终端来源识别与任务耗时追踪设计文档

**日期**：2026-12-17  
**状态**：待审阅  
**目标**：让用户在 Firefly 界面内（总览与实时页 + 请求日志页）直观识别每一条请求及每一轮连续 Agent 任务来自哪个本地终端，并按耗时快速定位执行时间最长的终端与请求。

---

## 1. 背景与目标

用户通常同时打开多个本地终端标签页（Windows Terminal、VS Code 集成终端等）并行运行 Claude Code、Codex CLI 等 AI 编程客户端，所有流量都经过 Firefly 本地代理。现有实现仅在 Codex 插件 `onEnrichDiagnostics` 阶段于请求结束后通过 `thread-id` 查询本机 `session_index.jsonl`，存在三个局限：

1. 仅对 Codex 生效，无法覆盖 Claude Code 及其他 CLI/脚本客户端；
2. 仅在请求完成后落库，请求进行中或触发 429 重试倒计时时实时面板无法区分终端；
3. 只能看到单次请求耗时，无法看到同一终端多轮连续 Agent 请求构成的整轮任务持续时长。

### 需求边界

- **同时覆盖实时盯盘与事后复盘**：实时页一眼找出正在跑且耗时最久的终端；日志页支持按耗时排序、按终端筛选与按终端任务聚合回看。
- **同时度量单次请求耗时与连续任务耗时**：既看单条 API 请求的 `elapsed_ms` / `duration_ms`，也看同一终端一轮连续多轮请求的**任务跨度时长（`span_duration_ms`）**和**累计模型耗时（`model_duration_ms`）**。
- **纯看板展示，不做打扰**：只在 Firefly 窗口的实时页与日志页呈现，不增加桌面通知弹窗或托盘改动，不新增一级侧边栏导航。
- **零客户端配置（保留可选头覆盖）**：本机回环请求自动反查终端标题/宿主/目录，无需修改任何 AI 客户端配置；同时支持可选请求头 `X-Firefly-Terminal` 供 WSL2 / Docker / 远端脚本显式声明（转发上游前剥离）。
- **零故障传染**：终端识别的任何失败、超时或平台受限绝不阻塞或中断代理转发与日志写入。

---

## 2. 总体架构与模块划分

将能力拆分为 4 个边界清晰的单元：

| 单元 | 位置 | 单一职责 |
|---|---|---|
| 终端来源解析器 | `crates/firefly-core/src/client_source.rs` | 将 `(peer_addr, local_addr)` 与可选 `X-Firefly-Terminal` 头解析为 `ClientSource`；负责 TCP 表反查、进程父链识别、Windows 独立 Console Title Worker 管理、标题清洗与逐级降级。 |
| 连续任务切分与聚合 | `crates/firefly-core/src/terminal_tasks.rs` | 纯函数模块：合并历史 `request_logs` 与当前活跃 `LiveRequest`，按 `terminal_key` 与切分规则（5 分钟空闲或实质标题变更）生成 `TerminalTaskSummary` 排行，并供内存态实时追踪当前任务的 `task_started_at`。 |
| 持久化与实时状态扩展 | `crates/firefly-core/src/{db,live,proxy,control_api}.rs` | `ProxyState` 传入 `ConnectInfo<SocketAddr>` 与本地监听地址；SQLite `request_logs` 幂等迁入来源列；`LiveRequest` 携带终端元数据与 `task_started_at`；Control API 扩展 `/api/logs` 并新增 `/api/terminals/tasks`。 |
| 前端展示与下钻 | `ui/src/components/{LiveRequestBar,TerminalTaskBoard}.tsx`、`ui/src/pages/{LivePage,LogsPage}.tsx`、`ui/src/App.tsx` | 实时队列按耗时降序展示终端标题与双计时；实时页展示「终端任务耗时排行」卡片并支持一键下钻到日志页；日志页支持终端筛选、耗时排序、明细/任务汇总视图切换与追踪抽屉展示完整来源信息。 |

### 数据流

```text
本地客户端 (claude.exe / codex.exe / ...)
   │ TCP 127.0.0.1:ephemeral -> 127.0.0.1:proxy_port
   ▼
proxy_handler (获取 ConnectInfo(peer_addr) + 读取并剥离 X-Firefly-Terminal)
   ├── 立即(总超时≤150ms，典型~2–3ms): resolver.resolve_initial(peer_addr, proxy_local_addr, header)
   │     ├── Step 1: 本地 TCP 表 (peer_addr, proxy_local_addr) -> client_pid (带短 TTL 缓存)
   │     └── Step 2: 局部进程父链 + Windows Console Title Worker (≤100ms) / 降级链 -> ClientSource
   ├── LiveStateManager::register(...) 立即写入 client_title / client_app / terminal_key / task_started_at
   │     └── SSE 推送给前端 LiveRequestBar，并触发 TerminalTaskBoard 刷新
   ├── 正常上游代理转发（X-Firefly-Terminal 已剥离）
   └── finalize_and_persist(...) 将 client_* 与 terminal_key 随 RequestLogRow 写入 SQLite
```

---

## 3. 底层终端来源采集与降级机制（`client_source.rs`）

### 3.1 核心数据结构

```rust
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClientSource {
    /// 稳定终端实例键：
    /// - 本机进程：`pid:<pid>:<start_time_secs>`（防 PID 复用）
    /// - 显式头声明：`header:<normalized_title>`
    pub terminal_key: String,
    /// 最终用于界面展示的标题（清洗并降级，保证非空且长度 <= 120 字符）
    pub client_title: String,
    /// 该标题是否为真实显式终端标题（true）还是默认/目录/进程名降级（false）
    pub client_title_is_explicit: bool,
    /// 宿主终端或应用名（如 "Windows Terminal", "VS Code", "Cursor", "WezTerm", "Git Bash"）
    pub client_app: Option<String>,
    /// 客户端工作目录完整路径
    pub client_cwd: Option<String>,
    /// 发起请求的客户端进程 PID
    pub client_pid: Option<u32>,
}
```

### 3.2 `ConnectInfo` 接入与测试兼容

- `control_api.rs` 启动代理服务时改为：
  `axum::serve(proxy_listener, proxy_app.into_make_service_with_connect_info::<SocketAddr>())`
- `ProxyState` 增加：
  - `pub proxy_local_addr: Option<SocketAddr>`（监听绑定后的真实 `local_addr`，单元测试用 `router(state)` 时可为 `None`）
  - `pub client_resolver: Arc<dyn ClientSourceResolver>`（默认实现为本机解析器，测试可注入 mock）
- `proxy_handler` 从 `req.extensions().get::<ConnectInfo<SocketAddr>>().map(|ci| ci.0)` 读取 `peer_addr`，不使用必选提取器，确保所有通过 `tower::ServiceExt::oneshot` 直接调用 `router` 的现有测试零破坏。
- 若请求携带非空 `X-Firefly-Terminal` 请求头：
  - 优先采用该头的值（清洗后截断至 120 字符），`terminal_key = format!("header:{normalized}")`，`client_title_is_explicit = true`；
  - 在 `proxy_handler` 构造 `effective_headers` 或转发上游前**无条件移除 `x-firefly-terminal`**（同时也从 `replay_payload` 敏感/内部头中保持一致处理，记录到 `ClientSource` 即可）。
- 若未携带 `X-Firefly-Terminal` 且 `peer_addr` 存在且 `peer_addr.ip().is_loopback()`：进入本机 TCP → PID → 元信息解析管线；否则返回 `None`。

### 3.3 Socket → PID 映射

- **缓存策略**：维护有界 LRU/Map（最多 256 条，TTL 30 秒），以 `(peer_addr, local_addr)` 为键缓存 `client_pid`。Keep-Alive 复用连接直接命中，跳过 TCP 表扫描；每次请求仍独立查询实时终端标题（因为 AI CLI 会在同一连接/进程生命周期内动态修改终端标题）。
- **Windows**：调用 `iphlpapi.dll` 的 `GetExtendedTcpTable`（按 `peer_addr` 地址族分别查 `AF_INET` / `AF_INET6`，表类型 `TCP_TABLE_OWNER_PID_CONNECTIONS`），匹配 `local_addr == peer_addr && remote_addr == proxy_local_addr` 且状态为 `ESTABLISHED`（兼容 `CLOSE_WAIT` / `FIN_WAIT` 以防极短连接刚开始挥手）取得 `dwOwningPid`。无需管理员权限。
- **Linux**：扫描 `/proc/net/tcp`（IPv4）或 `/proc/net/tcp6`（IPv6）定位匹配四元组的 socket inode，再扫描当前用户进程 `/proc/<pid>/fd/*` 找到 `socket:[<inode>]` 对应的 PID。
- **macOS**：使用 `libproc`（`proc_listallpids` + `proc_pidinfo(PROC_PIDLISTFDS)` + `proc_pidfdinfo(PROC_PIDFDSOCKETINFO)`）匹配四元组取得 PID。

### 3.4 进程父链与宿主识别

使用工作区已有的 `sysinfo = "0.33"`，仅对目标 `pid` 及其逐级父进程（最多 8 层）调用精准刷新（`ProcessesToUpdate::Some(&[pid])` + `ProcessRefreshKind::nothing().with_cwd(UpdateKind::Always)`，绝不扫描全系统进程）：

- 获取目标进程 `name`、`start_time()`（用于生成 `pid:<pid>:<start_time_secs>`）、`cwd()`。
- 向上遍历父进程链识别宿主终端/IDE（大小写不敏感匹配可执行文件名）：
  - `windowsterminal.exe` → `Windows Terminal`
  - `code.exe` / `code - insiders.exe` → `VS Code`
  - `cursor.exe` → `Cursor`
  - `windsurf.exe` → `Windsurf`
  - `wezterm-gui.exe` / `wezterm-gui` → `WezTerm`
  - `alacritty.exe` / `alacritty` → `Alacritty`
  - `mintty.exe` → `Git Bash`
  - `tabby.exe` → `Tabby`
  - `hyper.exe` → `Hyper`
  - `iterm2` → `iTerm2`、`terminal` → `Terminal.app`、`ghostty` → `Ghostty`、`kitty` → `Kitty`、`warp` → `Warp`
  - 若父链包含 `tmux` 则记录宿主或回退到已知终端。
  - 若均未命中，则回退使用去 `.exe` 后缀的客户端进程名（如 `claude`、`codex`、`node`）。

### 3.5 Windows 实时终端标题 Worker 隔离设计

直接在主进程调用 `FreeConsole() + AttachConsole(pid)` 会破坏 `firefly serve` / `tauri dev` 的自身控制台，且附着期间目标终端收到 `Ctrl+C` 或关闭会向 Firefly 进程派发信号。

**隔离架构**：
- 在 `crates/firefly-cli/src/main.rs` 和 `src-tauri/src/main.rs` 的 `main()` **第一行**（早于 Clap / Tauri / Tokio 初始化）检查：
  ```rust
  if firefly_core::client_source::maybe_run_console_title_worker() {
      return; // 或 ExitCode::SUCCESS
  }
  ```
- 当进程收到参数 `--internal-console-title-worker` 时，进入极简同步循环（不启 Tokio，不创窗口）：
  1. 先执行一次 `FreeConsole()` 确保自身不附着任何控制台；
  2. 从 `stdin` 逐行读取无符号整数 `<pid>\n`；
  3. 执行 `AttachConsole(pid)` → `GetConsoleTitleW(&mut buf)` → `FreeConsole()`；
  4. 向 `stdout` 输出单行 JSON：`{"ok":true,"title":"..."}` 或 `{"ok":false}` 并立即 `flush`；
  5. `stdin` EOF 时退出进程。
- 主进程中的 `WindowsConsoleTitleClient` 懒启动子进程（首次需要查询时才启动，标志 `CREATE_NO_WINDOW | DETACHED_PROCESS`），通过 `Mutex` 串行化单次请求，单次读写超时 **100ms**：
  - 正常响应约 0.4–1ms；
  - 若 worker 异常退出或超时，关闭旧进程并在后续请求按最小间隔（如 2 秒退避）自动重建，不抛错给上层。
- **整个 `resolve_initial` 总超时上限为 150ms**（在 `tokio::task::spawn_blocking` 中运行，避免阻塞 Tokio worker 线程），超时则放弃识别并返回 `None`。

### 3.6 标题清洗与逐级降级规则

1. **清洗 (`normalize_terminal_title`)**：
   - 移除控制字符（`\r`, `\n`, `\t`, ASCII 控制字符，替换为单空格并折叠连续空白）。
   - 循环剥离常见 CLI 动态旋转/状态前缀符号（位于字符串开头，后跟空白或直接紧跟文本）：
     - Braille 盲文区 `U+2800..=U+28FF`（如 `⠋⠙⠹⠸⠼⠴⠦⠧⠇⠏⠐⠂⠈⠁⠄⠠`）
     - 常见圆盘/星号/沙漏状态符号：`◐ ◑ ◒ ◓ ✳ ✻ ✽ ✶ ✢ ⏺ ● ○ ◌ ⏳ ⌛ ⠋`
   - 截断至最多 120 个字符（按 UTF-8 字符边界截断，超长追加 `…`）。
2. **判断是否为有效显式标题 (`is_meaningful_explicit_title`)**：
   - 以下情况视为**无效/通用默认标题**（`false`）：
     - 清洗后为空；
     - 匹配常见 shell 路径或默认窗口名（忽略大小写与前后 `Administrator:` / `管理员:` 前缀）：
       `cmd.exe`、`powershell.exe`、`pwsh.exe`、`bash.exe`、`sh.exe`、`zsh`、`fish`、`wsl.exe`、`Command Prompt`、`命令提示符`、`Windows PowerShell`、`PowerShell`、或以 `C:\` / `\` / `/` 开头且以 `.exe` 结尾的纯可执行文件路径；
     - 纯工具默认标题（无具体任务信息）：`claude`、`Claude Code`、`codex`、`Codex`、`node`、`python`。
3. **逐级降级链**（取第一个非空结果）：
   1. **显式终端标题**（Windows ConPTY `GetConsoleTitleW` 或 macOS/Linux `tmux` pane/window title），且通过 `is_meaningful_explicit_title` → `client_title_is_explicit = true`；
   2. **父链可见窗口标题**（Windows `EnumWindows` + `GetWindowTextW`，**明确跳过 `WindowsTerminal.exe`** 避免把后台标签页误标为前台激活标签页；对 `mintty` / 独立 IDE 窗口有效），且通过 `is_meaningful_explicit_title` → `client_title_is_explicit = true`；
   3. **宿主 + 目录末级名**（如 `VS Code · firefly`、`Windows Terminal · firefly`）或纯目录末级名（如 `firefly`）→ `client_title_is_explicit = false`；
   4. **客户端进程名**（去 `.exe` 后缀，如 `claude`、`codex`）→ `client_title_is_explicit = false`。

---

## 4. 数据模型、连续任务切分与 Control API

### 4.1 SQLite Schema 扩展（`crates/firefly-core/src/db.rs`）

在 `request_logs` 表新增 6 列：

```sql
terminal_key TEXT,
client_title TEXT,
client_title_is_explicit INTEGER NOT NULL DEFAULT 0,
client_app TEXT,
client_cwd TEXT,
client_pid INTEGER
```

- **幂等自动迁移**：在 `Database::open` / `Database::open_in_memory` 初始化 schema 之后，执行 `PRAGMA table_info(request_logs)`，对缺失列逐条执行 `ALTER TABLE request_logs ADD COLUMN ...`，并创建索引：
  ```sql
  CREATE INDEX IF NOT EXISTS idx_request_logs_terminal_created
      ON request_logs(terminal_key, created_at DESC);
  CREATE INDEX IF NOT EXISTS idx_request_logs_duration
      ON request_logs(duration_ms DESC, created_at DESC);
  ```
- `RequestLogRow` 同步新增这 6 个字段（`client_title_is_explicit: bool`，其余为 `Option<String>` / `Option<u32>`，带 `#[serde(default)]` 以保持反序列化兼容）；`RequestLogRow::stub` 默认填 `None` / `false`。

### 4.2 实时状态扩展（`crates/firefly-core/src/live.rs`）

- `LiveRequest` 与 `LivePatch` 新增字段（均带 `#[serde(default)]`）：
  - `terminal_key: Option<String>`
  - `client_title: Option<String>`
  - `client_title_is_explicit: bool`
  - `client_app: Option<String>`
  - `client_cwd: Option<String>`
  - `client_pid: Option<u32>`
  - `task_started_at: Option<String>`（该终端当前连续任务的起始时间，RFC 3339 毫秒 UTC）
- **`task_started_at` 计算时机**：
  - `LiveStateManager` 维护轻量内存游标 `HashMap<String, TerminalTaskCursor>`（记录每个 `terminal_key` 最近一轮任务的 `task_started_at`、`last_activity_at`、`title`、`title_is_explicit`）。
  - 请求注册并解析出 `ClientSource` 后：
    - 若内存中无该 `terminal_key` 的游标（例如刚重启 Firefly），向 SQLite 查该 `terminal_key` 最近 10 条日志回溯出当前活跃段起点；
    - 按第 4.3 节完全一致的切分规则决定延续上一段的 `task_started_at` 还是以本次 `started_at` 开启新段，并更新游标；
    - 请求结束时同步刷新游标的 `last_activity_at` 为当前结束时间。

### 4.3 连续任务切分与聚合算法（`crates/firefly-core/src/terminal_tasks.rs`）

定义常量：`pub const DEFAULT_IDLE_GAP_MS: i64 = 5 * 60 * 1000;`（5 分钟）。

输入样本统一抽象为 `TaskRequestSample`（可同时由已完成 `RequestLogRow` 和活跃 `LiveRequest` 构造）：
- `request_id: String`
- `terminal_key: String`（缺失 `terminal_key` 的记录不参与终端任务聚合）
- `client_title: String`
- `client_title_is_explicit: bool`
- `client_app: Option<String>`
- `client_cwd: Option<String>`
- `client_pid: Option<u32>`
- `started_at_ms: i64`
- `ended_at_ms: i64`（已完成：`started_at_ms + duration_ms.max(0)`；进行中：`now_ms.max(started_at_ms)`）
- `duration_ms: i64`（已完成：`row.duration_ms.max(0)`；进行中：`(now_ms - started_at_ms).max(0)`）
- `retries: u32`
- `is_error: bool`（已完成且 `status.is_none()` 或 `status >= 400`）
- `is_active: bool`
- `is_retrying: bool`

**聚合步骤**：
1. 合并时间窗口内的已完成日志与当前活跃请求；若同一个 `request_id` 同时出现（刚落库尚未从 live 移除的极短竞态窗口），保留已完成记录（或按 `is_active = false` 优先去重）。
2. 按 `terminal_key` 分组；每组内部按 `(started_at_ms ASC, request_id ASC)` 排序。
3. 顺序扫描构建连续任务段（`Segment`）：
   - 对下一条样本 `s`，计算 `gap_ms = s.started_at_ms - seg.last_ended_at_ms`；
   - **切分条件（满足任一即开新段）**：
     1. `gap_ms > idle_gap_ms`（空闲超过 5 分钟）；
     2. `seg.title_is_explicit && s.client_title_is_explicit && !seg.title.eq_ignore_ascii_case(&s.client_title)`（两个请求均为真实显式标题且内容不同，代表同标签页切换了新任务）。
   - **合并更新规则（未切分）**：
     - 若 `!seg.title_is_explicit && s.client_title_is_explicit`：原地升级 `seg.title = s.client_title`、`seg.title_is_explicit = true`（解决第 1 轮还是默认标题、第 2 轮 CLI 自动生成任务标题的场景，不误切）；
     - 若 `seg.client_app.is_none()` 则补全 `s.client_app`，`client_cwd` 同理；
     - `seg.last_ended_at_ms = seg.last_ended_at_ms.max(s.ended_at_ms)`；
     - `seg.last_active_at_ms = seg.last_active_at_ms.max(if s.is_active { now_ms } else { s.ended_at_ms })`；
     - 累加 `model_duration_ms += s.duration_ms`、`request_count += 1`、`retry_count += s.retries`、`error_count += u32::from(s.is_error)`；
     - 更新 `max_request_duration_ms = max(max_request_duration_ms, s.duration_ms)`；
     - 若 `s.is_active`：`seg.is_active = true`，记录 `s.request_id` 至 `active_request_ids`，若 `s.is_retrying` 则 `seg.is_retrying = true`。
4. 产出 `TerminalTaskSummary`：
   - `task_id`: `format!("{}@{}", seg.terminal_key, seg.first_request_id)`
   - `span_duration_ms`: `((if seg.is_active { now_ms.max(seg.last_ended_at_ms) } else { seg.last_ended_at_ms }) - seg.started_at_ms).max(0)`
   - `model_duration_ms`, `max_request_duration_ms`, `request_count`, `retry_count`, `error_count`
   - `started_at`, `last_active_at`（均为固定宽度 RFC 3339 毫秒 UTC）
   - `terminal_key`, `client_title`, `client_app`, `client_cwd`, `client_pid`, `is_active`, `is_retrying`, `active_request_ids`
5. **排序规则**：
   - 始终将 `is_active == true` 的任务排在 `is_active == false` 之前；
   - 组内按 `sort` 参数排序：
     - `span_desc`（默认）：`span_duration_ms DESC, last_active_at DESC`
     - `model_desc`：`model_duration_ms DESC, span_duration_ms DESC`
     - `recent`：`last_active_at DESC, span_duration_ms DESC`

### 4.4 Control API 契约（`crates/firefly-core/src/control_api.rs`）

#### 扩展 `GET /api/logs`
在 `LogsQueryParams` 与 `LogQueryFilter` 中新增可选参数（完全向后兼容）：
- `terminal_key`（别名 `terminalKey`）：精确匹配 `r.terminal_key = ?`
- `client`（别名 `clientQuery`）：对 `client_title`、`client_app`、`client_cwd` 做大小写不敏感子串模糊匹配（`LIKE '%...%' ESCAPE '\'`）
- `sort`：
  - `created_desc`（默认）：`ORDER BY r.created_at DESC, r.id DESC`
  - `duration_desc`：`ORDER BY r.duration_ms DESC, r.created_at DESC`
  - 非法值返回 `400 invalid_sort`

#### 新增 `GET /api/terminals/tasks`
- 查询参数：
  - `window`: `today`（默认，取本机本地时区当日 `00:00:00` 转为 UTC 起始时间） | `24h`（`now - 24h`） | `7d`（`now - 7d`）；非法值返回 `400 invalid_window`
  - `since`（可选）：RFC 3339 时间戳，传入时覆盖 `window` 起始边界（便于精确范围查询与确定性测试）
  - `sort`: `span_desc`（默认） | `model_desc` | `recent`；非法值返回 `400 invalid_sort`
  - `limit`: 默认 `50`，范围 `1..=200`
- 响应结构：
  ```json
  {
    "window": "today",
    "sort": "span_desc",
    "idleGapMs": 300000,
    "activeTerminals": 2,
    "items": [
      {
        "task_id": "pid:41424:1765920000@req-001",
        "terminal_key": "pid:41424:1765920000",
        "client_title": "请求中的终端标题",
        "client_app": "Windows Terminal",
        "client_cwd": "D:\\Kai\\Project\\Rust\\firefly",
        "client_pid": 41424,
        "is_active": true,
        "is_retrying": false,
        "started_at": "2026-12-17T08:10:00.000Z",
        "last_active_at": "2026-12-17T08:18:40.000Z",
        "span_duration_ms": 520000,
        "model_duration_ms": 184000,
        "max_request_duration_ms": 48200,
        "request_count": 12,
        "retry_count": 1,
        "error_count": 0,
        "active_request_ids": ["req-012"]
      }
    ]
  }
  ```

---

## 5. 前端界面交互设计

### 5.1 统一视觉规则（耗时分级与终端标签）
- **展示标题优先级**：`client_title || session_title`（若均为空则不显示终端标签）。
- **目录简写 helper (`shortCwdName`)**：从 Windows `\` 或 Unix `/` 路径提取末级目录名（如 `D:\Kai\Project\Rust\firefly` → `firefly`），完整路径放在 `title` tooltip 中。
- **长耗时高亮阈值**（`ui/src/utils/format.ts` 新增纯函数 `durationHighlightClass`）：
  - `< 30_000 ms`：常规中性色
  - `30_000 .. 120_000 ms`（30s ~ 2m）：琥珀色（`text-amber-700 dark:text-amber-300` / 徽章背景 `bg-amber-500/15`）
  - `>= 120_000 ms`（>= 2m）：红色（`text-rose-700 dark:text-rose-300` / 徽章背景 `bg-rose-500/15`）

### 5.2 总览与实时页（`LivePage` + `LiveRequestBar` + `TerminalTaskBoard`）

1. **`LiveRequestBar` 增强**：
   - 渲染前对 `requests` 按 `liveElapsedMs` **降序排列**（耗时最长的请求永远排在最上方）。
   - 顶部标签行在站点/协议旁突出展示终端标签（`Terminal` 图标 + `client_title || session_title`），紧跟次级元数据标签 `client_app` + `shortCwdName(client_cwd)`（悬浮 tooltip 显示完整目录与 `PID`）。
   - 底部指标行展示：
     - 「本次已耗时 `<formatDurationMs(liveElapsedMs)>`」（带长耗时分级着色）；
     - 若 `req.task_started_at` 存在且 `liveTaskElapsedMs > liveElapsedMs + 1000`：并排显示「本轮任务 `<formatDurationMs(liveTaskElapsedMs)>`」。
2. **新组件 `TerminalTaskBoard`（放在 `LivePage` 的「实时请求队列」正下方、「今日统计」正上方）**：
   - 标题：`终端任务耗时排行` + 当前活跃终端数徽章。
   - 右上角轻量控制条：
     - 窗口切换：`今日` / `24h`
     - 排序切换：`任务跨度` / `模型耗时` / `最近活跃`
   - 列表行（紧凑高信息密度，支持本地 1s 计时器对 `is_active === true` 的行平滑递增 `span_duration_ms` 与 `model_duration_ms`）：
     - 左列：状态圆点（运行中绿/琥珀脉动、空闲灰）+ 终端标题 + 次行 `client_app · shortCwdName`（tooltip 展示完整路径与 PID）；
     - 中列：任务跨度时长（主数字 + 相对列表最大值的浅琥珀/红进度条，一眼识别最长任务）；
     - 右列：累计模型耗时、请求数 / 重试数、单次最长耗时（如 `模型 3m 04s · 12 次 · 最长 48s`）。
   - 空状态：无终端任务记录时显示紧凑提示（不占大块高度）。
   - **一键下钻**：点击任意行调用 `onInspectTerminalTask(task)` → `App.tsx` 切换到 `logs` 标签页，并将 `{ terminalKey: task.terminal_key, label: task.client_title, since: task.started_at, until: task.is_active ? undefined : task.last_active_at }` 传给 `LogsPage`。
   - 数据刷新：在 `App.tsx` 中随初始加载、SSE `started` / `finished` 事件（节流防抖 300ms）及 `live` 页 5s 定时刷新一并拉取 `GET /api/terminals/tasks`。

### 5.3 请求日志页（`LogsPage`）

- **筛选与排序栏**：
  - 支持外部传入 `initialTerminalFilter`（来自实时页下钻）；激活时展示醒目的可关闭胶囊 `终端: <label> ×`（点 `×` 清除 `terminal_key` 及时间段限制）。
  - 新增「终端关键词」搜索框（绑定 `client` 查询参数，按标题/宿主/目录搜索）。
  - 新增排序分段开关：`最新优先`（`created_desc`） / `耗时最长`（`duration_desc`）。
  - 新增视图分段开关：`请求明细` / `终端任务汇总`（汇总视图调用 `GET /api/terminals/tasks`，支持 `今日 / 24h / 7天` 与排序切换，点击某行切回 `请求明细` 并锁定该任务）。
- **请求明细表格**：
  - 在路径列次行（或独立紧凑来源列）优先显示 `row.client_title || row.session_title` 与 `row.client_app` 小标签；
  - 耗时列应用 `durationHighlightClass(row.duration_ms)`，长耗时请求一目了然。
- **追踪抽屉**：
  - 在概要卡片下方新增「来源终端」区块（当任一 `client_*` 字段非空时展示）：终端标题、宿主应用、PID、完整工作目录；保留原有 `会话标题 / Session ID` 展示。

---

## 6. 边界情况与错误处理

| 场景 | 预期行为 |
|---|---|
| 短连接在 `resolve_initial` 前已关闭 | TCP 表未找到对应四元组，安全返回 `None`，请求继续转发，无错误日志刷屏（`debug` 级别记录）。 |
| Windows Console Title Worker 启动失败、超时（>100ms）或意外退出 | 单次标题查询返回 `None`，自动走窗口标题 / 宿主+目录名 / 进程名降级链；worker 按 2s 退避冷却重建。 |
| Windows Terminal 后台标签页 | 通过 `AttachConsole(pid)` 读该标签页独立 ConPTY Console Session 的标题，跳过 `WindowsTerminal.exe` 主窗口标题，确保后台标签页标题精准且不串台。 |
| 两个终端标签页同名 | 各自进程有不同的 `terminal_key = pid:<pid>:<start_time_secs>`，实时状态与任务排行独立计算不合并。 |
| 同一终端刚启动第 1 轮为默认标题，第 2 轮 CLI 生成主题标题 | 第 1 轮 `client_title_is_explicit = false`，第 2 轮 `true`，算法原地升级该轮任务标题而非切分为两轮。 |
| 同一终端 `/clear` 后开启新主题 | 前后两轮均为显式标题且不同，自动切分为新一轮任务。 |
| 远端/非本机请求或 WSL2 请求 | 非 loopback 跳过本机反查；用户若需要识别可传 `X-Firefly-Terminal`，转发上游前剥离。 |
| 升级已有 SQLite 数据库 | `PRAGMA table_info` 幂等补齐新列，旧记录 `terminal_key = NULL` 在日志明细正常显示，不混入终端任务排行。 |

---

## 7. 测试与验证计划

1. **Rust 单元测试（`firefly-core`）**：
   - `client_source::tests`：旋转符剥离（`◐`、`◑`、`✳`、`⠋` 等）、默认壳路径过滤（`cmd.exe`、`powershell.exe`、`Administrator: ...`）、逐级降级优先级、`terminal_key` 格式、超长标题截断。
   - `terminal_tasks::tests`：5 分钟空闲切分、默认标题→显式标题原地升级不误切、显式标题 A→B 切分、活跃请求与历史日志同 `request_id` 去重、`span_duration_ms` / `model_duration_ms` / `max_request_duration_ms` 计算、活跃置顶与 3 种排序模式。
   - `db::tests`：老表结构（不含新列）打开时自动迁移成功；写入并读回 `client_*` 与 `terminal_key`；`query_logs` 的 `terminal_key`、`client` 模糊搜索、`sort=duration_desc` 验证。
2. **Rust 集成测试（`firefly-core`）**：
   - 启动真实绑定 `127.0.0.1:0` 的 `start_servers`（含 `into_make_service_with_connect_info`），由测试进程自身发出代理请求：
     - 验证自动反查到当前测试进程 `client_pid == std::process::id()` 与非空 `terminal_key` / `client_title`，并正确落库和出现在 `GET /api/terminals/tasks`；
     - 验证携带 `X-Firefly-Terminal: My Custom Task` 时记录 `client_title = "My Custom Task"`、`terminal_key = "header:My Custom Task"`，且上游 mock 服务器**未收到** `x-firefly-terminal` 头。
3. **前端单元测试（`ui` / Vitest）**：
   - `LiveRequestBar.test.tsx`：验证按耗时降序排序、展示 `client_title` 与 `client_app`、展示「本次已耗时」与「本轮任务」双计时、30s/2m 颜色高亮。
   - `TerminalTaskBoard.test.tsx`：验证排行展示、窗口/排序切换回调、点击终端任务行触发下钻回调。
   - 运行全量检查：`cargo test`（workspace + `src-tauri`）与 `pnpm --dir ui test` / `pnpm --dir ui build`。
