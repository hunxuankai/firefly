# Terminal Attribution & Continuous Task Duration Tracking Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Automatically attribute local proxied AI requests to their originating terminal (real-time console title, host app, cwd, PID), aggregate consecutive requests into terminal tasks with span and model durations, and surface live & historical duration rankings in Firefly's Live and Logs pages.

**Architecture:** `firefly-core` adds two focused modules: `client_source.rs` (zero-config loopback TCP→PID→process-chain→isolated Windows Console Title Worker + cross-platform fallback, plus optional `X-Firefly-Terminal` header stripped before upstream) and `terminal_tasks.rs` (pure aggregation splitting tasks on >5m idle gaps or explicit title changes). SQLite `request_logs` migrates idempotently to store terminal metadata, `LiveStateManager` tracks per-terminal active task start timestamps, Control API exposes `/api/v1/terminals/tasks` and extended `/api/v1/logs`, and the React UI upgrades `LiveRequestBar`, adds `TerminalTaskBoard` on `LivePage`, and adds drill-down, duration sorting, and task summary view on `LogsPage`.

**Tech Stack:** Rust 2024 (`axum 0.8`, `tokio`, `rusqlite 0.34`, `sysinfo 0.33`, raw Win32/POSIX FFI without new crates), React 19 + TypeScript + Tailwind CSS v4 + Vitest (`ui/`), Tauri 2 (`src-tauri/`).

---

## File Structure

| File | Action | Responsibility |
|---|---|---|
| `crates/firefly-core/src/client_source.rs` | Create | `ClientSource` DTO, `ClientSourceResolver` trait, title normalization & fallback chain, TCP→PID lookup (Windows/Linux/macOS), `sysinfo` local ancestry & host-app detection, Windows detached `--internal-console-title-worker` subprocess & client. |
| `crates/firefly-core/src/terminal_tasks.rs` | Create | Pure task segmentation & aggregation (`TaskRequestSample`, `TerminalTaskSummary`, `TerminalTaskSort`, `aggregate_terminal_tasks`, `resolve_next_task_start`). |
| `crates/firefly-core/src/lib.rs` | Modify | Export `pub mod client_source;` and `pub mod terminal_tasks;`. |
| `crates/firefly-core/src/db.rs` | Modify | Idempotent `ALTER TABLE` migration for 6 `client_*` / `terminal_key` columns + indexes; extend `RequestLogRow`, `LogQueryFilter`, `LogSortOrder`; add `query_logs` filters/sorting and terminal-task window/cursor queries. |
| `crates/firefly-core/src/live.rs` | Modify | Extend `LiveRequest` & `LivePatch` with terminal fields + `task_started_at`; maintain `TerminalTaskCursor` inside `LiveStateManager`. |
| `crates/firefly-core/src/proxy.rs` | Modify | Extend `ProxyState` with `proxy_local_addr` & `client_resolver`; extract `ConnectInfo<SocketAddr>` and strip `x-firefly-terminal`; resolve `ClientSource` with 150ms cap, register into `LiveStateManager`, persist into `RequestLogRow`. |
| `crates/firefly-core/src/control_api.rs` | Modify | Serve proxy with `into_make_service_with_connect_info::<SocketAddr>()`; extend `GET /api/v1/logs` (`terminal_key`, `client`, `sort`); add `GET /api/v1/terminals/tasks`. |
| `crates/firefly-cli/src/main.rs` | Modify | Early intercept `--internal-console-title-worker` at start of `main()`. |
| `src-tauri/src/main.rs` | Modify | Early intercept `--internal-console-title-worker` at start of `main()`. |
| `src-tauri/src/lib.rs` | Modify | Update `LiveRequest` struct literal in unit tests for new fields. |
| `crates/firefly-core/tests/*.rs` & `crates/firefly-plugins/tests/*.rs` | Modify | Update existing `ProxyState` struct literals; add end-to-end tests for loopback attribution, header stripping, DB migration, and `/api/v1/terminals/tasks`. |
| `ui/src/types.ts` | Modify | Extend `LiveRequest`, `RequestLogRow`, `LogsQueryParams`; add `TerminalTaskSummary`, `TerminalTasksResponse`, `TerminalTaskWindow`, `TerminalTaskSort`, `LogsTerminalDrilldown`. |
| `ui/src/api/client.ts` | Modify | Extend `queryLogs` query params; add `getTerminalTasks`. |
| `ui/src/utils/format.ts` | Modify | Add `shortCwdName`, `durationHighlightClass`, `durationBadgeClass`. |
| `ui/src/components/LiveRequestBar.tsx` | Modify | Sort active requests by elapsed duration desc; display terminal title/app/cwd, dual timers (current request + task span), and 30s/2m highlight badges. |
| `ui/src/components/TerminalTaskBoard.tsx` | Create | Live & historical terminal task duration ranking board with window/sort controls, live ticking for active tasks, relative bar, and click-to-drill-down. |
| `ui/src/pages/LivePage.tsx` | Modify | Render `TerminalTaskBoard` directly beneath `LiveRequestBar`. |
| `ui/src/pages/LogsPage.tsx` | Modify | Add terminal drill-down pill, client keyword search, `created_desc` / `duration_desc` sort toggle, `Request List` / `Terminal Tasks` view toggle, duration highlights, and Trace drawer terminal-source card. |
| `ui/src/App.tsx` | Modify | Fetch/refresh terminal tasks on bootstrap, SSE events (debounced), and 5s live timer; wire drill-down navigation from `LivePage` to `LogsPage`. |
| `ui/src/__tests__/LiveRequestBar.test.tsx` | Create | Component tests for sorting, terminal attribution display, dual timers, and duration highlights. |
| `ui/src/__tests__/TerminalTaskBoard.test.tsx` | Create | Component tests for ranking rendering, sort/window switches, and drill-down callback. |

---

### Task 1: `client_source.rs` Core Types, Title Normalization, and Fallback Chain

**Files:**
- Create: `crates/firefly-core/src/client_source.rs`
- Modify: `crates/firefly-core/src/lib.rs:1-15`

- [ ] **Step 1: Export `client_source` in `crates/firefly-core/src/lib.rs`**

Edit `crates/firefly-core/src/lib.rs` to add `pub mod client_source;`:

```rust
pub mod client_source;
pub mod config;
pub mod control_api;
pub mod db;
pub mod hooks;
pub mod live;
pub mod protocol;
pub mod proxy;
pub mod sse;
```

- [ ] **Step 2: Create `crates/firefly-core/src/client_source.rs` with types, trait, pure normalization/fallback helpers, and unit tests**

```rust
//! Local client/terminal source attribution for proxied requests.
//!
//! Maps loopback TCP peer addresses (or an explicit `X-Firefly-Terminal` header)
//! to a normalized [`ClientSource`] carrying a stable `terminal_key`, cleaned display
//! title, host terminal/app name, working directory, and PID.

use std::net::SocketAddr;
use std::path::Path;

use serde::{Deserialize, Serialize};

/// Optional HTTP header allowing non-loopback or containerized clients (e.g. WSL2 / Docker)
/// to explicitly declare their terminal/task label. Stripped before forwarding upstream.
pub const TERMINAL_HEADER_NAME: &str = "x-firefly-terminal";

/// Maximum Unicode scalar characters retained in a normalized display title.
const MAX_TITLE_CHARS: usize = 120;

/// Resolved client/terminal attribution for a proxied request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClientSource {
    /// Stable terminal instance key (`pid:<pid>:<start_time_secs>` or `header:<normalized>`).
    pub terminal_key: String,
    /// Normalized display title (guaranteed non-empty and <= 120 chars).
    pub client_title: String,
    /// `true` if `client_title` came from an explicit terminal/window title or header;
    /// `false` if derived from a fallback (host+cwd, cwd, or process name).
    pub client_title_is_explicit: bool,
    /// Host terminal/IDE or client app name (e.g. `"Windows Terminal"`, `"VS Code"`, `"claude"`).
    pub client_app: Option<String>,
    /// Full client working directory path if available.
    pub client_cwd: Option<String>,
    /// Local OS process ID that initiated the TCP connection, if resolved.
    pub client_pid: Option<u32>,
}

/// Strategy interface for resolving client attribution on incoming proxy requests.
pub trait ClientSourceResolver: Send + Sync {
    /// Resolves attribution from the loopback socket pair and optional explicit header value.
    /// Implementations must be fast, bounded, and never panic; return `None` when unknown.
    fn resolve(
        &self,
        peer_addr: Option<SocketAddr>,
        local_addr: Option<SocketAddr>,
        explicit_header: Option<&str>,
    ) -> Option<ClientSource>;
}

/// Resolver that only honors explicit `X-Firefly-Terminal` headers and skips OS inspection.
/// Useful for deterministic unit tests and non-local proxy router tests.
#[derive(Debug, Default, Clone, Copy)]
pub struct HeaderOnlyClientSourceResolver;

impl ClientSourceResolver for HeaderOnlyClientSourceResolver {
    fn resolve(
        &self,
        _peer_addr: Option<SocketAddr>,
        _local_addr: Option<SocketAddr>,
        explicit_header: Option<&str>,
    ) -> Option<ClientSource> {
        explicit_header.and_then(resolve_from_explicit_header)
    }
}

/// Builds a [`ClientSource`] from a raw `X-Firefly-Terminal` header value.
pub fn resolve_from_explicit_header(raw: &str) -> Option<ClientSource> {
    let normalized = normalize_terminal_title(raw);
    if normalized.is_empty() {
        return None;
    }
    Some(ClientSource {
        terminal_key: format!("header:{normalized}"),
        client_title: normalized,
        client_title_is_explicit: true,
        client_app: Some("Custom Header".to_string()),
        client_cwd: None,
        client_pid: None,
    })
}

/// Strips control characters, collapses whitespace, trims common CLI spinner/status prefixes
/// (Braille spinners, quarter-circle spinners, Claude Code `✳`/`◐`/`◑`), and truncates to 120 chars.
pub fn normalize_terminal_title(raw: &str) -> String {
    let mut cleaned = String::with_capacity(raw.len());
    let mut prev_space = true;
    for ch in raw.chars() {
        if ch.is_control() || ch.is_whitespace() {
            if !prev_space {
                cleaned.push(' ');
                prev_space = true;
            }
        } else {
            cleaned.push(ch);
            prev_space = false;
        }
    }
    let mut slice = cleaned.trim();

    loop {
        let Some(first) = slice.chars().next() else {
            break;
        };
        if is_spinner_or_status_prefix(first) {
            let rest = slice[first.len_utf8()..].trim_start();
            // Only strip if followed by remaining text (avoid blanking single-char custom names unless space-separated)
            if !rest.is_empty() {
                slice = rest;
                continue;
            }
            return String::new();
        }
        break;
    }

    truncate_chars(slice, MAX_TITLE_CHARS)
}

fn is_spinner_or_status_prefix(ch: char) -> bool {
    ('\u{2800}'..='\u{28FF}').contains(&ch)
        || matches!(
            ch,
            '◐' | '◑'
                | '◒'
                | '◓'
                | '✳'
                | '✻'
                | '✽'
                | '✶'
                | '✢'
                | '⏺'
                | '●'
                | '○'
                | '◌'
                | '⏳'
                | '⌛'
        )
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    let count = s.chars().count();
    if count <= max_chars {
        return s.to_string();
    }
    let keep = max_chars.saturating_sub(1);
    let mut out: String = s.chars().take(keep).collect();
    out.push('…');
    out
}

/// Returns `true` when `normalized_title` carries meaningful task/terminal context rather than
/// a bare shell executable path or generic tool name.
pub fn is_meaningful_explicit_title(normalized_title: &str) -> bool {
    let mut trimmed = normalized_title.trim();
    if trimmed.is_empty() {
        return false;
    }

    // Strip Windows elevated shell prefixes like "Administrator: " or "管理员: ".
    for prefix in ["administrator:", "管理员:", "管理员："] {
        if let Some(rest) = strip_ascii_prefix_case_insensitive(trimmed, prefix) {
            trimmed = rest.trim();
        }
    }
    if trimmed.is_empty() {
        return false;
    }

    let lower = trimmed.to_ascii_lowercase();

    // Generic shell or tool names with no task-specific information.
    const GENERIC_TITLES: &[&str] = &[
        "cmd",
        "cmd.exe",
        "command prompt",
        "命令提示符",
        "powershell",
        "powershell.exe",
        "windows powershell",
        "pwsh",
        "pwsh.exe",
        "bash",
        "bash.exe",
        "git bash",
        "sh",
        "sh.exe",
        "zsh",
        "fish",
        "wsl",
        "wsl.exe",
        "conhost.exe",
        "openconsole.exe",
        "windows terminal",
        "claude",
        "claude code",
        "codex",
        "node",
        "node.exe",
        "python",
        "python.exe",
        "python3",
    ];
    if GENERIC_TITLES.contains(&lower.as_str()) {
        return false;
    }

    // Bare executable paths such as `C:\Windows\system32\cmd.exe` or `/usr/bin/bash`.
    let looks_like_windows_exe_path = lower.ends_with(".exe")
        && (lower.contains('\\') || lower.contains('/'))
        && !lower.contains(" - ");
    if looks_like_windows_exe_path {
        return false;
    }

    let looks_like_unix_shell_path = lower.starts_with('/')
        && !lower.contains(' ')
        && matches!(
            lower.rsplit('/').next(),
            Some("bash" | "zsh" | "sh" | "fish" | "pwsh" | "nu" | "claude" | "codex" | "node")
        );
    if looks_like_unix_shell_path {
        return false;
    }

    true
}

fn strip_ascii_prefix_case_insensitive<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    if s.len() < prefix.len() {
        return None;
    }
    let mut split_idx = 0usize;
    let mut s_chars = s.chars();
    for p_ch in prefix.chars() {
        let s_ch = s_chars.next()?;
        if s_ch.to_lowercase().to_string() != p_ch.to_lowercase().to_string() {
            return None;
        }
        split_idx += s_ch.len_utf8();
    }
    Some(&s[split_idx..])
}

/// Extracts the trailing directory component from either a Windows or POSIX path.
pub fn short_cwd_name(cwd: &str) -> Option<String> {
    let trimmed = cwd.trim().trim_end_matches(['\\', '/']);
    if trimmed.is_empty() {
        return None;
    }
    let last = trimmed.rsplit(['\\', '/']).next()?.trim();
    if last.is_empty() || last.ends_with(':') {
        return None;
    }
    Some(last.to_string())
}

/// Normalizes a known host terminal/IDE executable name to a user-friendly label.
pub fn canonical_host_app_name(exe_name: &str) -> Option<&'static str> {
    let stem = Path::new(exe_name)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(exe_name)
        .trim()
        .to_ascii_lowercase();
    match stem.as_str() {
        "windowsterminal.exe" => Some("Windows Terminal"),
        "code.exe" | "code - insiders.exe" | "code" | "code helper" => Some("VS Code"),
        "cursor.exe" | "cursor" => Some("Cursor"),
        "windsurf.exe" | "windsurf" => Some("Windsurf"),
        "wezterm-gui.exe" | "wezterm-gui" | "wezterm" => Some("WezTerm"),
        "alacritty.exe" | "alacritty" => Some("Alacritty"),
        "mintty.exe" => Some("Git Bash"),
        "tabby.exe" | "tabby" => Some("Tabby"),
        "hyper.exe" | "hyper" => Some("Hyper"),
        "iterm2" => Some("iTerm2"),
        "terminal" => Some("Terminal.app"),
        "ghostty" => Some("Ghostty"),
        "kitty" => Some("Kitty"),
        "warp" => Some("Warp"),
        "tmux" => Some("tmux"),
        _ => None,
    }
}

/// Strips a trailing `.exe` (case-insensitive) from a process executable name.
pub fn clean_process_name(name: &str) -> String {
    let trimmed = name.trim();
    if trimmed.len() > 4 && trimmed[trimmed.len() - 4..].eq_ignore_ascii_case(".exe") {
        trimmed[..trimmed.len() - 4].to_string()
    } else {
        trimmed.to_string()
    }
}

/// Selects the final `(client_title, client_title_is_explicit)` using the 4-tier fallback chain:
/// 1. Explicit console/terminal title (ConPTY / tmux)
/// 2. Explicit ancestor window title (excluding Windows Terminal main window)
/// 3. `host_app · short_cwd` or `short_cwd`
/// 4. Cleaned client process name (or `"local-client"`)
pub fn select_display_title(
    console_title: Option<&str>,
    window_title: Option<&str>,
    host_app: Option<&str>,
    cwd: Option<&str>,
    process_name: Option<&str>,
) -> (String, bool) {
    if let Some(raw) = console_title {
        let norm = normalize_terminal_title(raw);
        if is_meaningful_explicit_title(&norm) {
            return (norm, true);
        }
    }

    if let Some(raw) = window_title {
        let norm = normalize_terminal_title(raw);
        if is_meaningful_explicit_title(&norm) {
            return (norm, true);
        }
    }

    let short_dir = cwd.and_then(short_cwd_name);
    if let (Some(app), Some(dir)) = (host_app.filter(|s| !s.trim().is_empty()), short_dir.as_deref())
    {
        return (truncate_chars(&format!("{app} · {dir}"), MAX_TITLE_CHARS), false);
    }
    if let Some(dir) = short_dir {
        return (truncate_chars(&dir, MAX_TITLE_CHARS), false);
    }
    if let Some(proc_name) = process_name.map(clean_process_name).filter(|s| !s.is_empty()) {
        return (truncate_chars(&proc_name, MAX_TITLE_CHARS), false);
    }
    if let Some(app) = host_app.map(str::trim).filter(|s| !s.is_empty()) {
        return (truncate_chars(app, MAX_TITLE_CHARS), false);
    }

    ("local-client".to_string(), false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_terminal_title_strips_spinners_controls_and_truncates() {
        assert_eq!(
            normalize_terminal_title("◐ 请求中的终端标题"),
            "请求中的终端标题"
        );
        assert_eq!(
            normalize_terminal_title("◑   会中“发言语言”功能\r\n"),
            "会中“发言语言”功能"
        );
        assert_eq!(
            normalize_terminal_title("✳ 教师端后台 UI/UX"),
            "教师端后台 UI/UX"
        );
        assert_eq!(
            normalize_terminal_title("⠋⠙ Running tests\tnow"),
            "Running tests now"
        );

        let long = "a".repeat(150);
        let truncated = normalize_terminal_title(&long);
        assert_eq!(truncated.chars().count(), 120);
        assert!(truncated.ends_with('…'));
    }

    #[test]
    fn meaningful_title_filters_default_shells_and_keeps_real_titles() {
        assert!(!is_meaningful_explicit_title(""));
        assert!(!is_meaningful_explicit_title(
            r"C:\Windows\system32\cmd.exe"
        ));
        assert!(!is_meaningful_explicit_title(
            r"Administrator: C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe"
        ));
        assert!(!is_meaningful_explicit_title("管理员: 命令提示符"));
        assert!(!is_meaningful_explicit_title("Claude Code"));
        assert!(!is_meaningful_explicit_title("/bin/zsh"));

        assert!(is_meaningful_explicit_title("请求中的终端标题"));
        assert!(is_meaningful_explicit_title("npm run dev:client"));
        assert!(is_meaningful_explicit_title(
            "介绍项目的主要功能和用途 | tg-wxpusher-monitor"
        ));
    }

    #[test]
    fn select_display_title_follows_four_tier_fallback() {
        assert_eq!(
            select_display_title(
                Some("◑ 请求中的终端标题"),
                Some("Fallback Window"),
                Some("Windows Terminal"),
                Some(r"D:\Kai\Project\Rust\firefly"),
                Some("claude.exe"),
            ),
            ("请求中的终端标题".to_string(), true)
        );

        assert_eq!(
            select_display_title(
                Some(r"C:\Windows\system32\cmd.exe"),
                Some("MINGW64:/d/firefly"),
                Some("Git Bash"),
                Some(r"D:\Kai\Project\Rust\firefly"),
                Some("bash.exe"),
            ),
            ("MINGW64:/d/firefly".to_string(), true)
        );

        assert_eq!(
            select_display_title(
                Some(r"C:\Windows\system32\cmd.exe"),
                None,
                Some("VS Code"),
                Some(r"D:\Kai\Project\Rust\firefly"),
                Some("claude.exe"),
            ),
            ("VS Code · firefly".to_string(), false)
        );

        assert_eq!(
            select_display_title(None, None, None, None, Some("codex.exe")),
            ("codex".to_string(), false)
        );
    }

    #[test]
    fn explicit_header_resolver_builds_stable_key() {
        let src = resolve_from_explicit_header("  ◐  Docker Build Job  ").expect("resolved");
        assert_eq!(src.terminal_key, "header:Docker Build Job");
        assert_eq!(src.client_title, "Docker Build Job");
        assert!(src.client_title_is_explicit);
        assert_eq!(src.client_pid, None);
    }
}
```

- [ ] **Step 3: Run unit tests to verify Task 1 compiles and passes**

Run: `cargo test -p firefly-core client_source::tests -- --nocapture`
Expected: PASS (4 passed, 0 failed)

- [ ] **Step 4: Commit**

```bash
git add crates/firefly-core/src/lib.rs crates/firefly-core/src/client_source.rs
git commit -m "feat(core): add client_source types, title normalization, and fallback chain"
```

---

### Task 2: OS Loopback Attribution (`SystemClientSourceResolver`) & Windows Console Title Worker

**Files:**
- Modify: `crates/firefly-core/src/client_source.rs`
- Modify: `crates/firefly-cli/src/main.rs:70-95`
- Modify: `src-tauri/src/main.rs:1-7`

- [ ] **Step 1: Add `SystemClientSourceResolver`, TCP→PID lookup (Windows/Linux/macOS), `sysinfo` ancestry lookup, and Windows detached console title worker to `crates/firefly-core/src/client_source.rs`**

Append the platform resolver and worker entry point to `crates/firefly-core/src/client_source.rs` (above `#[cfg(test)]`):

```rust
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};

/// Hidden CLI flag used to run the detached Windows console-title helper subprocess.
pub const CONSOLE_TITLE_WORKER_ARG: &str = "--internal-console-title-worker";

const SOCKET_PID_CACHE_TTL: Duration = Duration::from_secs(30);
const SOCKET_PID_CACHE_CAP: usize = 256;
const MAX_ANCESTRY_DEPTH: usize = 8;

/// Call at the very beginning of `main()` in both `firefly-cli` and `firefly-desktop`.
///
/// When launched with `--internal-console-title-worker`, runs the lightweight detached
/// worker loop (no Tokio, no Tauri, no console attached) and returns `true` so the caller
/// exits immediately. Otherwise returns `false`.
pub fn maybe_run_console_title_worker() -> bool {
    if !std::env::args_os().any(|a| a == CONSOLE_TITLE_WORKER_ARG) {
        return false;
    }
    #[cfg(windows)]
    {
        win32::run_console_title_worker_loop();
    }
    true
}

#[derive(Debug, Clone, Copy)]
struct CachedPidEntry {
    pid: u32,
    cached_at: Instant,
}

/// Production local client-source resolver using OS TCP tables, local process ancestry,
/// and (on Windows) an isolated detached worker for per-tab ConPTY console titles.
pub struct SystemClientSourceResolver {
    socket_cache: Mutex<HashMap<(SocketAddr, SocketAddr), CachedPidEntry>>,
    #[cfg(windows)]
    title_worker: win32::WindowsConsoleTitleClient,
}

impl Default for SystemClientSourceResolver {
    fn default() -> Self {
        Self::new()
    }
}

impl SystemClientSourceResolver {
    pub fn new() -> Self {
        Self {
            socket_cache: Mutex::new(HashMap::new()),
            #[cfg(windows)]
            title_worker: win32::WindowsConsoleTitleClient::new(),
        }
    }

    fn lookup_pid(&self, peer_addr: SocketAddr, local_addr: SocketAddr) -> Option<u32> {
        let key = (peer_addr, local_addr);
        {
            let mut guard = self
                .socket_cache
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            if let Some(entry) = guard.get(&key) {
                if entry.cached_at.elapsed() <= SOCKET_PID_CACHE_TTL {
                    return Some(entry.pid);
                }
                guard.remove(&key);
            }
        }

        let pid = platform_lookup_tcp_pid(peer_addr, local_addr)?;

        {
            let mut guard = self
                .socket_cache
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            if guard.len() >= SOCKET_PID_CACHE_CAP {
                guard.retain(|_, v| v.cached_at.elapsed() <= SOCKET_PID_CACHE_TTL);
                if guard.len() >= SOCKET_PID_CACHE_CAP {
                    guard.clear();
                }
            }
            guard.insert(
                key,
                CachedPidEntry {
                    pid,
                    cached_at: Instant::now(),
                },
            );
        }

        Some(pid)
    }

    fn resolve_pid_metadata(&self, pid: u32) -> ClientSource {
        let mut sys = System::new();
        let mut chain_pids: Vec<u32> = Vec::with_capacity(MAX_ANCESTRY_DEPTH);
        let mut current = Some(Pid::from_u32(pid));
        let mut process_name: Option<String> = None;
        let mut start_time: u64 = 0;
        let mut cwd: Option<String> = None;
        let mut host_app: Option<String> = None;

        for depth in 0..MAX_ANCESTRY_DEPTH {
            let Some(cur_pid) = current else {
                break;
            };
            let refresh = if depth == 0 {
                ProcessRefreshKind::nothing().with_cwd(UpdateKind::Always)
            } else {
                ProcessRefreshKind::nothing()
            };
            sys.refresh_processes_specifics(ProcessesToUpdate::Some(&[cur_pid]), false, refresh);
            let Some(proc_info) = sys.process(cur_pid) else {
                break;
            };

            let name_str = proc_info.name().to_string_lossy().to_string();
            chain_pids.push(cur_pid.as_u32());

            if depth == 0 {
                process_name = Some(name_str.clone());
                start_time = proc_info.start_time();
                cwd = proc_info.cwd().map(|p| p.to_string_lossy().to_string());
            }

            if host_app.is_none()
                && let Some(canonical) = canonical_host_app_name(&name_str)
            {
                host_app = Some(canonical.to_string());
            }

            current = proc_info.parent().filter(|p| *p != cur_pid);
        }

        let effective_app = host_app
            .clone()
            .or_else(|| process_name.as_deref().map(clean_process_name).filter(|s| !s.is_empty()));

        #[cfg(windows)]
        let (console_title, window_title) = {
            let ct = self.title_worker.query_title(pid);
            let wt = if ct
                .as_deref()
                .map(normalize_terminal_title)
                .is_some_and(|t| is_meaningful_explicit_title(&t))
            {
                None
            } else {
                win32::lookup_ancestor_window_title(&chain_pids, &sys)
            };
            (ct, wt)
        };

        #[cfg(not(windows))]
        let (console_title, window_title): (Option<String>, Option<String>) = (None, None);

        let (client_title, client_title_is_explicit) = select_display_title(
            console_title.as_deref(),
            window_title.as_deref(),
            effective_app.as_deref(),
            cwd.as_deref(),
            process_name.as_deref(),
        );

        let terminal_key = format!("pid:{pid}:{start_time}");

        ClientSource {
            terminal_key,
            client_title,
            client_title_is_explicit,
            client_app: effective_app,
            client_cwd: cwd,
            client_pid: Some(pid),
        }
    }
}

impl ClientSourceResolver for SystemClientSourceResolver {
    fn resolve(
        &self,
        peer_addr: Option<SocketAddr>,
        local_addr: Option<SocketAddr>,
        explicit_header: Option<&str>,
    ) -> Option<ClientSource> {
        if let Some(raw) = explicit_header
            && let Some(src) = resolve_from_explicit_header(raw)
        {
            return Some(src);
        }

        let peer = peer_addr?;
        let local = local_addr?;
        if !peer.ip().is_loopback() {
            return None;
        }

        let pid = self.lookup_pid(peer, local)?;
        Some(self.resolve_pid_metadata(pid))
    }
}

#[cfg(windows)]
fn platform_lookup_tcp_pid(peer_addr: SocketAddr, local_addr: SocketAddr) -> Option<u32> {
    win32::lookup_tcp_pid(peer_addr, local_addr)
}

#[cfg(target_os = "linux")]
fn platform_lookup_tcp_pid(peer_addr: SocketAddr, local_addr: SocketAddr) -> Option<u32> {
    linux::lookup_tcp_pid(peer_addr, local_addr)
}

#[cfg(target_os = "macos")]
fn platform_lookup_tcp_pid(peer_addr: SocketAddr, local_addr: SocketAddr) -> Option<u32> {
    macos::lookup_tcp_pid(peer_addr, local_addr)
}

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
fn platform_lookup_tcp_pid(_peer_addr: SocketAddr, _local_addr: SocketAddr) -> Option<u32> {
    None
}
```

- [ ] **Step 2: Add the Windows (`win32`), Linux (`linux`), and macOS (`macos`) submodules inside `crates/firefly-core/src/client_source.rs`**

Add the following platform modules right after `platform_lookup_tcp_pid` (before `#[cfg(test)]`):

```rust
#[cfg(windows)]
mod win32 {
    use std::ffi::c_void;
    use std::io::{BufRead, BufReader, Write};
    use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
    use std::os::windows::process::CommandExt;
    use std::process::{Child, ChildStdin, Command, Stdio};
    use std::sync::{Mutex, mpsc};
    use std::time::{Duration, Instant};

    use serde::{Deserialize, Serialize};
    use sysinfo::{Pid, System};

    use super::CONSOLE_TITLE_WORKER_ARG;

    const AF_INET: u32 = 2;
    const AF_INET6: u32 = 23;
    const TCP_TABLE_OWNER_PID_CONNECTIONS: u32 = 4;
    const ERROR_INSUFFICIENT_BUFFER: u32 = 122;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    const DETACHED_PROCESS: u32 = 0x0000_0008;
    const WORKER_QUERY_TIMEOUT: Duration = Duration::from_millis(100);
    const WORKER_RESPAWN_COOLDOWN: Duration = Duration::from_secs(2);

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct MibTcpRowOwnerPid {
        dw_state: u32,
        dw_local_addr: u32,
        dw_local_port: u32,
        dw_remote_addr: u32,
        dw_remote_port: u32,
        dw_owning_pid: u32,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct MibTcp6RowOwnerPid {
        uc_local_addr: [u8; 16],
        dw_local_scope_id: u32,
        dw_local_port: u32,
        uc_remote_addr: [u8; 16],
        dw_remote_scope_id: u32,
        dw_remote_port: u32,
        dw_state: u32,
        dw_owning_pid: u32,
    }

    type EnumWindowsProc = unsafe extern "system" fn(hwnd: *mut c_void, lparam: isize) -> i32;

    #[link(name = "iphlpapi")]
    unsafe extern "system" {
        fn GetExtendedTcpTable(
            p_tcp_table: *mut c_void,
            pdw_size: *mut u32,
            b_order: i32,
            ul_af: u32,
            table_class: u32,
            reserved: u32,
        ) -> u32;
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn FreeConsole() -> i32;
        fn AttachConsole(dw_process_id: u32) -> i32;
        fn GetConsoleTitleW(lp_console_title: *mut u16, n_size: u32) -> u32;
    }

    #[link(name = "user32")]
    unsafe extern "system" {
        fn EnumWindows(lp_enum_func: EnumWindowsProc, lparam: isize) -> i32;
        fn GetWindowThreadProcessId(hwnd: *mut c_void, lpdw_process_id: *mut u32) -> u32;
        fn GetWindowTextW(hwnd: *mut c_void, lp_string: *mut u16, n_max_count: i32) -> i32;
        fn IsWindowVisible(hwnd: *mut c_void) -> i32;
    }

    #[derive(Debug, Serialize, Deserialize)]
    struct WorkerResponse {
        ok: bool,
        title: Option<String>,
    }

    fn decode_win_port(raw: u32) -> u16 {
        u16::from_be((raw & 0xFFFF) as u16)
    }

    /// Maps `(client_peer_addr, proxy_local_addr)` to the owning Windows client PID.
    pub fn lookup_tcp_pid(peer_addr: SocketAddr, local_addr: SocketAddr) -> Option<u32> {
        match (peer_addr.ip(), local_addr.ip()) {
            (IpAddr::V4(peer_ip), IpAddr::V4(local_ip)) => {
                lookup_tcp_v4_pid(peer_ip, peer_addr.port(), local_ip, local_addr.port())
            }
            (IpAddr::V6(peer_ip), IpAddr::V6(local_ip)) => {
                lookup_tcp_v6_pid(peer_ip, peer_addr.port(), local_ip, local_addr.port())
            }
            _ => None,
        }
    }

    fn fetch_tcp_table_buffer(af: u32) -> Option<Vec<u8>> {
        let mut size: u32 = 0;
        let first = unsafe {
            GetExtendedTcpTable(
                std::ptr::null_mut(),
                &mut size,
                0,
                af,
                TCP_TABLE_OWNER_PID_CONNECTIONS,
                0,
            )
        };
        if first != ERROR_INSUFFICIENT_BUFFER || size == 0 {
            return None;
        }
        // Add slack in case connections were added between calls.
        let mut buf = vec![0u8; (size as usize).saturating_add(4096)];
        let mut actual_size = u32::try_from(buf.len()).ok()?;
        let second = unsafe {
            GetExtendedTcpTable(
                buf.as_mut_ptr().cast::<c_void>(),
                &mut actual_size,
                0,
                af,
                TCP_TABLE_OWNER_PID_CONNECTIONS,
                0,
            )
        };
        if second != 0 {
            return None;
        }
        Some(buf)
    }

    fn lookup_tcp_v4_pid(
        peer_ip: Ipv4Addr,
        peer_port: u16,
        local_ip: Ipv4Addr,
        local_port: u16,
    ) -> Option<u32> {
        let buf = fetch_tcp_table_buffer(AF_INET)?;
        if buf.len() < 4 {
            return None;
        }
        let count = u32::from_ne_bytes(buf[0..4].try_into().ok()?) as usize;
        let row_size = std::mem::size_of::<MibTcpRowOwnerPid>();
        let header_size = std::mem::size_of::<u32>();
        let peer_octets = peer_ip.octets();
        let local_octets = local_ip.octets();

        for i in 0..count {
            let offset = header_size.checked_add(i.checked_mul(row_size)?)?;
            if offset + row_size > buf.len() {
                break;
            }
            let row = unsafe {
                std::ptr::read_unaligned(buf.as_ptr().add(offset).cast::<MibTcpRowOwnerPid>())
            };
            let row_local_ip = row.dw_local_addr.to_ne_bytes();
            let row_remote_ip = row.dw_remote_addr.to_ne_bytes();
            let row_local_port = decode_win_port(row.dw_local_port);
            let row_remote_port = decode_win_port(row.dw_remote_port);

            if row_local_port == peer_port
                && row_remote_port == local_port
                && row_local_ip == peer_octets
                && (local_ip.is_unspecified() || row_remote_ip == local_octets)
            {
                return Some(row.dw_owning_pid);
            }
        }
        None
    }

    fn lookup_tcp_v6_pid(
        peer_ip: Ipv6Addr,
        peer_port: u16,
        local_ip: Ipv6Addr,
        local_port: u16,
    ) -> Option<u32> {
        let buf = fetch_tcp_table_buffer(AF_INET6)?;
        if buf.len() < 4 {
            return None;
        }
        let count = u32::from_ne_bytes(buf[0..4].try_into().ok()?) as usize;
        let row_size = std::mem::size_of::<MibTcp6RowOwnerPid>();
        let header_size = std::mem::size_of::<u32>();
        let peer_octets = peer_ip.octets();
        let local_octets = local_ip.octets();

        for i in 0..count {
            let offset = header_size.checked_add(i.checked_mul(row_size)?)?;
            if offset + row_size > buf.len() {
                break;
            }
            let row = unsafe {
                std::ptr::read_unaligned(buf.as_ptr().add(offset).cast::<MibTcp6RowOwnerPid>())
            };
            let row_local_port = decode_win_port(row.dw_local_port);
            let row_remote_port = decode_win_port(row.dw_remote_port);

            if row_local_port == peer_port
                && row_remote_port == local_port
                && row.uc_local_addr == peer_octets
                && (local_ip.is_unspecified() || row.uc_remote_addr == local_octets)
            {
                return Some(row.dw_owning_pid);
            }
        }
        None
    }

    /// Runs inside the detached `--internal-console-title-worker` subprocess.
    pub fn run_console_title_worker_loop() {
        unsafe {
            let _ = FreeConsole();
        }
        let stdin = std::io::stdin();
        let mut stdout = std::io::stdout();
        let mut line = String::new();
        let mut reader = BufReader::new(stdin.lock());

        loop {
            line.clear();
            match reader.read_line(&mut line) {
                Ok(0) | Err(_) => break,
                Ok(_) => {
                    let resp = match line.trim().parse::<u32>() {
                        Ok(pid) => match read_console_title_for_pid(pid) {
                            Some(title) => WorkerResponse {
                                ok: true,
                                title: Some(title),
                            },
                            None => WorkerResponse {
                                ok: false,
                                title: None,
                            },
                        },
                        Err(_) => WorkerResponse {
                            ok: false,
                            title: None,
                        },
                    };
                    if let Ok(json) = serde_json::to_string(&resp) {
                        if writeln!(stdout, "{json}").is_err() || stdout.flush().is_err() {
                            break;
                        }
                    }
                }
            }
        }
    }

    fn read_console_title_for_pid(pid: u32) -> Option<String> {
        unsafe {
            let _ = FreeConsole();
            if AttachConsole(pid) == 0 {
                return None;
            }
            let mut buf = [0u16; 512];
            let len = GetConsoleTitleW(buf.as_mut_ptr(), buf.len() as u32) as usize;
            let _ = FreeConsole();
            if len == 0 {
                return None;
            }
            let title = String::from_utf16_lossy(&buf[..len.min(buf.len())]);
            if title.trim().is_empty() {
                None
            } else {
                Some(title)
            }
        }
    }

    struct ActiveWorker {
        child: Child,
        stdin: ChildStdin,
        resp_rx: mpsc::Receiver<Option<String>>,
    }

    impl Drop for ActiveWorker {
        fn drop(&mut self) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }

    struct WorkerSlot {
        worker: Option<ActiveWorker>,
        last_spawn_failure: Option<Instant>,
    }

    pub struct WindowsConsoleTitleClient {
        slot: Mutex<WorkerSlot>,
    }

    impl WindowsConsoleTitleClient {
        pub fn new() -> Self {
            Self {
                slot: Mutex::new(WorkerSlot {
                    worker: None,
                    last_spawn_failure: None,
                }),
            }
        }

        pub fn query_title(&self, pid: u32) -> Option<String> {
            let mut guard = self
                .slot
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());

            if guard.worker.is_none() {
                if let Some(last_fail) = guard.last_spawn_failure
                    && last_fail.elapsed() < WORKER_RESPAWN_COOLDOWN
                {
                    return None;
                }
                match spawn_worker() {
                    Some(w) => {
                        guard.worker = Some(w);
                        guard.last_spawn_failure = None;
                    }
                    None => {
                        guard.last_spawn_failure = Some(Instant::now());
                        return None;
                    }
                }
            }

            let worker = guard.worker.as_mut()?;
            if writeln!(worker.stdin, "{pid}").is_err() || worker.stdin.flush().is_err() {
                guard.worker = None;
                guard.last_spawn_failure = Some(Instant::now());
                return None;
            }

            match worker.resp_rx.recv_timeout(WORKER_QUERY_TIMEOUT) {
                Ok(title) => title,
                Err(_) => {
                    guard.worker = None;
                    guard.last_spawn_failure = Some(Instant::now());
                    None
                }
            }
        }
    }

    fn spawn_worker() -> Option<ActiveWorker> {
        let exe = std::env::current_exe().ok()?;
        let mut child = Command::new(exe)
            .arg(CONSOLE_TITLE_WORKER_ARG)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW | DETACHED_PROCESS)
            .spawn()
            .ok()?;

        let stdin = child.stdin.take()?;
        let stdout = child.stdout.take()?;
        let (tx, rx) = mpsc::channel::<Option<String>>();

        std::thread::Builder::new()
            .name("firefly-console-title-reader".to_string())
            .spawn(move || {
                let mut reader = BufReader::new(stdout);
                let mut line = String::new();
                loop {
                    line.clear();
                    match reader.read_line(&mut line) {
                        Ok(0) | Err(_) => break,
                        Ok(_) => {
                            let parsed = serde_json::from_str::<WorkerResponse>(line.trim()).ok();
                            let title = parsed.and_then(|r| if r.ok { r.title } else { None });
                            if tx.send(title).is_err() {
                                break;
                            }
                        }
                    }
                }
            })
            .ok()?;

        Some(ActiveWorker {
            child,
            stdin,
            resp_rx: rx,
        })
    }

    struct EnumWindowSearch {
        target_pids: Vec<u32>,
        best_depth: usize,
        best_title: Option<String>,
    }

    unsafe extern "system" fn enum_window_callback(hwnd: *mut c_void, lparam: isize) -> i32 {
        unsafe {
            if IsWindowVisible(hwnd) == 0 {
                return 1;
            }
            let search = &mut *(lparam as *mut EnumWindowSearch);
            let mut win_pid: u32 = 0;
            GetWindowThreadProcessId(hwnd, &mut win_pid);
            let Some(depth) = search.target_pids.iter().position(|p| *p == win_pid) else {
                return 1;
            };
            if depth >= search.best_depth {
                return 1;
            }
            let mut buf = [0u16; 512];
            let len = GetWindowTextW(hwnd, buf.as_mut_ptr(), buf.len() as i32);
            if len > 0 {
                let title = String::from_utf16_lossy(&buf[..(len as usize).min(buf.len())]);
                if !title.trim().is_empty() {
                    search.best_depth = depth;
                    search.best_title = Some(title);
                }
            }
            1
        }
    }

    /// Queries visible top-level window titles along `chain_pids`, explicitly skipping
    /// `WindowsTerminal.exe` so background tabs are never mislabeled with the active tab title.
    pub fn lookup_ancestor_window_title(chain_pids: &[u32], sys: &System) -> Option<String> {
        let filtered: Vec<u32> = chain_pids
            .iter()
            .copied()
            .filter(|pid| {
                sys.process(Pid::from_u32(*pid))
                    .map(|p| {
                        !p.name()
                            .to_string_lossy()
                            .eq_ignore_ascii_case("windowsterminal.exe")
                    })
                    .unwrap_or(true)
            })
            .collect();
        if filtered.is_empty() {
            return None;
        }
        let mut search = EnumWindowSearch {
            target_pids: filtered,
            best_depth: usize::MAX,
            best_title: None,
        };
        unsafe {
            EnumWindows(enum_window_callback, (&mut search as *mut EnumWindowSearch) as isize);
        }
        search.best_title
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use std::fs;
    use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

    pub fn lookup_tcp_pid(peer_addr: SocketAddr, local_addr: SocketAddr) -> Option<u32> {
        let inode = match (peer_addr.ip(), local_addr.ip()) {
            (IpAddr::V4(peer_ip), IpAddr::V4(local_ip)) => {
                find_v4_inode(peer_ip, peer_addr.port(), local_ip, local_addr.port())?
            }
            (IpAddr::V6(peer_ip), IpAddr::V6(local_ip)) => {
                find_v6_inode(peer_ip, peer_addr.port(), local_ip, local_addr.port())?
            }
            _ => return None,
        };
        find_pid_by_socket_inode(inode)
    }

    fn find_v4_inode(
        peer_ip: Ipv4Addr,
        peer_port: u16,
        local_ip: Ipv4Addr,
        local_port: u16,
    ) -> Option<u64> {
        let content = fs::read_to_string("/proc/net/tcp").ok()?;
        let peer_hex = format!("{:08X}:{:04X}", u32::from_le_bytes(peer_ip.octets()), peer_port);
        let local_hex = format!("{:08X}:{:04X}", u32::from_le_bytes(local_ip.octets()), local_port);
        for line in content.lines().skip(1) {
            let cols: Vec<&str> = line.split_whitespace().collect();
            if cols.len() < 10 {
                continue;
            }
            if cols[1].eq_ignore_ascii_case(&peer_hex)
                && (local_ip.is_unspecified() || cols[2].eq_ignore_ascii_case(&local_hex))
            {
                return cols[9].parse::<u64>().ok();
            }
        }
        None
    }

    fn find_v6_inode(
        peer_ip: Ipv6Addr,
        peer_port: u16,
        local_ip: Ipv6Addr,
        local_port: u16,
    ) -> Option<u64> {
        let content = fs::read_to_string("/proc/net/tcp6").ok()?;
        let peer_hex = format!("{}:{:04X}", encode_proc_ipv6(peer_ip), peer_port);
        let local_hex = format!("{}:{:04X}", encode_proc_ipv6(local_ip), local_port);
        for line in content.lines().skip(1) {
            let cols: Vec<&str> = line.split_whitespace().collect();
            if cols.len() < 10 {
                continue;
            }
            if cols[1].eq_ignore_ascii_case(&peer_hex)
                && (local_ip.is_unspecified() || cols[2].eq_ignore_ascii_case(&local_hex))
            {
                return cols[9].parse::<u64>().ok();
            }
        }
        None
    }

    fn encode_proc_ipv6(ip: Ipv6Addr) -> String {
        let b = ip.octets();
        let mut out = String::with_capacity(32);
        for chunk in b.chunks_exact(4) {
            let word = u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
            out.push_str(&format!("{word:08X}"));
        }
        out
    }

    fn find_pid_by_socket_inode(inode: u64) -> Option<u32> {
        let needle = format!("socket:[{inode}]");
        let entries = fs::read_dir("/proc").ok()?;
        for entry in entries.flatten() {
            let Ok(pid) = entry.file_name().to_string_lossy().parse::<u32>() else {
                continue;
            };
            let fd_dir = entry.path().join("fd");
            let Ok(fds) = fs::read_dir(fd_dir) else {
                continue;
            };
            for fd in fds.flatten() {
                if let Ok(target) = fs::read_link(fd.path())
                    && target.to_string_lossy() == needle
                {
                    return Some(pid);
                }
            }
        }
        None
    }
}

#[cfg(target_os = "macos")]
mod macos {
    use std::net::SocketAddr;
    use std::process::Command;

    /// Lightweight fallback on macOS using built-in `lsof` scoped to the exact TCP loopback port.
    pub fn lookup_tcp_pid(peer_addr: SocketAddr, _local_addr: SocketAddr) -> Option<u32> {
        let output = Command::new("lsof")
            .args(["-nP", "-F", "p", "-iTCP", &format!(":{}", peer_addr.port())])
            .output()
            .ok()?;
        if !output.status.success() {
            return None;
        }
        let text = String::from_utf8_lossy(&output.stdout);
        for line in text.lines() {
            if let Some(pid_str) = line.strip_prefix('p')
                && let Ok(pid) = pid_str.trim().parse::<u32>()
                && pid != std::process::id()
            {
                return Some(pid);
            }
        }
        None
    }
}
```

- [ ] **Step 3: Hook `maybe_run_console_title_worker()` into both binary entry points**

Edit `src-tauri/src/main.rs`:

```rust
// Prevents additional console window on Windows in release, DO NOT REMOVE!!
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    if firefly_core::client_source::maybe_run_console_title_worker() {
        return;
    }
    firefly_desktop_lib::run();
}
```

Edit `crates/firefly-cli/src/main.rs` at the very start of `fn main() -> ExitCode` (before `Cli::parse()`):

```rust
fn main() -> ExitCode {
    if firefly_core::client_source::maybe_run_console_title_worker() {
        return ExitCode::SUCCESS;
    }
    ...
```

- [ ] **Step 4: Add a real loopback TCP→PID test in `crates/firefly-core/src/client_source.rs`**

Add inside `#[cfg(test)] mod tests`:

```rust
    #[test]
    fn system_resolver_resolves_current_process_for_live_loopback_socket() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        let server_addr = listener.local_addr().expect("local addr");
        let client_stream = std::net::TcpStream::connect(server_addr).expect("connect");
        let (_accepted, peer_addr) = listener.accept().expect("accept");

        let resolver = SystemClientSourceResolver::new();
        let source = resolver
            .resolve(Some(peer_addr), Some(server_addr), None)
            .expect("should resolve current test process");

        assert_eq!(source.client_pid, Some(std::process::id()));
        assert!(source.terminal_key.starts_with(&format!("pid:{}:", std::process::id())));
        assert!(!source.client_title.is_empty());
        drop(client_stream);
    }
```

- [ ] **Step 5: Run tests to verify OS loopback resolution passes**

Run: `cargo test -p firefly-core client_source::tests -- --nocapture`
Expected: PASS (5 passed, 0 failed)

- [ ] **Step 6: Commit**

```bash
git add crates/firefly-core/src/client_source.rs crates/firefly-cli/src/main.rs src-tauri/src/main.rs
git commit -m "feat(core): add OS loopback TCP-to-PID attribution and Windows console title worker"
```

---

### Task 3: SQLite Schema Migration, Terminal Columns, and Extended Log Queries

**Files:**
- Modify: `crates/firefly-core/src/db.rs`
- Modify: `crates/firefly-core/tests/storage_test.rs`

- [ ] **Step 1: Write failing tests in `crates/firefly-core/tests/storage_test.rs` for schema migration, client columns, filtering, and duration sorting**

Append these tests to `crates/firefly-core/tests/storage_test.rs`:

```rust
#[test]
fn migrates_legacy_request_logs_table_and_queries_terminal_filters_and_duration_sort() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let db_path = tmp.path().join("legacy.db");

    // 1. Create a legacy `request_logs` table without the new terminal attribution columns.
    {
        let conn = rusqlite::Connection::open(&db_path).expect("open raw sqlite");
        conn.execute_batch(
            "CREATE TABLE request_logs (
                id TEXT PRIMARY KEY,
                created_at TEXT NOT NULL,
                site_id TEXT NOT NULL,
                protocol TEXT NOT NULL,
                method TEXT NOT NULL,
                path TEXT NOT NULL,
                status INTEGER,
                response_status TEXT,
                duration_ms INTEGER NOT NULL,
                attempts INTEGER NOT NULL DEFAULT 1,
                retries INTEGER NOT NULL DEFAULT 0,
                rate_limit_kind TEXT,
                session_id TEXT,
                session_title TEXT,
                error_code TEXT,
                error_type TEXT,
                diagnostics_json TEXT,
                replay_payload_json TEXT
            );
            INSERT INTO request_logs (id, created_at, site_id, protocol, method, path, status, duration_ms)
            VALUES ('legacy-1', '2026-12-17T01:00:00.000Z', 's1', 'anthropic', 'POST', '/v1/messages', 200, 500);",
        )
        .expect("seed legacy schema");
    }

    // 2. Open with Database::open — should idempotently add new columns and preserve old rows.
    let db = Database::open(&db_path).expect("open migrated db");
    let mut r_fast = RequestLogRow::stub("req-fast", "s1", 200);
    r_fast.created_at = "2026-12-17T02:00:00.000Z".to_string();
    r_fast.duration_ms = 1_200;
    r_fast.terminal_key = Some("pid:100:1700000000".to_string());
    r_fast.client_title = Some("Fix Auth Bug".to_string());
    r_fast.client_title_is_explicit = true;
    r_fast.client_app = Some("Windows Terminal".to_string());
    r_fast.client_cwd = Some(r"D:\work\auth-svc".to_string());
    r_fast.client_pid = Some(100);

    let mut r_slow = RequestLogRow::stub("req-slow", "s1", 200);
    r_slow.created_at = "2026-12-17T02:01:00.000Z".to_string();
    r_slow.duration_ms = 95_000;
    r_slow.terminal_key = Some("pid:200:1700000001".to_string());
    r_slow.client_title = Some("Refactor Proxy".to_string());
    r_slow.client_title_is_explicit = true;
    r_slow.client_app = Some("VS Code".to_string());
    r_slow.client_cwd = Some(r"D:\work\firefly".to_string());
    r_slow.client_pid = Some(200);

    db.insert_request_log(&r_fast).expect("insert fast");
    db.insert_request_log(&r_slow).expect("insert slow");

    // 3. Sort by duration_desc returns slowest first.
    let by_dur = db
        .query_logs(&LogQueryFilter {
            sort: LogSortOrder::DurationDesc,
            ..Default::default()
        })
        .expect("query duration desc");
    let ids: Vec<&str> = by_dur.iter().map(|r| r.id.as_str()).collect();
    assert_eq!(ids, vec!["req-slow", "req-fast", "legacy-1"]);
    assert_eq!(by_dur[0].client_title.as_deref(), Some("Refactor Proxy"));
    assert_eq!(by_dur[0].client_pid, Some(200));
    assert!(by_dur[0].client_title_is_explicit);
    assert_eq!(by_dur[2].terminal_key, None);

    // 4. Filter by exact terminal_key.
    let by_key = db
        .query_logs(&LogQueryFilter {
            terminal_key: Some("pid:100:1700000000".to_string()),
            ..Default::default()
        })
        .expect("query terminal_key");
    assert_eq!(by_key.len(), 1);
    assert_eq!(by_key[0].id, "req-fast");

    // 5. Fuzzy filter by client title / app / cwd.
    let by_client = db
        .query_logs(&LogQueryFilter {
            client_query: Some("firefly".to_string()),
            ..Default::default()
        })
        .expect("query client fuzzy");
    assert_eq!(by_client.len(), 1);
    assert_eq!(by_client[0].id, "req-slow");

    // 6. Query terminal logs within window ignores legacy row without terminal_key.
    let term_rows = db
        .query_terminal_logs_since("2026-12-17T00:00:00.000Z")
        .expect("query terminal logs");
    assert_eq!(term_rows.len(), 2);
}
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p firefly-core --test storage_test migrates_legacy_request_logs_table`
Expected: FAIL (missing fields `terminal_key`, `LogSortOrder`, `query_terminal_logs_since`)

- [ ] **Step 3: Implement schema migration, extended fields, filters, sorting, and terminal queries in `crates/firefly-core/src/db.rs`**

Apply the following updates to `crates/firefly-core/src/db.rs`:

1. Add the 6 columns to `SCHEMA_SQL` inside `CREATE TABLE IF NOT EXISTS request_logs (...)`:
```sql
    terminal_key TEXT,
    client_title TEXT,
    client_title_is_explicit INTEGER NOT NULL DEFAULT 0,
    client_app TEXT,
    client_cwd TEXT,
    client_pid INTEGER
```

2. Add an idempotent migration helper `migrate_request_logs_columns(conn: &Connection) -> Result<()>` called right after `conn.execute_batch(SCHEMA_SQL)?` in `Database::open` (and `open_in_memory` if present):
```rust
fn migrate_request_logs_columns(conn: &Connection) -> Result<()> {
    let mut stmt = conn
        .prepare("PRAGMA table_info(request_logs);")
        .context("failed to inspect request_logs columns")?;
    let existing: std::collections::HashSet<String> = stmt
        .query_map([], |row| row.get::<_, String>(1))?
        .collect::<rusqlite::Result<_>>()?;

    let additions = [
        ("terminal_key", "ALTER TABLE request_logs ADD COLUMN terminal_key TEXT;"),
        ("client_title", "ALTER TABLE request_logs ADD COLUMN client_title TEXT;"),
        (
            "client_title_is_explicit",
            "ALTER TABLE request_logs ADD COLUMN client_title_is_explicit INTEGER NOT NULL DEFAULT 0;",
        ),
        ("client_app", "ALTER TABLE request_logs ADD COLUMN client_app TEXT;"),
        ("client_cwd", "ALTER TABLE request_logs ADD COLUMN client_cwd TEXT;"),
        ("client_pid", "ALTER TABLE request_logs ADD COLUMN client_pid INTEGER;"),
    ];

    for (col, ddl) in additions {
        if !existing.contains(col) {
            conn.execute_batch(ddl)
                .with_context(|| format!("failed to add column {col} to request_logs"))?;
        }
    }

    conn.execute_batch(
        "CREATE INDEX IF NOT EXISTS idx_request_logs_terminal_created
            ON request_logs(terminal_key, created_at DESC);
         CREATE INDEX IF NOT EXISTS idx_request_logs_duration
            ON request_logs(duration_ms DESC, created_at DESC);",
    )
    .context("failed to create terminal/duration indexes on request_logs")?;

    Ok(())
}
```

3. Extend `RequestLogRow` (with `#[serde(default)]` on each new field), `RequestLogRow::stub`, `LogSortOrder`, and `LogQueryFilter`:
```rust
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LogSortOrder {
    #[default]
    CreatedDesc,
    DurationDesc,
}
```
Add to `RequestLogRow`:
```rust
    #[serde(default)]
    pub terminal_key: Option<String>,
    #[serde(default)]
    pub client_title: Option<String>,
    #[serde(default)]
    pub client_title_is_explicit: bool,
    #[serde(default)]
    pub client_app: Option<String>,
    #[serde(default)]
    pub client_cwd: Option<String>,
    #[serde(default)]
    pub client_pid: Option<u32>,
```
Add to `LogQueryFilter`:
```rust
    pub terminal_key: Option<String>,
    pub client_query: Option<String>,
    #[serde(default)]
    pub sort: LogSortOrder,
```

4. Update `insert_request_log`, `insert_request_trace_batch`, `query_logs`, `get_request_trace`, and `map_request_log_row` to include columns 18..23 (`terminal_key`, `client_title`, `client_title_is_explicit`, `client_app`, `client_cwd`, `client_pid`). In `query_logs`:
- If `filter.terminal_key` is `Some(k)` → `r.terminal_key = ?`
- If `filter.client_query` is `Some(q)` → escape `%`, `_`, `\` in `q`, bind `format!("%{escaped}%")` 3 times for:
  `(LOWER(COALESCE(r.client_title, '')) LIKE LOWER(?) ESCAPE '\' OR LOWER(COALESCE(r.client_app, '')) LIKE LOWER(?) ESCAPE '\' OR LOWER(COALESCE(r.client_cwd, '')) LIKE LOWER(?) ESCAPE '\')`
- Ordering:
  - `LogSortOrder::CreatedDesc` → `ORDER BY r.created_at DESC, r.rowid DESC`
  - `LogSortOrder::DurationDesc` → `ORDER BY r.duration_ms DESC, r.created_at DESC, r.rowid DESC`

5. Add two query helpers on `Database`:
```rust
    /// Loads completed request logs with a non-null `terminal_key` since `since_utc` (ordered ascending).
    pub fn query_terminal_logs_since(&self, since_utc: &str) -> Result<Vec<RequestLogRow>> {
        let conn = self.lock_conn()?;
        let normalized = normalize_utc_timestamp(since_utc);
        let mut stmt = conn
            .prepare(
                "SELECT
                    id, created_at, site_id, protocol, method, path,
                    status, response_status, duration_ms, attempts, retries,
                    rate_limit_kind, session_id, session_title,
                    error_code, error_type, diagnostics_json, replay_payload_json,
                    terminal_key, client_title, client_title_is_explicit,
                    client_app, client_cwd, client_pid
                FROM request_logs
                WHERE terminal_key IS NOT NULL AND created_at >= ?1
                ORDER BY created_at ASC, rowid ASC",
            )
            .context("failed to prepare query_terminal_logs_since")?;
        let rows = stmt.query_map(params![normalized], map_request_log_row)?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    /// Loads up to `limit` most recent logs for a specific `terminal_key` (returned oldest-first)
    /// to seed the live task cursor after a daemon restart.
    pub fn query_recent_logs_for_terminal(
        &self,
        terminal_key: &str,
        limit: usize,
    ) -> Result<Vec<RequestLogRow>> {
        let conn = self.lock_conn()?;
        let mut stmt = conn
            .prepare(
                "SELECT
                    id, created_at, site_id, protocol, method, path,
                    status, response_status, duration_ms, attempts, retries,
                    rate_limit_kind, session_id, session_title,
                    error_code, error_type, diagnostics_json, replay_payload_json,
                    terminal_key, client_title, client_title_is_explicit,
                    client_app, client_cwd, client_pid
                FROM request_logs
                WHERE terminal_key = ?1
                ORDER BY created_at DESC, rowid DESC
                LIMIT ?2",
            )
            .context("failed to prepare query_recent_logs_for_terminal")?;
        let rows = stmt.query_map(
            params![terminal_key, i64::try_from(limit).unwrap_or(10)],
            map_request_log_row,
        )?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        out.reverse();
        Ok(out)
    }
```

- [ ] **Step 4: Run storage tests to verify migration and queries pass**

Run: `cargo test -p firefly-core --test storage_test -- --nocapture`
Expected: PASS (all storage tests green)

- [ ] **Step 5: Commit**

```bash
git add crates/firefly-core/src/db.rs crates/firefly-core/tests/storage_test.rs
git commit -m "feat(core): add terminal attribution columns, migration, and duration sorting to db"
```

---

### Task 4: Continuous Terminal Task Segmentation & Aggregation (`terminal_tasks.rs`)

**Files:**
- Create: `crates/firefly-core/src/terminal_tasks.rs`
- Modify: `crates/firefly-core/src/lib.rs:1-15`

- [ ] **Step 1: Export `terminal_tasks` in `crates/firefly-core/src/lib.rs`**

Add `pub mod terminal_tasks;` alongside the existing module declarations in `crates/firefly-core/src/lib.rs`.

- [ ] **Step 2: Create `crates/firefly-core/src/terminal_tasks.rs` with pure segmentation, cursor helpers, and unit tests**

```rust
//! Pure continuous-task segmentation and aggregation for terminal attribution.
//!
//! Combines completed SQLite `request_logs` and active `LiveRequest` snapshots into
//! ordered [`TerminalTaskSummary`] rows. Consecutive requests from the same `terminal_key`
//! belong to the same task unless separated by an idle gap > `idle_gap_ms` (default 5 min)
//! or by a switch between two distinct explicit terminal titles.

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};

use chrono::{DateTime, SecondsFormat, TimeZone, Utc};
use serde::{Deserialize, Serialize};

use crate::db::RequestLogRow;
use crate::live::LiveRequest;

/// Default idle gap (5 minutes) separating two distinct continuous tasks in the same terminal.
pub const DEFAULT_IDLE_GAP_MS: i64 = 5 * 60 * 1000;

/// Sort mode for [`aggregate_terminal_tasks`]. Active tasks are always placed before idle tasks.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TerminalTaskSort {
    #[default]
    SpanDesc,
    ModelDesc,
    Recent,
}

impl TerminalTaskSort {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::SpanDesc => "span_desc",
            Self::ModelDesc => "model_desc",
            Self::Recent => "recent",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "span_desc" | "span" => Some(Self::SpanDesc),
            "model_desc" | "model" => Some(Self::ModelDesc),
            "recent" | "last_active_desc" => Some(Self::Recent),
            _ => None,
        }
    }
}

/// Normalized request sample fed into [`aggregate_terminal_tasks`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskRequestSample {
    pub request_id: String,
    pub terminal_key: String,
    pub client_title: String,
    pub client_title_is_explicit: bool,
    pub client_app: Option<String>,
    pub client_cwd: Option<String>,
    pub client_pid: Option<u32>,
    pub started_at_ms: i64,
    pub ended_at_ms: i64,
    pub duration_ms: i64,
    pub retries: u32,
    pub is_error: bool,
    pub is_active: bool,
    pub is_retrying: bool,
}

/// Aggregated summary of one continuous terminal task (one or more consecutive requests).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalTaskSummary {
    pub task_id: String,
    pub terminal_key: String,
    pub client_title: String,
    pub client_app: Option<String>,
    pub client_cwd: Option<String>,
    pub client_pid: Option<u32>,
    pub is_active: bool,
    pub is_retrying: bool,
    pub started_at: String,
    pub last_active_at: String,
    pub span_duration_ms: i64,
    pub model_duration_ms: i64,
    pub max_request_duration_ms: i64,
    pub request_count: u32,
    pub retry_count: u32,
    pub error_count: u32,
    pub active_request_ids: Vec<String>,
}

/// Lightweight cursor for live `task_started_at` tracking per `terminal_key`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TerminalTaskCursor {
    pub task_started_at: String,
    pub task_started_at_ms: i64,
    pub last_ended_at_ms: i64,
    pub title: String,
    pub title_is_explicit: bool,
}

/// Parses an RFC 3339 timestamp string into UTC epoch milliseconds.
pub fn parse_rfc3339_ms(ts: &str) -> Option<i64> {
    DateTime::parse_from_rfc3339(ts)
        .ok()
        .map(|dt| dt.timestamp_millis())
}

/// Formats UTC epoch milliseconds as fixed-width RFC 3339 millisecond UTC string.
pub fn format_utc_ms(ms: i64) -> String {
    Utc.timestamp_millis_opt(ms)
        .single()
        .unwrap_or_else(Utc::now)
        .to_rfc3339_opts(SecondsFormat::Millis, true)
}

/// Returns `true` if a new request starting at `next_start_ms` with `(next_title, next_explicit)`
/// starts a fresh task segment relative to `prev_end_ms` and `(prev_title, prev_explicit)`.
pub fn should_split_task(
    prev_end_ms: i64,
    prev_title: &str,
    prev_explicit: bool,
    next_start_ms: i64,
    next_title: &str,
    next_explicit: bool,
    idle_gap_ms: i64,
) -> bool {
    if next_start_ms.saturating_sub(prev_end_ms) > idle_gap_ms {
        return true;
    }
    prev_explicit && next_explicit && !prev_title.eq_ignore_ascii_case(next_title)
}

/// Computes the next [`TerminalTaskCursor`] given an optional prior cursor and a newly starting request.
pub fn advance_task_cursor(
    prior: Option<&TerminalTaskCursor>,
    started_at: &str,
    started_at_ms: i64,
    title: &str,
    title_is_explicit: bool,
    idle_gap_ms: i64,
) -> TerminalTaskCursor {
    if let Some(prev) = prior
        && !should_split_task(
            prev.last_ended_at_ms,
            &prev.title,
            prev.title_is_explicit,
            started_at_ms,
            title,
            title_is_explicit,
            idle_gap_ms,
        )
    {
        let (merged_title, merged_explicit) = if !prev.title_is_explicit && title_is_explicit {
            (title.to_string(), true)
        } else {
            (prev.title.clone(), prev.title_is_explicit)
        };
        return TerminalTaskCursor {
            task_started_at: prev.task_started_at.clone(),
            task_started_at_ms: prev.task_started_at_ms,
            last_ended_at_ms: prev.last_ended_at_ms.max(started_at_ms),
            title: merged_title,
            title_is_explicit: merged_explicit,
        };
    }

    TerminalTaskCursor {
        task_started_at: started_at.to_string(),
        task_started_at_ms: started_at_ms,
        last_ended_at_ms: started_at_ms,
        title: title.to_string(),
        title_is_explicit,
    }
}

/// Rebuilds the latest [`TerminalTaskCursor`] from chronological (oldest-first) completed logs
/// of a single `terminal_key`.
pub fn cursor_from_recent_logs(
    logs: &[RequestLogRow],
    idle_gap_ms: i64,
) -> Option<TerminalTaskCursor> {
    let mut cursor: Option<TerminalTaskCursor> = None;
    for row in logs {
        let Some(started_ms) = parse_rfc3339_ms(&row.created_at) else {
            continue;
        };
        let title = row
            .client_title
            .as_deref()
            .or(row.session_title.as_deref())
            .unwrap_or("local-client");
        let mut next = advance_task_cursor(
            cursor.as_ref(),
            &row.created_at,
            started_ms,
            title,
            row.client_title_is_explicit,
            idle_gap_ms,
        );
        let ended_ms = started_ms.saturating_add(row.duration_ms.max(0));
        next.last_ended_at_ms = next.last_ended_at_ms.max(ended_ms);
        cursor = Some(next);
    }
    cursor
}

/// Converts a completed [`RequestLogRow`] into a [`TaskRequestSample`], skipping rows without `terminal_key`.
pub fn sample_from_log_row(row: &RequestLogRow) -> Option<TaskRequestSample> {
    let terminal_key = row.terminal_key.as_ref()?.trim();
    if terminal_key.is_empty() {
        return None;
    }
    let started_at_ms = parse_rfc3339_ms(&row.created_at)?;
    let duration_ms = row.duration_ms.max(0);
    let ended_at_ms = started_at_ms.saturating_add(duration_ms);
    let title = row
        .client_title
        .as_deref()
        .or(row.session_title.as_deref())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("local-client")
        .to_string();
    let is_error = row.status.is_none_or(|s| s >= 400);

    Some(TaskRequestSample {
        request_id: row.id.clone(),
        terminal_key: terminal_key.to_string(),
        client_title: title,
        client_title_is_explicit: row.client_title_is_explicit,
        client_app: row.client_app.clone(),
        client_cwd: row.client_cwd.clone(),
        client_pid: row.client_pid,
        started_at_ms,
        ended_at_ms,
        duration_ms,
        retries: row.retries,
        is_error,
        is_active: false,
        is_retrying: false,
    })
}

/// Converts an active [`LiveRequest`] into a [`TaskRequestSample`], skipping requests without `terminal_key`.
pub fn sample_from_live_request(req: &LiveRequest, now_ms: i64) -> Option<TaskRequestSample> {
    let terminal_key = req.terminal_key.as_ref()?.trim();
    if terminal_key.is_empty() {
        return None;
    }
    let started_at_ms = parse_rfc3339_ms(&req.started_at)?;
    let elapsed_from_clock = now_ms.saturating_sub(started_at_ms).max(0);
    let duration_ms = elapsed_from_clock.max(i64::try_from(req.elapsed_ms).unwrap_or(0));
    let ended_at_ms = now_ms.max(started_at_ms);
    let title = req
        .client_title
        .as_deref()
        .or(req.session_title.as_deref())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("local-client")
        .to_string();

    Some(TaskRequestSample {
        request_id: req.request_id.clone(),
        terminal_key: terminal_key.to_string(),
        client_title: title,
        client_title_is_explicit: req.client_title_is_explicit,
        client_app: req.client_app.clone(),
        client_cwd: req.client_cwd.clone(),
        client_pid: req.client_pid,
        started_at_ms,
        ended_at_ms,
        duration_ms,
        retries: req.retries,
        is_error: false,
        is_active: true,
        is_retrying: req.phase == "retrying",
    })
}

/// Aggregates completed + active samples into ordered [`TerminalTaskSummary`] items.
pub fn aggregate_terminal_tasks(
    completed: &[TaskRequestSample],
    active: &[TaskRequestSample],
    now_ms: i64,
    idle_gap_ms: i64,
    sort: TerminalTaskSort,
    limit: usize,
) -> Vec<TerminalTaskSummary> {
    // Deduplicate by request_id, preferring completed rows over active rows during the brief persist race.
    let mut completed_ids: HashSet<&str> = HashSet::with_capacity(completed.len());
    let mut grouped: HashMap<&str, Vec<&TaskRequestSample>> = HashMap::new();

    for sample in completed {
        if completed_ids.insert(sample.request_id.as_str()) {
            grouped
                .entry(sample.terminal_key.as_str())
                .or_default()
                .push(sample);
        }
    }
    for sample in active {
        if !completed_ids.contains(sample.request_id.as_str()) {
            grouped
                .entry(sample.terminal_key.as_str())
                .or_default()
                .push(sample);
        }
    }

    let mut summaries: Vec<TerminalTaskSummary> = Vec::new();

    for (terminal_key, mut samples) in grouped {
        samples.sort_by(|a, b| {
            a.started_at_ms
                .cmp(&b.started_at_ms)
                .then_with(|| a.request_id.cmp(&b.request_id))
        });

        let mut current: Option<SegmentAcc> = None;
        for sample in samples {
            let split = match &current {
                None => true,
                Some(seg) => should_split_task(
                    seg.last_ended_at_ms,
                    &seg.title,
                    seg.title_is_explicit,
                    sample.started_at_ms,
                    &sample.client_title,
                    sample.client_title_is_explicit,
                    idle_gap_ms,
                ),
            };

            if split {
                if let Some(prev) = current.take() {
                    summaries.push(prev.into_summary(terminal_key, now_ms));
                }
                current = Some(SegmentAcc::start(sample, now_ms));
            } else if let Some(seg) = current.as_mut() {
                seg.push(sample, now_ms);
            }
        }

        if let Some(last) = current {
            summaries.push(last.into_summary(terminal_key, now_ms));
        }
    }

    summaries.sort_by(|a, b| compare_summaries(a, b, sort));
    if summaries.len() > limit {
        summaries.truncate(limit);
    }
    summaries
}

struct SegmentAcc {
    first_request_id: String,
    title: String,
    title_is_explicit: bool,
    client_app: Option<String>,
    client_cwd: Option<String>,
    client_pid: Option<u32>,
    started_at_ms: i64,
    last_ended_at_ms: i64,
    last_active_at_ms: i64,
    model_duration_ms: i64,
    max_request_duration_ms: i64,
    request_count: u32,
    retry_count: u32,
    error_count: u32,
    is_active: bool,
    is_retrying: bool,
    active_request_ids: Vec<String>,
}

impl SegmentAcc {
    fn start(s: &TaskRequestSample, now_ms: i64) -> Self {
        let active_ts = if s.is_active {
            now_ms.max(s.started_at_ms)
        } else {
            s.ended_at_ms
        };
        let mut active_request_ids = Vec::new();
        if s.is_active {
            active_request_ids.push(s.request_id.clone());
        }
        Self {
            first_request_id: s.request_id.clone(),
            title: s.client_title.clone(),
            title_is_explicit: s.client_title_is_explicit,
            client_app: s.client_app.clone(),
            client_cwd: s.client_cwd.clone(),
            client_pid: s.client_pid,
            started_at_ms: s.started_at_ms,
            last_ended_at_ms: s.ended_at_ms,
            last_active_at_ms: active_ts,
            model_duration_ms: s.duration_ms.max(0),
            max_request_duration_ms: s.duration_ms.max(0),
            request_count: 1,
            retry_count: s.retries,
            error_count: u32::from(s.is_error),
            is_active: s.is_active,
            is_retrying: s.is_retrying,
            active_request_ids,
        }
    }

    fn push(&mut self, s: &TaskRequestSample, now_ms: i64) {
        if !self.title_is_explicit && s.client_title_is_explicit {
            self.title = s.client_title.clone();
            self.title_is_explicit = true;
        }
        if self.client_app.is_none() {
            self.client_app = s.client_app.clone();
        }
        if self.client_cwd.is_none() {
            self.client_cwd = s.client_cwd.clone();
        }
        if self.client_pid.is_none() {
            self.client_pid = s.client_pid;
        }

        let active_ts = if s.is_active {
            now_ms.max(s.started_at_ms)
        } else {
            s.ended_at_ms
        };
        self.last_ended_at_ms = self.last_ended_at_ms.max(s.ended_at_ms);
        self.last_active_at_ms = self.last_active_at_ms.max(active_ts);
        self.model_duration_ms = self.model_duration_ms.saturating_add(s.duration_ms.max(0));
        self.max_request_duration_ms = self.max_request_duration_ms.max(s.duration_ms.max(0));
        self.request_count = self.request_count.saturating_add(1);
        self.retry_count = self.retry_count.saturating_add(s.retries);
        self.error_count = self.error_count.saturating_add(u32::from(s.is_error));
        if s.is_active {
            self.is_active = true;
            self.active_request_ids.push(s.request_id.clone());
        }
        if s.is_retrying {
            self.is_retrying = true;
        }
    }

    fn into_summary(self, terminal_key: &str, now_ms: i64) -> TerminalTaskSummary {
        let effective_end = if self.is_active {
            now_ms.max(self.last_ended_at_ms)
        } else {
            self.last_ended_at_ms
        };
        let span_duration_ms = effective_end.saturating_sub(self.started_at_ms).max(0);
        TerminalTaskSummary {
            task_id: format!("{terminal_key}@{}", self.first_request_id),
            terminal_key: terminal_key.to_string(),
            client_title: self.title,
            client_app: self.client_app,
            client_cwd: self.client_cwd,
            client_pid: self.client_pid,
            is_active: self.is_active,
            is_retrying: self.is_retrying,
            started_at: format_utc_ms(self.started_at_ms),
            last_active_at: format_utc_ms(self.last_active_at_ms),
            span_duration_ms,
            model_duration_ms: self.model_duration_ms,
            max_request_duration_ms: self.max_request_duration_ms,
            request_count: self.request_count,
            retry_count: self.retry_count,
            error_count: self.error_count,
            active_request_ids: self.active_request_ids,
        }
    }
}

fn compare_summaries(
    a: &TerminalTaskSummary,
    b: &TerminalTaskSummary,
    sort: TerminalTaskSort,
) -> Ordering {
    // Active tasks always come first.
    b.is_active
        .cmp(&a.is_active)
        .then_with(|| match sort {
            TerminalTaskSort::SpanDesc => b
                .span_duration_ms
                .cmp(&a.span_duration_ms)
                .then_with(|| b.last_active_at.cmp(&a.last_active_at)),
            TerminalTaskSort::ModelDesc => b
                .model_duration_ms
                .cmp(&a.model_duration_ms)
                .then_with(|| b.span_duration_ms.cmp(&a.span_duration_ms)),
            TerminalTaskSort::Recent => b
                .last_active_at
                .cmp(&a.last_active_at)
                .then_with(|| b.span_duration_ms.cmp(&a.span_duration_ms)),
        })
        .then_with(|| a.task_id.cmp(&b.task_id))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_sample(
        id: &str,
        key: &str,
        title: &str,
        explicit: bool,
        start_sec: i64,
        dur_sec: i64,
        active: bool,
    ) -> TaskRequestSample {
        let base = 1_765_920_000_000i64;
        let started_at_ms = base + start_sec * 1000;
        let duration_ms = dur_sec * 1000;
        TaskRequestSample {
            request_id: id.to_string(),
            terminal_key: key.to_string(),
            client_title: title.to_string(),
            client_title_is_explicit: explicit,
            client_app: Some("Windows Terminal".to_string()),
            client_cwd: Some(r"D:\work\firefly".to_string()),
            client_pid: Some(41424),
            started_at_ms,
            ended_at_ms: started_at_ms + duration_ms,
            duration_ms,
            retries: 0,
            is_error: false,
            is_active: active,
            is_retrying: false,
        }
    }

    #[test]
    fn upgrades_fallback_title_in_place_without_splitting_and_splits_on_explicit_change_or_idle() {
        let base = 1_765_920_000_000i64;
        let completed = vec![
            // Task 1: starts with fallback title, upgrades to explicit title 20s later -> 1 task
            mk_sample("r1", "pid:1:1", "Windows Terminal · firefly", false, 0, 10, false),
            mk_sample("r2", "pid:1:1", "Task Alpha", true, 30, 15, false),
            // Task 2: explicit title changed 20s later -> split!
            mk_sample("r3", "pid:1:1", "Task Beta", true, 65, 25, false),
            // Task 3: same explicit title but >5m (301s) after r3 ended (90s -> 400s) -> split!
            mk_sample("r4", "pid:1:1", "Task Beta", true, 400, 40, false),
        ];

        let tasks = aggregate_terminal_tasks(
            &completed,
            &[],
            base + 500_000,
            DEFAULT_IDLE_GAP_MS,
            TerminalTaskSort::SpanDesc,
            50,
        );
        assert_eq!(tasks.len(), 3);

        // Task 1 span = (30 + 15) - 0 = 45s, model = 10 + 15 = 25s
        let alpha = tasks.iter().find(|t| t.client_title == "Task Alpha").unwrap();
        assert_eq!(alpha.request_count, 2);
        assert_eq!(alpha.span_duration_ms, 45_000);
        assert_eq!(alpha.model_duration_ms, 25_000);
        assert_eq!(alpha.max_request_duration_ms, 15_000);

        // Task 3 span = 40s, Task 2 span = 25s -> sorted desc: Alpha (45s), Beta#2 (40s), Beta#1 (25s)
        assert_eq!(tasks[0].task_id, "pid:1:1@r1");
        assert_eq!(tasks[1].task_id, "pid:1:1@r4");
        assert_eq!(tasks[2].task_id, "pid:1:1@r3");
    }

    #[test]
    fn deduplicates_completed_and_active_by_request_id_and_pins_active_first() {
        let base = 1_765_920_000_000i64;
        let completed = vec![
            mk_sample("r-old", "pid:1:1", "Long Done Task", true, 0, 180, false),
            mk_sample("r-race", "pid:2:2", "Active Task", true, 100, 10, false),
        ];
        let active = vec![
            // Duplicate of r-race should be ignored in favor of completed row
            mk_sample("r-race", "pid:2:2", "Active Task", true, 100, 12, true),
            // Live in-flight request for pid:2:2 continuing the same task
            mk_sample("r-live", "pid:2:2", "Active Task", true, 120, 20, true),
        ];

        let tasks = aggregate_terminal_tasks(
            &completed,
            &active,
            base + 140_000,
            DEFAULT_IDLE_GAP_MS,
            TerminalTaskSort::SpanDesc,
            50,
        );
        assert_eq!(tasks.len(), 2);
        // Active task pinned first even though Long Done Task has larger span (180s vs 40s).
        assert!(tasks[0].is_active);
        assert_eq!(tasks[0].client_title, "Active Task");
        assert_eq!(tasks[0].request_count, 2);
        assert_eq!(tasks[0].span_duration_ms, 40_000);
        assert_eq!(tasks[0].model_duration_ms, 30_000);
        assert_eq!(tasks[0].active_request_ids, vec!["r-live"]);

        assert!(!tasks[1].is_active);
        assert_eq!(tasks[1].span_duration_ms, 180_000);
    }
}
```

- [ ] **Step 3: Run tests to verify Task 4 passes**

Run: `cargo test -p firefly-core terminal_tasks::tests -- --nocapture`
Expected: PASS (2 passed, 0 failed)

- [ ] **Step 4: Commit**

```bash
git add crates/firefly-core/src/lib.rs crates/firefly-core/src/terminal_tasks.rs
git commit -m "feat(core): add continuous terminal task segmentation and aggregation module"
```

---

### Task 5: Live State Terminal Metadata & Per-Terminal Task Cursor (`live.rs`)

**Files:**
- Modify: `crates/firefly-core/src/live.rs`
- Modify: `src-tauri/src/lib.rs:680-705`

- [ ] **Step 1: Add unit test in `crates/firefly-core/src/live.rs` covering terminal attribution + `task_started_at` continuity**

Add a `#[cfg(test)] mod tests` block at the bottom of `crates/firefly-core/src/live.rs`:

```rust
#[cfg(test)]
mod tests {
    use super::*;
    use crate::client_source::ClientSource;

    #[test]
    fn live_state_tracks_terminal_source_and_preserves_task_started_at_across_turns() {
        let mgr = LiveStateManager::new(None);
        let src1 = ClientSource {
            terminal_key: "pid:42:1700000000".to_string(),
            client_title: "Windows Terminal · firefly".to_string(),
            client_title_is_explicit: false,
            client_app: Some("Windows Terminal".to_string()),
            client_cwd: Some(r"D:\work\firefly".to_string()),
            client_pid: Some(42),
        };

        let mut g1 = mgr.register("req-1", "s1", "Site", Protocol::Anthropic, "/v1/messages");
        mgr.attach_client_source("req-1", &src1, None);
        let snap1 = mgr.snapshot();
        assert_eq!(snap1.len(), 1);
        assert_eq!(snap1[0].terminal_key.as_deref(), Some("pid:42:1700000000"));
        assert_eq!(snap1[0].client_title.as_deref(), Some("Windows Terminal · firefly"));
        let first_task_start = snap1[0].task_started_at.clone().expect("task_started_at");
        g1.mark_finished(Some(200));

        // Second request from same terminal upgrades to explicit title -> keeps first_task_start.
        let src2 = ClientSource {
            client_title: "Implement Terminal Board".to_string(),
            client_title_is_explicit: true,
            ..src1.clone()
        };
        let mut g2 = mgr.register("req-2", "s1", "Site", Protocol::Anthropic, "/v1/messages");
        mgr.attach_client_source("req-2", &src2, None);
        let snap2 = mgr.snapshot();
        assert_eq!(snap2[0].task_started_at.as_deref(), Some(first_task_start.as_str()));
        assert_eq!(snap2[0].client_title.as_deref(), Some("Implement Terminal Board"));
        g2.mark_finished(Some(200));

        // Third request switches explicit title -> starts a fresh task_started_at.
        let src3 = ClientSource {
            client_title: "Fix Unrelated Bug".to_string(),
            client_title_is_explicit: true,
            ..src1
        };
        let mut g3 = mgr.register("req-3", "s1", "Site", Protocol::Anthropic, "/v1/messages");
        mgr.attach_client_source("req-3", &src3, None);
        let snap3 = mgr.snapshot();
        assert_eq!(snap3[0].task_started_at.as_deref(), Some(snap3[0].started_at.as_str()));
        g3.mark_finished(Some(200));
    }
}
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p firefly-core live::tests`
Expected: FAIL (missing fields & `attach_client_source`)

- [ ] **Step 3: Extend `LiveRequest`, `LivePatch`, and `LiveStateManager` in `crates/firefly-core/src/live.rs`**

1. Add imports:
```rust
use crate::client_source::ClientSource;
use crate::terminal_tasks::{
    DEFAULT_IDLE_GAP_MS, TerminalTaskCursor, advance_task_cursor, parse_rfc3339_ms,
};
```

2. Add 7 `#[serde(default)]` fields to `LiveRequest`:
```rust
    #[serde(default)]
    pub terminal_key: Option<String>,
    #[serde(default)]
    pub client_title: Option<String>,
    #[serde(default)]
    pub client_title_is_explicit: bool,
    #[serde(default)]
    pub client_app: Option<String>,
    #[serde(default)]
    pub client_cwd: Option<String>,
    #[serde(default)]
    pub client_pid: Option<u32>,
    #[serde(default)]
    pub task_started_at: Option<String>,
```

3. Add matching optional fields to `LivePatch` (`terminal_key`, `client_title`, `client_title_is_explicit: Option<bool>`, `client_app`, `client_cwd`, `client_pid`, `task_started_at`) and initialize them to `None` / `false` in `register(...)` and apply them in `update(...)`.

4. Add `task_cursors: Mutex<HashMap<String, TerminalTaskCursor>>` to `LiveStateInner` (initialized empty in `new`), plus two methods on `LiveStateManager`:
- `pub fn has_task_cursor(&self, terminal_key: &str) -> bool` — lets `proxy.rs` know whether to seed from SQLite on cold start after restart.
- `pub fn attach_client_source(&self, request_id: &str, source: &ClientSource, seeded_cursor: Option<TerminalTaskCursor>)`:
  - Locks `entries`, reads `entry.request.started_at`, computes `started_at_ms = parse_rfc3339_ms(...).unwrap_or_else(|| Utc::now().timestamp_millis())`.
  - Locks `task_cursors`: gets existing cursor for `source.terminal_key`, falling back to `seeded_cursor`. Calls `advance_task_cursor(...)`, stores updated cursor (evicting oldest if > 512 entries).
  - Writes `terminal_key`, `client_title`, `client_title_is_explicit`, `client_app`, `client_cwd`, `client_pid`, `task_started_at` onto `entry.request`, updates `elapsed_ms`, emits `LiveEvent::Updated`, and schedules status flush.
- In `finish(...)`: if the removed `entry.request.terminal_key` is `Some(k)`, update `task_cursors.get_mut(&k)`'s `last_ended_at_ms` to `Utc::now().timestamp_millis()`.

5. Update the `LiveRequest { ... }` test literal in `src-tauri/src/lib.rs:682` to initialize the 7 new fields (`None` / `false`).

- [ ] **Step 4: Run tests for `firefly-core` and `firefly-desktop`**

Run: `cargo test -p firefly-core live::tests && cargo test --manifest-path src-tauri/Cargo.toml`
Expected: PASS

- [ ] **Step 5: Commit**

```bash
git add crates/firefly-core/src/live.rs src-tauri/src/lib.rs
git commit -m "feat(core): track terminal attribution and live task_started_at in LiveStateManager"
```

---

### Task 6: Wire Client Source Attribution into Proxy Handler & Strip `X-Firefly-Terminal`

**Files:**
- Modify: `crates/firefly-core/src/proxy.rs`
- Modify: `crates/firefly-core/src/control_api.rs:2325-2340,2590-2605`
- Modify: `crates/firefly-core/tests/proxy_reliability_test.rs`
- Modify: `crates/firefly-plugins/tests/runtime_bridge_test.rs:675-690`
- Modify: `crates/firefly-plugins/tests/plugin_codex_compat_test.rs:115-130`
- Modify: `crates/firefly-plugins/tests/plugin_anyrouter_websearch_test.rs:75-90`
- Modify: `crates/firefly-plugins/tests/plugin_auto_retry_test.rs:75-90`

- [ ] **Step 1: Extend `ProxyState` and `ProxyJob` in `crates/firefly-core/src/proxy.rs`**

1. Import `ConnectInfo`, `SocketAddr`, `ClientSource`, `ClientSourceResolver`, `HeaderOnlyClientSourceResolver`, `TERMINAL_HEADER_NAME`, `DEFAULT_IDLE_GAP_MS`, `cursor_from_recent_logs`.
2. Add two fields to `ProxyState`:
```rust
#[derive(Clone)]
pub struct ProxyState {
    pub config: Arc<RwLock<AppConfig>>,
    pub clients: Arc<SiteClientPool>,
    pub db: Database,
    pub live: LiveStateManager,
    pub dispatcher: Arc<dyn PluginDispatcher>,
    pub proxy_local_addr: Option<SocketAddr>,
    pub client_resolver: Arc<dyn ClientSourceResolver>,
}
```
3. Add `const CLIENT_SOURCE_RESOLVE_TIMEOUT: Duration = Duration::from_millis(150);`.
4. In `proxy_handler(State(state): State<ProxyState>, req: Request<Body>)`:
   - Extract `peer_addr`:
     ```rust
     let peer_addr = req
         .extensions()
         .get::<axum::extract::ConnectInfo<SocketAddr>>()
         .map(|ci| ci.0);
     ```
   - After `let (parts, body) = req.into_parts(); let mut incoming_headers = parts.headers;`, extract and **immediately strip** `X-Firefly-Terminal` so it can never be forwarded upstream or leaked to hooks/upstream requests:
     ```rust
     let explicit_terminal_header = incoming_headers
         .remove(TERMINAL_HEADER_NAME)
         .and_then(|v| v.to_str().ok().map(str::to_string));
     ```
   - Immediately after registering `let guard = state.live.register(...);` (and **while the client socket is still open**), resolve `client_source` inside a 150ms bounded `spawn_blocking`:
     ```rust
     let client_source = resolve_client_source_bounded(
         state.client_resolver.clone(),
         peer_addr,
         state.proxy_local_addr,
         explicit_terminal_header,
     )
     .await;

     if let Some(source) = client_source.as_ref() {
         let seeded_cursor = if !state.live.has_task_cursor(&source.terminal_key) {
             let db = state.db.clone();
             let key = source.terminal_key.clone();
             tokio::task::spawn_blocking(move || {
                 db.query_recent_logs_for_terminal(&key, 10)
                     .ok()
                     .and_then(|rows| cursor_from_recent_logs(&rows, DEFAULT_IDLE_GAP_MS))
             })
             .await
             .ok()
             .flatten()
         } else {
             None
         };
         state
             .live
             .attach_client_source(&request_id, source, seeded_cursor);
     }
     ```
   - Add `client_source: Option<ClientSource>` to `ProxyJob` and pass it into `finalize_and_persist(...)`, populating the 6 columns on `RequestLogRow`:
     ```rust
     terminal_key: job.client_source.as_ref().map(|s| s.terminal_key.clone()),
     client_title: job.client_source.as_ref().map(|s| s.client_title.clone()),
     client_title_is_explicit: job
         .client_source
         .as_ref()
         .is_some_and(|s| s.client_title_is_explicit),
     client_app: job.client_source.as_ref().and_then(|s| s.client_app.clone()),
     client_cwd: job.client_source.as_ref().and_then(|s| s.client_cwd.clone()),
     client_pid: job.client_source.as_ref().and_then(|s| s.client_pid),
     ```
   - Helper `resolve_client_source_bounded`:
     ```rust
     async fn resolve_client_source_bounded(
         resolver: Arc<dyn ClientSourceResolver>,
         peer_addr: Option<SocketAddr>,
         local_addr: Option<SocketAddr>,
         explicit_header: Option<String>,
     ) -> Option<ClientSource> {
         if explicit_header.is_none() && peer_addr.is_none_or(|p| !p.ip().is_loopback()) {
             return None;
         }
         let handle = tokio::task::spawn_blocking(move || {
             resolver.resolve(peer_addr, local_addr, explicit_header.as_deref())
         });
         match tokio::time::timeout(CLIENT_SOURCE_RESOLVE_TIMEOUT, handle).await {
             Ok(Ok(src)) => src,
             Ok(Err(err)) => {
                 tracing::debug!(error = %err, "client source resolution task panicked");
                 None
             }
             Err(_) => {
                 tracing::debug!("client source resolution timed out");
                 None
             }
         }
     }
     ```

- [ ] **Step 2: Update all existing `ProxyState` constructors across the workspace**

Update the 6 existing `ProxyState { ... }` literals:
- `crates/firefly-core/src/control_api.rs` (`start_servers`): `proxy_local_addr: Some(proxy_addr)`, `client_resolver: Arc::new(SystemClientSourceResolver::new())`
- `crates/firefly-core/src/control_api.rs` (`debug_test_pipeline`): `proxy_local_addr: None`, `client_resolver: Arc::new(HeaderOnlyClientSourceResolver)`
- `crates/firefly-core/tests/proxy_reliability_test.rs`: `proxy_local_addr: None`, `client_resolver: Arc::new(HeaderOnlyClientSourceResolver)`
- `crates/firefly-plugins/tests/runtime_bridge_test.rs`: same
- `crates/firefly-plugins/tests/plugin_codex_compat_test.rs`: same
- `crates/firefly-plugins/tests/plugin_anyrouter_websearch_test.rs`: same
- `crates/firefly-plugins/tests/plugin_auto_retry_test.rs`: same

- [ ] **Step 3: Write integration test in `crates/firefly-core/tests/proxy_reliability_test.rs` verifying `X-Firefly-Terminal` stripping & persistence**

Add test to `crates/firefly-core/tests/proxy_reliability_test.rs`:

```rust
#[tokio::test]
async fn proxy_records_explicit_terminal_header_and_strips_it_before_upstream() {
    use std::sync::{Arc, Mutex};
    let captured_headers: Arc<Mutex<Vec<(String, String)>>> = Arc::new(Mutex::new(Vec::new()));
    let cap_clone = captured_headers.clone();

    let upstream = axum::Router::new().fallback(axum::routing::any(
        move |req: axum::http::Request<axum::body::Body>| {
            let cap = cap_clone.clone();
            async move {
                let mut list = cap.lock().unwrap();
                for (k, v) in req.headers() {
                    list.push((k.as_str().to_string(), v.to_str().unwrap_or("").to_string()));
                }
                (axum::http::StatusCode::OK, axum::Json(serde_json::json!({ "ok": true })))
            }
        },
    ));
    let (upstream_url, _upstream_handle) = spawn_test_server(upstream).await;

    let (state, _dir) = build_test_proxy_state(&upstream_url);
    let app = firefly_core::proxy::router(state.clone());

    let req = axum::http::Request::builder()
        .method("POST")
        .uri("/v1/messages")
        .header("content-type", "application/json")
        .header("x-firefly-terminal", "◐ WSL2 Deploy Task")
        .body(axum::body::Body::from(r#"{"model":"claude"}"#))
        .unwrap();

    let resp = tower::ServiceExt::oneshot(app, req).await.unwrap();
    assert_eq!(resp.status(), axum::http::StatusCode::OK);

    // Upstream must NOT receive x-firefly-terminal.
    let sent = captured_headers.lock().unwrap();
    assert!(
        !sent.iter().any(|(k, _)| k.eq_ignore_ascii_case("x-firefly-terminal")),
        "x-firefly-terminal must be stripped before forwarding upstream"
    );

    // SQLite log must store the normalized terminal metadata.
    let logs = state.db.query_logs(&LogQueryFilter::default()).unwrap();
    assert_eq!(logs.len(), 1);
    assert_eq!(logs[0].terminal_key.as_deref(), Some("header:WSL2 Deploy Task"));
    assert_eq!(logs[0].client_title.as_deref(), Some("WSL2 Deploy Task"));
    assert!(logs[0].client_title_is_explicit);
}
```

- [ ] **Step 4: Run workspace Rust tests to verify Task 6 passes**

Run: `cargo test -p firefly-core --test proxy_reliability_test proxy_records_explicit_terminal_header`
Expected: PASS

Run: `cargo test --workspace`
Expected: PASS (all existing tests remain green)

- [ ] **Step 5: Commit**

```bash
git add crates/firefly-core/src/proxy.rs crates/firefly-core/src/control_api.rs crates/firefly-core/tests/proxy_reliability_test.rs crates/firefly-plugins/tests/
git commit -m "feat(core): resolve and persist client terminal source in proxy handler"
```

---

### Task 7: Control API Extensions (`/api/v1/logs` & `/api/v1/terminals/tasks`) and Real Loopback E2E Test

**Files:**
- Modify: `crates/firefly-core/src/control_api.rs`
- Modify: `crates/firefly-core/tests/control_api_test.rs`

- [ ] **Step 1: Write failing integration tests in `crates/firefly-core/tests/control_api_test.rs`**

Add two tests at the bottom of `crates/firefly-core/tests/control_api_test.rs`:
1. `logs_endpoint_supports_terminal_filters_and_duration_sort_and_rejects_invalid_sort`
2. `real_loopback_proxy_request_populates_terminal_tasks_endpoint` — uses `start_servers(...)` on `127.0.0.1:0`, issues a real `reqwest` POST to the proxy server from the test process, then calls `GET /api/v1/terminals/tasks?window=today&sort=span_desc` and verifies `client_pid == std::process::id()`, non-empty `terminal_key`, `request_count == 1`, and invalid `window`/`sort` return `400`.

```rust
#[tokio::test]
async fn real_loopback_proxy_request_populates_terminal_tasks_and_supports_log_filters() {
    use firefly_core::config::{AppConfig, AuthMode, ConfigStore, SiteConfig};
    use firefly_core::control_api::{NoopPluginAdmin, start_servers};
    use firefly_core::db::Database;
    use firefly_core::hooks::NoopPluginDispatcher;
    use firefly_core::live::LiveStateManager;
    use firefly_core::proxy::SiteClientPool;
    use std::sync::{Arc, RwLock};

    // Start a mock upstream server.
    let upstream_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let upstream_addr = upstream_listener.local_addr().unwrap();
    let upstream_app = axum::Router::new().fallback(axum::routing::any(|| async {
        (axum::http::StatusCode::OK, axum::Json(serde_json::json!({ "ok": true })))
    }));
    let upstream_task = tokio::spawn(async move {
        let _ = axum::serve(upstream_listener, upstream_app).await;
    });

    let tmp = tempfile::tempdir().unwrap();
    let store = Arc::new(ConfigStore::new(tmp.path().to_path_buf()));
    let mut cfg = AppConfig::default();
    cfg.proxy_host = "127.0.0.1".to_string();
    cfg.proxy_port = 0;
    cfg.control_port = 0;
    cfg.active_site_id = Some("mock".to_string());
    cfg.sites = vec![SiteConfig {
        id: "mock".to_string(),
        name: "Mock".to_string(),
        base_url: format!("http://{upstream_addr}"),
        api_key: "sk-test".to_string(),
        auth_mode: AuthMode::Bearer,
        protocol_hint: None,
        proxy_url: None,
        plugin_overrides: Default::default(),
    }];
    store.save(&cfg).unwrap();

    let db = Database::open(&tmp.path().join("firefly.db")).unwrap();
    let live = LiveStateManager::new(None);
    let bundle = start_servers(
        store,
        Arc::new(RwLock::new(cfg)),
        Arc::new(SiteClientPool::new()),
        db,
        live,
        Arc::new(NoopPluginDispatcher),
        Arc::new(NoopPluginAdmin),
    )
    .await
    .unwrap();

    let client = reqwest::Client::new();
    let proxy_resp = client
        .post(format!("http://{}/v1/messages", bundle.proxy_addr))
        .header("content-type", "application/json")
        .body(r#"{"hello":"world"}"#)
        .send()
        .await
        .unwrap();
    assert_eq!(proxy_resp.status(), 200);

    let token = bundle.runtime_info.token.clone();
    let tasks_resp: serde_json::Value = client
        .get(format!(
            "http://{}/api/v1/terminals/tasks?window=24h&sort=span_desc",
            bundle.control_addr
        ))
        .bearer_auth(&token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();

    let items = tasks_resp["items"].as_array().expect("items array");
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["client_pid"].as_u64(), Some(u64::from(std::process::id())));
    assert_eq!(items[0]["request_count"].as_u64(), Some(1));
    assert!(!items[0]["client_title"].as_str().unwrap_or("").is_empty());

    // Invalid sort returns 400 invalid_sort.
    let bad_sort = client
        .get(format!(
            "http://{}/api/v1/logs?sort=bogus",
            bundle.control_addr
        ))
        .bearer_auth(&token)
        .send()
        .await
        .unwrap();
    assert_eq!(bad_sort.status(), 400);

    // Invalid window returns 400 invalid_window.
    let bad_window = client
        .get(format!(
            "http://{}/api/v1/terminals/tasks?window=forever",
            bundle.control_addr
        ))
        .bearer_auth(&token)
        .send()
        .await
        .unwrap();
    assert_eq!(bad_window.status(), 400);

    bundle.shutdown().await;
    upstream_task.abort();
}
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p firefly-core --test control_api_test real_loopback_proxy_request_populates_terminal_tasks`
Expected: FAIL (`404` on `/api/v1/terminals/tasks` and no `ConnectInfo`)

- [ ] **Step 3: Implement `into_make_service_with_connect_info`, `/api/v1/logs` params, and `GET /api/v1/terminals/tasks` in `crates/firefly-core/src/control_api.rs`**

1. In `start_servers` (around line 2621), serve the proxy app with `ConnectInfo<SocketAddr>`:
```rust
    let proxy_task = tokio::spawn(async move {
        if let Err(err) = axum::serve(
            proxy_listener,
            proxy_app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .with_graceful_shutdown(async move {
            proxy_cancel.cancelled().await;
        })
        .await
        {
            tracing::error!(error = %err, "proxy server exited with error");
        }
    });
```
2. In `router(state: ControlState)` (around line 550), register the new route:
```rust
        // Logs, Trace & Terminal Tasks
        .route("/api/v1/logs", get(query_logs).delete(clear_logs))
        .route("/api/v1/logs/{req_id}", get(get_log_trace))
        .route("/api/v1/terminals/tasks", get(get_terminal_tasks))
```
3. Extend `LogsQueryParams` and `query_logs`:
```rust
    #[serde(default, alias = "terminalKey", alias = "terminal_key")]
    terminal_key: Option<String>,
    #[serde(default, alias = "clientQuery", alias = "client_query")]
    client: Option<String>,
    #[serde(default)]
    sort: Option<String>,
```
Validate `sort` in `query_logs`:
```rust
    let sort = match params.sort.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        None | Some("created_desc") => LogSortOrder::CreatedDesc,
        Some("duration_desc") => LogSortOrder::DurationDesc,
        Some(other) => {
            return Err(ApiError::bad_request(
                "invalid_sort",
                format!("unsupported sort '{other}'; expected 'created_desc' or 'duration_desc'"),
            ));
        }
    };
```
Pass `terminal_key`, `client_query`, and `sort` into `LogQueryFilter`.

4. Add `TerminalTasksQueryParams` and `get_terminal_tasks`:
```rust
#[derive(Debug, Default, Deserialize)]
struct TerminalTasksQueryParams {
    #[serde(default)]
    window: Option<String>,
    #[serde(default)]
    since: Option<String>,
    #[serde(default)]
    sort: Option<String>,
    #[serde(default)]
    limit: Option<usize>,
}

async fn get_terminal_tasks(
    State(state): State<ControlState>,
    Query(params): Query<TerminalTasksQueryParams>,
) -> Result<Json<Value>, ApiError> {
    let window_str = params
        .window
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("today");

    let now_utc = chrono::Utc::now();
    let since_utc = if let Some(raw_since) = params.since.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        chrono::DateTime::parse_from_rfc3339(raw_since)
            .map_err(|_| {
                ApiError::bad_request(
                    "invalid_since",
                    format!("invalid RFC 3339 timestamp '{raw_since}'"),
                )
            })?
            .with_timezone(&chrono::Utc)
            .to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
    } else {
        match window_str {
            "today" => {
                let local_now = chrono::Local::now();
                let naive_midnight = local_now
                    .date_naive()
                    .and_hms_opt(0, 0, 0)
                    .expect("midnight is always valid");
                let local_midnight = chrono::TimeZone::from_local_datetime(&chrono::Local, &naive_midnight)
                    .earliest()
                    .unwrap_or(local_now);
                local_midnight
                    .with_timezone(&chrono::Utc)
                    .to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
            }
            "24h" => (now_utc - chrono::Duration::hours(24))
                .to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
            "7d" => (now_utc - chrono::Duration::days(7))
                .to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
            other => {
                return Err(ApiError::bad_request(
                    "invalid_window",
                    format!("unsupported window '{other}'; expected 'today', '24h', or '7d'"),
                ));
            }
        }
    };

    let sort = match params.sort.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        None => TerminalTaskSort::SpanDesc,
        Some(raw) => TerminalTaskSort::parse(raw).ok_or_else(|| {
            ApiError::bad_request(
                "invalid_sort",
                format!("unsupported sort '{raw}'; expected 'span_desc', 'model_desc', or 'recent'"),
            )
        })?,
    };

    let limit = params.limit.unwrap_or(50).clamp(1, 200);
    let now_ms = now_utc.timestamp_millis();

    let db = state.db.clone();
    let since_for_db = since_utc.clone();
    let completed_rows = tokio::task::spawn_blocking(move || {
        db.query_terminal_logs_since(&since_for_db)
    })
    .await
    .map_err(|err| ApiError::internal(format!("terminal tasks query task failed: {err}")))?
    .map_err(|err| ApiError::internal(format!("failed to query terminal logs: {err:#}")))?;

    let live_requests = state.live.snapshot();
    let completed_samples: Vec<_> = completed_rows
        .iter()
        .filter_map(sample_from_log_row)
        .collect();
    let active_samples: Vec<_> = live_requests
        .iter()
        .filter_map(|req| sample_from_live_request(req, now_ms))
        .collect();

    let items = aggregate_terminal_tasks(
        &completed_samples,
        &active_samples,
        now_ms,
        DEFAULT_IDLE_GAP_MS,
        sort,
        limit,
    );
    let active_terminals = items.iter().filter(|t| t.is_active).count();

    Ok(Json(json!({
        "window": window_str,
        "sort": sort.as_str(),
        "idleGapMs": DEFAULT_IDLE_GAP_MS,
        "activeTerminals": active_terminals,
        "items": items,
    })))
}
```

- [ ] **Step 4: Run Control API integration tests**

Run: `cargo test -p firefly-core --test control_api_test -- --nocapture`
Expected: PASS

- [ ] **Step 5: Commit**

```bash
git add crates/firefly-core/src/control_api.rs crates/firefly-core/tests/control_api_test.rs
git commit -m "feat(core): expose /api/v1/terminals/tasks and extend /api/v1/logs filters and sorting"
```

---

### Task 8: Frontend Types, API Client, Formatters, `LiveRequestBar`, `TerminalTaskBoard`, and `LivePage`

**Files:**
- Modify: `ui/src/types.ts`
- Modify: `ui/src/api/client.ts`
- Modify: `ui/src/utils/format.ts`
- Modify: `ui/src/components/LiveRequestBar.tsx`
- Create: `ui/src/components/TerminalTaskBoard.tsx`
- Modify: `ui/src/pages/LivePage.tsx`
- Create: `ui/src/__tests__/LiveRequestBar.test.tsx`
- Create: `ui/src/__tests__/TerminalTaskBoard.test.tsx`

- [ ] **Step 1: Extend TypeScript DTOs in `ui/src/types.ts`**

1. Add optional/nullable terminal fields to `LiveRequest`:
```ts
  terminal_key?: string | null;
  client_title?: string | null;
  client_title_is_explicit?: boolean;
  client_app?: string | null;
  client_cwd?: string | null;
  client_pid?: number | null;
  task_started_at?: string | null;
```
2. Add the same 6 fields (`terminal_key`, `client_title`, `client_title_is_explicit`, `client_app`, `client_cwd`, `client_pid`) to `RequestLogRow`.
3. Extend `LogsQueryParams` with:
```ts
  terminal_key?: string;
  client?: string;
  sort?: "created_desc" | "duration_desc";
```
4. Add terminal task types:
```ts
export type TerminalTaskWindow = "today" | "24h" | "7d";
export type TerminalTaskSort = "span_desc" | "model_desc" | "recent";

export interface TerminalTaskSummary {
  task_id: string;
  terminal_key: string;
  client_title: string;
  client_app: string | null;
  client_cwd: string | null;
  client_pid: number | null;
  is_active: boolean;
  is_retrying: boolean;
  started_at: string;
  last_active_at: string;
  span_duration_ms: number;
  model_duration_ms: number;
  max_request_duration_ms: number;
  request_count: number;
  retry_count: number;
  error_count: number;
  active_request_ids: string[];
}

export interface TerminalTasksResponse {
  window: TerminalTaskWindow | string;
  sort: TerminalTaskSort | string;
  idleGapMs: number;
  activeTerminals: number;
  items: TerminalTaskSummary[];
}

export interface LogsTerminalDrilldown {
  terminalKey: string;
  label: string;
  since?: string;
  until?: string;
}
```

- [ ] **Step 2: Extend `ui/src/api/client.ts` and `ui/src/utils/format.ts`**

In `ui/src/api/client.ts`:
- Inside `queryLogs`, append `terminal_key`, `client`, and `sort` to `URLSearchParams`.
- Add `getTerminalTasks`:
```ts
  getTerminalTasks(
    params: {
      window?: TerminalTaskWindow;
      sort?: TerminalTaskSort;
      limit?: number;
      since?: string;
    } = {}
  ): Promise<TerminalTasksResponse> {
    const qs = new URLSearchParams();
    if (params.window) qs.set("window", params.window);
    if (params.sort) qs.set("sort", params.sort);
    if (params.limit !== undefined) qs.set("limit", String(params.limit));
    if (params.since) qs.set("since", params.since);
    const suffix = qs.toString() ? `?${qs.toString()}` : "";
    return this.request<TerminalTasksResponse>(`/api/v1/terminals/tasks${suffix}`);
  }
```

In `ui/src/utils/format.ts`:
```ts
export function shortCwdName(cwd: string | null | undefined): string | null {
  if (!cwd) return null;
  const trimmed = cwd.trim().replace(/[\\/]+$/, "");
  if (!trimmed) return null;
  const parts = trimmed.split(/[\\/]/).filter(Boolean);
  const last = parts[parts.length - 1];
  if (!last || last.endsWith(":")) return null;
  return last;
}

export function durationHighlightClass(ms: number | null | undefined): string {
  if (ms === null || ms === undefined || !Number.isFinite(ms)) {
    return "text-zinc-600 dark:text-zinc-300";
  }
  if (ms >= 120_000) {
    return "font-semibold text-rose-600 dark:text-rose-400";
  }
  if (ms >= 30_000) {
    return "font-semibold text-amber-600 dark:text-amber-300";
  }
  return "text-zinc-600 dark:text-zinc-300";
}

export function durationBadgeClass(ms: number | null | undefined): string {
  if (ms === null || ms === undefined || !Number.isFinite(ms)) {
    return "bg-zinc-100 text-zinc-600 dark:bg-zinc-800 dark:text-zinc-300";
  }
  if (ms >= 120_000) {
    return "bg-rose-500/15 text-rose-700 dark:text-rose-300";
  }
  if (ms >= 30_000) {
    return "bg-amber-500/15 text-amber-700 dark:text-amber-300";
  }
  return "bg-zinc-100 text-zinc-600 dark:bg-zinc-800 dark:text-zinc-300";
}
```

- [ ] **Step 3: Upgrade `ui/src/components/LiveRequestBar.tsx`**

Update `LiveRequestBar`:
- Import `Terminal` from `lucide-react` and `durationBadgeClass`, `shortCwdName` from `../utils/format`.
- Compute each request's `liveElapsedMs` and sort requests **descending by `liveElapsedMs`** (tie-breaking by `started_at ASC`, then `request_id ASC`).
- Compute `displayTitle = req.client_title || req.session_title` and `cwdLeaf = shortCwdName(req.client_cwd)`.
- Render a prominent terminal badge in the top row (`<Terminal className="h-3 w-3" />` + `displayTitle`, with `client_app` and `cwdLeaf` pill beside it, full `client_cwd` + `PID` in `title` tooltip).
- In the metrics row:
  - Render `本次已耗时 {formatDurationMs(liveElapsedMs)}` inside a pill styled with `durationBadgeClass(liveElapsedMs)` when `>= 30_000`.
  - When `req.task_started_at` parses cleanly and `liveTaskElapsedMs > liveElapsedMs + 1000`, also render `本轮任务 {formatDurationMs(liveTaskElapsedMs)}`.

- [ ] **Step 4: Create `ui/src/components/TerminalTaskBoard.tsx`**

Create a focused, reusable ranking board component used by both `LivePage` and `LogsPage` summary view:
- Props:
  - `tasks: TerminalTaskSummary[]`
  - `loading?: boolean`
  - `window: TerminalTaskWindow`
  - `allowedWindows?: TerminalTaskWindow[]` (defaults to `["today", "24h"]`, `LogsPage` passes `["today", "24h", "7d"]`)
  - `sort: TerminalTaskSort`
  - `onChangeWindow: (w: TerminalTaskWindow) => void`
  - `onChangeSort: (s: TerminalTaskSort) => void`
  - `onSelectTask: (task: TerminalTaskSummary) => void`
  - `compact?: boolean`
- Uses a 1-second `setInterval` only while `tasks.some((t) => t.is_active)` is true so active tasks' `span_duration_ms` and `model_duration_ms` tick smoothly in real time (`nowMs - Date.parse(task.started_at)`).
- Computes `maxDuration = Math.max(...effectiveDurations, 1)` to draw a subtle horizontal relative progress bar behind/under each task's primary duration metric.
- Each row is a `<button type="button">` with status dot (emerald ping for active, amber ping for retrying, zinc for idle), `task.client_title`, `client_app · shortCwdName(client_cwd)`, primary span duration (highlighted via `durationHighlightClass`), secondary metrics (`模型 {model} · {request_count} 次 · 最长 {max_request}` + optional retry badge), and calls `onSelectTask(task)` on click.

- [ ] **Step 5: Integrate `TerminalTaskBoard` into `ui/src/pages/LivePage.tsx`**

Extend `LivePageProps` with:
```ts
  terminalTasks: TerminalTaskSummary[];
  terminalTasksLoading: boolean;
  terminalWindow: TerminalTaskWindow;
  terminalSort: TerminalTaskSort;
  onChangeTerminalWindow: (w: TerminalTaskWindow) => void;
  onChangeTerminalSort: (s: TerminalTaskSort) => void;
  onInspectTerminalTask: (task: TerminalTaskSummary) => void;
```
Place `<TerminalTaskBoard ... />` directly below the `LiveRequestBar` section and above the `Today's Stats Grid` section.

- [ ] **Step 6: Write Vitest tests `ui/src/__tests__/LiveRequestBar.test.tsx` and `ui/src/__tests__/TerminalTaskBoard.test.tsx`**

In `ui/src/__tests__/LiveRequestBar.test.tsx`:
- Verify requests are rendered sorted by elapsed duration descending (slowest first).
- Verify `client_title`, `client_app`, `shortCwdName(client_cwd)`, and dual timer (`本轮任务`) appear.
- Verify a request running `>= 120_000 ms` gets the rose highlight class.

In `ui/src/__tests__/TerminalTaskBoard.test.tsx`:
- Verify active and idle tasks render with title, host app, span duration, model duration, and request count.
- Verify clicking sort/window buttons invokes `onChangeSort` / `onChangeWindow`.
- Verify clicking a task row invokes `onSelectTask` with that task.

- [ ] **Step 7: Run Vitest unit tests**

Run: `pnpm --dir ui test`
Expected: PASS (all existing + new UI tests green)

- [ ] **Step 8: Commit**

```bash
git add ui/src/types.ts ui/src/api/client.ts ui/src/utils/format.ts ui/src/components/LiveRequestBar.tsx ui/src/components/TerminalTaskBoard.tsx ui/src/pages/LivePage.tsx ui/src/__tests__/LiveRequestBar.test.tsx ui/src/__tests__/TerminalTaskBoard.test.tsx
git commit -m "feat(ui): add terminal attribution to LiveRequestBar and TerminalTaskBoard on LivePage"
```

---

### Task 9: `LogsPage` Enhancements, `App.tsx` Drill-Down Wiring, and Full Verification

**Files:**
- Modify: `ui/src/pages/LogsPage.tsx`
- Modify: `ui/src/App.tsx`
- Create: `ui/src/__tests__/LogsPage.test.tsx`

- [ ] **Step 1: Upgrade `ui/src/pages/LogsPage.tsx`**

1. Extend `LogsPageProps`:
```ts
export interface LogsPageProps {
  api: FireflyApiClient;
  sites: SitePublicView[];
  onNotify: NotifyFn;
  terminalDrilldown?: LogsTerminalDrilldown | null;
  onClearTerminalDrilldown?: () => void;
}
```
2. Add state for:
   - `viewMode`: `"requests" | "tasks"` (default `"requests"`)
   - `clientFilter: string` (fuzzy search on `client_title` / `client_app` / `client_cwd`)
   - `sortOrder`: `"created_desc" | "duration_desc"` (default `"created_desc"`)
   - `activeDrilldown: LogsTerminalDrilldown | null` (synced from `terminalDrilldown` prop whenever it changes; switching to `"requests"` view when a new drilldown arrives)
   - `summaryTasks: TerminalTaskSummary[]`, `summaryLoading: boolean`, `summaryWindow: TerminalTaskWindow` (default `"today"`), `summarySort: TerminalTaskSort` (default `"span_desc"`)
3. Update `fetchLogs` to pass:
   - `terminal_key: activeDrilldown?.terminalKey`
   - `since: activeDrilldown?.since`
   - `until: activeDrilldown?.until`
   - `client: clientFilter.trim() || undefined`
   - `sort: sortOrder`
4. Add `fetchSummaryTasks` (invoked when `viewMode === "tasks"` or when `summaryWindow` / `summarySort` changes) calling `api.getTerminalTasks({ window: summaryWindow, sort: summarySort, limit: 100 })`.
5. Update header & filter bar:
   - Add view segmented switch: `请求明细` / `终端任务汇总`
   - When `activeDrilldown` is set, display a dismissible chip: `终端: {activeDrilldown.label} ×` (clicking `×` clears `activeDrilldown` and calls `onClearTerminalDrilldown?.()`).
   - Add client keyword input (`placeholder="终端标题 / 宿主 / 目录"`).
   - Add sort segmented toggle (`最新优先` / `耗时最长`).
6. When `viewMode === "tasks"`, render `<TerminalTaskBoard allowedWindows={["today", "24h", "7d"]} ... onSelectTask={(task) => { setActiveDrilldown({ terminalKey: task.terminal_key, label: task.client_title, since: task.started_at, until: task.is_active ? undefined : task.last_active_at }); setViewMode("requests"); }} />`.
7. In the request table (`viewMode === "requests"`):
   - In the path/session cell, display `row.client_title || row.session_title` with `<Terminal className="h-3 w-3" />` and an inline `row.client_app` badge when present.
   - In the duration cell, apply `durationHighlightClass(row.duration_ms)`.
8. In the Trace drawer, add a 「来源终端」 card whenever any of `client_title`, `client_app`, `client_cwd`, `client_pid`, `terminal_key` is present:
   - Terminal title (`client_title`)
   - Host app (`client_app`) + PID (`client_pid`)
   - Full working directory (`client_cwd`)
   - Preserve the existing `会话标题 / Session ID` card right beneath it.

- [ ] **Step 2: Wire terminal task polling & drill-down navigation in `ui/src/App.tsx`**

1. Add state:
   - `terminalTasks: TerminalTaskSummary[]`
   - `terminalTasksLoading: boolean`
   - `terminalWindow: TerminalTaskWindow` (default `"today"`)
   - `terminalSort: TerminalTaskSort` (default `"span_desc"`)
   - `logsDrilldown: LogsTerminalDrilldown | null`
2. Add `refreshTerminalTasks` callback calling `api.getTerminalTasks({ window: terminalWindow, sort: terminalSort, limit: 30 })`, invoked:
   - Inside `refreshOverview()`
   - Whenever `terminalWindow` or `terminalSort` changes
   - Inside a debounced (300ms) trigger on SSE `started` / `finished` events
   - Inside the existing 5-second `live` tab interval alongside `refreshMetrics()`
3. Add `handleInspectTerminalTask(task: TerminalTaskSummary)`:
   ```ts
   const handleInspectTerminalTask = useCallback((task: TerminalTaskSummary) => {
     setLogsDrilldown({
       terminalKey: task.terminal_key,
       label: task.client_title,
       since: task.started_at,
       until: task.is_active ? undefined : task.last_active_at,
     });
     setActiveTab("logs");
   }, []);
   ```
4. Pass the new props into `<LivePage ... />` and `<LogsPage ... />`.

- [ ] **Step 3: Write Vitest tests in `ui/src/__tests__/LogsPage.test.tsx`**

Test:
- Rendering with `terminalDrilldown` displays the dismissible terminal pill and passes `terminal_key` + `since` to `api.queryLogs`.
- Toggling sort to `耗时最长` invokes `api.queryLogs` with `sort: "duration_desc"`.
- Switching to `终端任务汇总` invokes `api.getTerminalTasks`, and clicking a task row switches back to `请求明细` with the terminal filter applied.

- [ ] **Step 4: Run full project test & build verification**

Run:
1. `cargo test --workspace`
2. `cargo test --manifest-path src-tauri/Cargo.toml`
3. `pnpm --dir ui test`
4. `pnpm --dir ui build`

Expected: All Rust workspace tests, Tauri tests, Vitest UI tests, and TypeScript/Vite production build pass with zero errors.

- [ ] **Step 5: Commit**

```bash
git add ui/src/pages/LogsPage.tsx ui/src/App.tsx ui/src/__tests__/LogsPage.test.tsx
git commit -m "feat(ui): add terminal drill-down, duration sorting, and task summary view to LogsPage"
```

