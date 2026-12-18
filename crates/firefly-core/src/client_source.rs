//! Local client/terminal source attribution for proxied requests.
//!
//! Maps loopback TCP peer addresses (or an explicit `X-Firefly-Terminal` header)
//! to a normalized [`ClientSource`] carrying a stable `terminal_key`, cleaned display
//! title, host terminal/app name, working directory, and PID.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
#[cfg(not(windows))]
use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};

/// Optional HTTP header allowing non-loopback or containerized clients (e.g. WSL2 / Docker)
/// to explicitly declare their terminal/task label. Stripped before forwarding upstream.
pub const TERMINAL_HEADER_NAME: &str = "x-firefly-terminal";

/// Hidden CLI flag used to run the detached Windows console-title helper subprocess.
pub const CONSOLE_TITLE_WORKER_ARG: &str = "--internal-console-title-worker";

/// Maximum Unicode scalar characters retained in a normalized display title.
const MAX_TITLE_CHARS: usize = 120;

const SOCKET_PID_CACHE_TTL: Duration = Duration::from_secs(30);
const SOCKET_PID_CACHE_CAP: usize = 256;
const PID_META_CACHE_TTL: Duration = Duration::from_secs(30);
const PID_META_CACHE_CAP: usize = 256;
const MAX_ANCESTRY_DEPTH: usize = 8;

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
    ///
    /// Note: OS-backed implementations (such as [`SystemClientSourceResolver`]) perform
    /// synchronous OS/IPC lookups, so callers in async contexts should invoke this inside
    /// `tokio::task::spawn_blocking`.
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

    while let Some(first) = slice.chars().next() {
        if is_spinner_or_status_prefix(first) {
            let rest = slice[first.len_utf8()..].trim_start();
            // Only strip if followed by remaining text; strings containing only spinner chars normalize to empty.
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
        if let Some(rest) = strip_prefix_case_insensitive(trimmed, prefix) {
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

fn strip_prefix_case_insensitive<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    let mut split_idx = 0usize;
    let mut s_chars = s.chars();
    for p_ch in prefix.chars() {
        let s_ch = s_chars.next()?;
        if !s_ch.to_lowercase().eq(p_ch.to_lowercase()) {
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
    let stem = exe_name
        .trim()
        .trim_end_matches(['\\', '/'])
        .rsplit(['\\', '/'])
        .next()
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
    if trimmed.len() > 4 && trimmed.as_bytes()[trimmed.len() - 4..].eq_ignore_ascii_case(b".exe") {
        trimmed[..trimmed.len() - 4].to_string()
    } else {
        trimmed.to_string()
    }
}

/// Selects the final `(client_title, client_title_is_explicit)` using the 4-tier fallback chain:
/// 1. Explicit console/terminal title (ConPTY / tmux)
/// 2. Explicit ancestor window title (excluding Windows Terminal main window)
/// 3. `host_app · short_cwd` or `short_cwd`
/// 4. Cleaned client process name (or `host_app` or `"local-client"`)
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

    let host_app = host_app.map(str::trim).filter(|s| !s.is_empty());
    let short_dir = cwd.and_then(short_cwd_name);
    if let (Some(app), Some(dir)) = (host_app, short_dir.as_deref()) {
        return (
            truncate_chars(&format!("{app} · {dir}"), MAX_TITLE_CHARS),
            false,
        );
    }
    if let Some(dir) = short_dir {
        return (truncate_chars(&dir, MAX_TITLE_CHARS), false);
    }
    if let Some(proc_name) = process_name
        .map(clean_process_name)
        .filter(|s| !s.is_empty())
    {
        return (truncate_chars(&proc_name, MAX_TITLE_CHARS), false);
    }
    if let Some(app) = host_app {
        return (truncate_chars(app, MAX_TITLE_CHARS), false);
    }

    ("local-client".to_string(), false)
}

/// Call at the very beginning of `main()` in both `firefly-cli` and `firefly-desktop`.
///
/// When launched with `--internal-console-title-worker`, runs the lightweight detached
/// worker loop (no Tokio, no Tauri, no console attached) and returns `true` so the caller
/// exits immediately. Otherwise returns `false`.
pub fn maybe_run_console_title_worker() -> bool {
    let mut args = std::env::args_os();
    args.next();
    if !matches!((args.next(), args.next()), (Some(a), None) if a == CONSOLE_TITLE_WORKER_ARG) {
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

#[derive(Debug, Clone)]
struct CachedPidMeta {
    start_time: u64,
    process_name: Option<String>,
    host_app: Option<String>,
    cwd: Option<String>,
    /// Ancestry PIDs from depth 0 upwards, excluding `WindowsTerminal.exe` for window-title lookup.
    #[cfg_attr(not(windows), allow(dead_code))]
    chain_pids: Vec<u32>,
    cached_at: Instant,
}

/// Production local client-source resolver using OS TCP tables, local process ancestry,
/// and (on Windows) an isolated detached worker for per-tab ConPTY console titles.
pub struct SystemClientSourceResolver {
    socket_cache: Mutex<HashMap<(SocketAddr, SocketAddr), CachedPidEntry>>,
    pid_meta_cache: Mutex<HashMap<u32, CachedPidMeta>>,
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
        #[cfg(windows)]
        let title_worker = {
            let worker = win32::WindowsConsoleTitleClient::new();
            worker.ensure_worker_spawning();
            worker
        };

        Self {
            socket_cache: Mutex::new(HashMap::new()),
            pid_meta_cache: Mutex::new(HashMap::new()),
            #[cfg(windows)]
            title_worker,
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

    fn lookup_pid_meta(&self, pid: u32) -> CachedPidMeta {
        {
            let mut guard = self
                .pid_meta_cache
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            if let Some(entry) = guard.get(&pid) {
                if entry.cached_at.elapsed() <= PID_META_CACHE_TTL {
                    return entry.clone();
                }
                guard.remove(&pid);
            }
        }

        let (meta, found) = fetch_pid_metadata(pid);

        if found {
            let mut guard = self
                .pid_meta_cache
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            if guard.len() >= PID_META_CACHE_CAP {
                guard.retain(|_, v| v.cached_at.elapsed() <= PID_META_CACHE_TTL);
                if guard.len() >= PID_META_CACHE_CAP {
                    guard.clear();
                }
            }
            guard.insert(pid, meta.clone());
        }

        meta
    }

    fn resolve_pid_metadata(&self, pid: u32) -> ClientSource {
        let meta = self.lookup_pid_meta(pid);

        let effective_app = meta.host_app.clone().or_else(|| {
            meta.process_name
                .as_deref()
                .map(clean_process_name)
                .filter(|s| !s.is_empty())
        });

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
                win32::lookup_ancestor_window_title(&meta.chain_pids)
            };
            (ct, wt)
        };

        #[cfg(not(windows))]
        let (console_title, window_title): (Option<String>, Option<String>) = (None, None);

        let (client_title, client_title_is_explicit) = select_display_title(
            console_title.as_deref(),
            window_title.as_deref(),
            effective_app.as_deref(),
            meta.cwd.as_deref(),
            meta.process_name.as_deref(),
        );

        let terminal_key = format!("pid:{pid}:{}", meta.start_time);

        ClientSource {
            terminal_key,
            client_title,
            client_title_is_explicit,
            client_app: effective_app,
            client_cwd: meta.cwd,
            client_pid: Some(pid),
        }
    }
}

#[cfg(windows)]
fn fetch_pid_metadata(pid: u32) -> (CachedPidMeta, bool) {
    let ancestry = win32::snapshot_process_ancestry(pid, MAX_ANCESTRY_DEPTH);
    let mut chain_pids: Vec<u32> = Vec::with_capacity(ancestry.len());
    let mut process_name: Option<String> = None;
    let mut host_app: Option<String> = None;

    for (depth, (cur_pid, name_str)) in ancestry.into_iter().enumerate() {
        if depth == 0 {
            process_name = Some(name_str.clone());
        }

        if host_app.is_none()
            && let Some(canonical) = canonical_host_app_name(&name_str)
        {
            host_app = Some(canonical.to_string());
        }

        // Exclude WindowsTerminal.exe from window-title lookup candidates so background tabs
        // are never mislabeled with the active tab title.
        if !name_str.eq_ignore_ascii_case("windowsterminal.exe") {
            chain_pids.push(cur_pid);
        }
    }

    let found = process_name.is_some();
    let (start_time, cwd) = if found {
        win32::query_process_start_time_and_cwd(pid)
    } else {
        (0, None)
    };

    (
        CachedPidMeta {
            start_time,
            process_name,
            host_app,
            cwd,
            chain_pids,
            cached_at: Instant::now(),
        },
        found,
    )
}

#[cfg(not(windows))]
fn fetch_pid_metadata(pid: u32) -> (CachedPidMeta, bool) {
    let mut sys = System::new();
    // Single snapshot of all processes for in-memory parent walking without opening every PEB/cwd.
    sys.refresh_processes_specifics(ProcessesToUpdate::All, false, ProcessRefreshKind::nothing());

    let mut chain_pids: Vec<u32> = Vec::with_capacity(MAX_ANCESTRY_DEPTH);
    let mut current = Some(Pid::from_u32(pid));
    let mut process_name: Option<String> = None;
    let mut start_time: u64 = 0;
    let mut host_app: Option<String> = None;

    for depth in 0..MAX_ANCESTRY_DEPTH {
        let Some(cur_pid) = current else {
            break;
        };
        let Some(proc_info) = sys.process(cur_pid) else {
            break;
        };

        let name_str = proc_info.name().to_string_lossy().to_string();

        if depth == 0 {
            process_name = Some(name_str.clone());
            start_time = proc_info.start_time();
        }

        if host_app.is_none()
            && let Some(canonical) = canonical_host_app_name(&name_str)
        {
            host_app = Some(canonical.to_string());
        }

        // Exclude WindowsTerminal.exe from window-title lookup candidates so background tabs
        // are never mislabeled with the active tab title.
        if !name_str.eq_ignore_ascii_case("windowsterminal.exe") {
            chain_pids.push(cur_pid.as_u32());
        }

        current = proc_info.parent().filter(|p| *p != cur_pid);
    }

    let found = process_name.is_some();
    let mut cwd: Option<String> = None;
    if found {
        let target_pid = Pid::from_u32(pid);
        sys.refresh_processes_specifics(
            ProcessesToUpdate::Some(&[target_pid]),
            false,
            ProcessRefreshKind::nothing().with_cwd(UpdateKind::Always),
        );
        if let Some(proc_info) = sys.process(target_pid)
            && proc_info.start_time() == start_time
        {
            cwd = proc_info.cwd().map(|p| p.to_string_lossy().to_string());
        }
    }

    (
        CachedPidMeta {
            start_time,
            process_name,
            host_app,
            cwd,
            chain_pids,
            cached_at: Instant::now(),
        },
        found,
    )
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

#[cfg(windows)]
mod win32 {
    use std::collections::{HashMap, HashSet};
    use std::ffi::c_void;
    use std::io::{BufRead, BufReader, Write};
    use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
    use std::os::windows::process::CommandExt;
    use std::process::{Child, ChildStdin, Command, Stdio};
    use std::sync::{Arc, Mutex, mpsc};
    use std::time::{Duration, Instant};

    use serde::{Deserialize, Serialize};

    use super::CONSOLE_TITLE_WORKER_ARG;

    const AF_INET: u32 = 2;
    const AF_INET6: u32 = 23;
    const TCP_TABLE_OWNER_PID_CONNECTIONS: u32 = 4;
    const ERROR_INSUFFICIENT_BUFFER: u32 = 122;
    const DETACHED_PROCESS: u32 = 0x0000_0008;
    const TH32CS_SNAPPROCESS: u32 = 0x0000_0002;
    const INVALID_HANDLE_VALUE: *mut c_void = -1isize as *mut c_void;
    const PROCESS_QUERY_INFORMATION: u32 = 0x0400;
    const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
    const PROCESS_VM_READ: u32 = 0x0010;
    const PROCESS_BASIC_INFORMATION_CLASS: u32 = 0;
    const PROCESS_WOW64_INFORMATION_CLASS: u32 = 26;
    const WINDOWS_TO_UNIX_EPOCH_SECS: u64 = 11_644_473_600;
    const WORKER_READY_LINE: &str = r#"{"ready":true}"#;
    const WORKER_STARTUP_TIMEOUT: Duration = Duration::from_millis(800);
    const WORKER_QUERY_TIMEOUT: Duration = Duration::from_millis(100);
    const WORKER_RESPAWN_COOLDOWN: Duration = Duration::from_secs(2);

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct FileTime {
        dw_low_date_time: u32,
        dw_high_date_time: u32,
    }

    #[repr(C)]
    struct ProcessBasicInformation {
        exit_status: i32,
        peb_base_address: *mut c_void,
        affinity_mask: usize,
        base_priority: i32,
        unique_process_id: usize,
        inherited_from_unique_process_id: usize,
    }

    #[repr(C)]
    struct PebHeader {
        inherited_address_space: u8,
        read_image_file_exec_options: u8,
        being_debugged: u8,
        bit_field: u8,
        mutant: *mut c_void,
        image_base_address: *mut c_void,
        ldr: *mut c_void,
        process_parameters: *mut c_void,
    }

    #[repr(C)]
    struct UnicodeString {
        length: u16,
        maximum_length: u16,
        buffer: *mut u16,
    }

    #[repr(C)]
    struct RtlUserProcessParametersHeader {
        maximum_length: u32,
        length: u32,
        flags: u32,
        debug_flags: u32,
        console_handle: *mut c_void,
        console_flags: u32,
        standard_input: *mut c_void,
        standard_output: *mut c_void,
        standard_error: *mut c_void,
        current_directory_dos_path: UnicodeString,
    }

    #[repr(C)]
    struct Peb32Header {
        inherited_address_space: u8,
        read_image_file_exec_options: u8,
        being_debugged: u8,
        bit_field: u8,
        mutant: u32,
        image_base_address: u32,
        ldr: u32,
        process_parameters: u32,
    }

    #[repr(C)]
    struct UnicodeString32 {
        length: u16,
        maximum_length: u16,
        buffer: u32,
    }

    #[repr(C)]
    struct RtlUserProcessParameters32Header {
        maximum_length: u32,
        length: u32,
        flags: u32,
        debug_flags: u32,
        console_handle: u32,
        console_flags: u32,
        standard_input: u32,
        standard_output: u32,
        standard_error: u32,
        current_directory_dos_path: UnicodeString32,
    }

    #[repr(C)]
    struct ProcessEntry32W {
        dw_size: u32,
        cnt_usage: u32,
        th32_process_id: u32,
        th32_default_heap_id: usize,
        th32_module_id: u32,
        cnt_threads: u32,
        th32_parent_process_id: u32,
        pc_pri_class_base: i32,
        dw_flags: u32,
        sz_exe_file: [u16; 260],
    }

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
        fn CreateToolhelp32Snapshot(dw_flags: u32, th32_process_id: u32) -> *mut c_void;
        fn Process32FirstW(h_snapshot: *mut c_void, lppe: *mut ProcessEntry32W) -> i32;
        fn Process32NextW(h_snapshot: *mut c_void, lppe: *mut ProcessEntry32W) -> i32;
        fn OpenProcess(dw_desired_access: u32, b_inherit_handle: i32, dw_process_id: u32) -> *mut c_void;
        fn GetProcessTimes(
            h_process: *mut c_void,
            lp_creation_time: *mut FileTime,
            lp_exit_time: *mut FileTime,
            lp_kernel_time: *mut FileTime,
            lp_user_time: *mut FileTime,
        ) -> i32;
        fn ReadProcessMemory(
            h_process: *mut c_void,
            lp_base_address: *const c_void,
            lp_buffer: *mut c_void,
            n_size: usize,
            lp_number_of_bytes_read: *mut usize,
        ) -> i32;
        fn CloseHandle(h_object: *mut c_void) -> i32;
    }

    #[link(name = "ntdll")]
    unsafe extern "system" {
        fn NtQueryInformationProcess(
            process_handle: *mut c_void,
            process_information_class: u32,
            process_information: *mut c_void,
            process_information_length: u32,
            return_length: *mut u32,
        ) -> i32;
    }

    struct HandleGuard(*mut c_void);

    impl Drop for HandleGuard {
        fn drop(&mut self) {
            if !self.0.is_null() && self.0 != INVALID_HANDLE_VALUE {
                unsafe {
                    let _ = CloseHandle(self.0);
                }
            }
        }
    }

    unsafe fn read_remote_struct<T>(handle: *mut c_void, addr: *const c_void) -> Option<T> {
        if addr.is_null() {
            return None;
        }
        let mut out = std::mem::MaybeUninit::<T>::uninit();
        let mut read_bytes: usize = 0;
        let ok = unsafe {
            ReadProcessMemory(
                handle,
                addr,
                out.as_mut_ptr().cast::<c_void>(),
                std::mem::size_of::<T>(),
                &mut read_bytes,
            )
        };
        if ok != 0 && read_bytes == std::mem::size_of::<T>() {
            Some(unsafe { out.assume_init() })
        } else {
            None
        }
    }

    unsafe fn read_remote_utf16(
        handle: *mut c_void,
        addr: *const c_void,
        byte_len: u16,
    ) -> Option<String> {
        if addr.is_null() || byte_len == 0 || !byte_len.is_multiple_of(2) {
            return None;
        }
        let u16_len = (byte_len as usize) / 2;
        let mut buf = vec![0u16; u16_len];
        let mut read_bytes: usize = 0;
        let ok = unsafe {
            ReadProcessMemory(
                handle,
                addr,
                buf.as_mut_ptr().cast::<c_void>(),
                byte_len as usize,
                &mut read_bytes,
            )
        };
        if ok == 0 || read_bytes < 2 {
            return None;
        }
        let valid_u16s = (read_bytes / 2).min(buf.len());
        let slice = &buf[..valid_u16s];
        let nul_pos = slice.iter().position(|&c| c == 0).unwrap_or(slice.len());
        let decoded = String::from_utf16_lossy(&slice[..nul_pos]);
        if decoded.is_empty() {
            None
        } else {
            Some(decoded)
        }
    }

    unsafe fn read_process_cwd(handle: *mut c_void) -> Option<String> {
        let mut wow64_peb: *mut c_void = std::ptr::null_mut();
        let wow_status = unsafe {
            NtQueryInformationProcess(
                handle,
                PROCESS_WOW64_INFORMATION_CLASS,
                (&mut wow64_peb as *mut *mut c_void).cast::<c_void>(),
                std::mem::size_of::<*mut c_void>() as u32,
                std::ptr::null_mut(),
            )
        };
        if wow_status >= 0 && !wow64_peb.is_null() {
            let peb32: Peb32Header = unsafe { read_remote_struct(handle, wow64_peb)? };
            if peb32.process_parameters == 0 {
                return None;
            }
            let params32: RtlUserProcessParameters32Header = unsafe {
                read_remote_struct(handle, peb32.process_parameters as usize as *const c_void)?
            };
            let dos_path = params32.current_directory_dos_path;
            return unsafe {
                read_remote_utf16(
                    handle,
                    dos_path.buffer as usize as *const c_void,
                    dos_path.length,
                )
            };
        }

        let mut pbi = std::mem::MaybeUninit::<ProcessBasicInformation>::zeroed();
        let pbi_status = unsafe {
            NtQueryInformationProcess(
                handle,
                PROCESS_BASIC_INFORMATION_CLASS,
                pbi.as_mut_ptr().cast::<c_void>(),
                std::mem::size_of::<ProcessBasicInformation>() as u32,
                std::ptr::null_mut(),
            )
        };
        if pbi_status < 0 {
            return None;
        }
        let pbi = unsafe { pbi.assume_init() };
        let peb: PebHeader = unsafe { read_remote_struct(handle, pbi.peb_base_address)? };
        let params: RtlUserProcessParametersHeader =
            unsafe { read_remote_struct(handle, peb.process_parameters)? };
        let dos_path = params.current_directory_dos_path;
        unsafe { read_remote_utf16(handle, dos_path.buffer.cast::<c_void>(), dos_path.length) }
    }

    /// Directly queries `start_time` (Unix seconds) and working directory for a single PID
    /// without enumerating system processes or spawning thread pools.
    pub fn query_process_start_time_and_cwd(pid: u32) -> (u64, Option<String>) {
        if pid == 0 {
            return (0, None);
        }
        let (handle, can_read_vm) = unsafe {
            let h = OpenProcess(PROCESS_QUERY_INFORMATION | PROCESS_VM_READ, 0, pid);
            if !h.is_null() {
                (h, true)
            } else {
                (OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid), false)
            }
        };
        if handle.is_null() || handle == INVALID_HANDLE_VALUE {
            return (0, None);
        }
        let _guard = HandleGuard(handle);

        let mut creation = FileTime::default();
        let mut exit = FileTime::default();
        let mut kernel = FileTime::default();
        let mut user = FileTime::default();
        let start_time = if unsafe {
            GetProcessTimes(handle, &mut creation, &mut exit, &mut kernel, &mut user)
        } != 0
        {
            let ticks =
                ((creation.dw_high_date_time as u64) << 32) | (creation.dw_low_date_time as u64);
            (ticks / 10_000_000).saturating_sub(WINDOWS_TO_UNIX_EPOCH_SECS)
        } else {
            0
        };

        let cwd = if can_read_vm {
            unsafe { read_process_cwd(handle) }
        } else {
            None
        };

        (start_time, cwd)
    }

    /// Takes a fast kernel snapshot of process parent links via `CreateToolhelp32Snapshot`
    /// without opening unrelated processes, and walks from `target_pid` up to `max_depth` ancestors.
    /// Returns `(pid, exe_name)` pairs ordered `[target, parent, grandparent, ...]`.
    pub fn snapshot_process_ancestry(target_pid: u32, max_depth: usize) -> Vec<(u32, String)> {
        if target_pid == 0 || max_depth == 0 {
            return Vec::new();
        }
        let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
        if snapshot.is_null() || snapshot == INVALID_HANDLE_VALUE {
            return Vec::new();
        }
        let _guard = HandleGuard(snapshot);

        let entry_size = std::mem::size_of::<ProcessEntry32W>() as u32;
        let mut entry = ProcessEntry32W {
            dw_size: entry_size,
            cnt_usage: 0,
            th32_process_id: 0,
            th32_default_heap_id: 0,
            th32_module_id: 0,
            cnt_threads: 0,
            th32_parent_process_id: 0,
            pc_pri_class_base: 0,
            dw_flags: 0,
            sz_exe_file: [0; 260],
        };

        let mut map: HashMap<u32, (u32, String)> = HashMap::new();
        if unsafe { Process32FirstW(snapshot, &mut entry) } != 0 {
            loop {
                let nul_pos = entry
                    .sz_exe_file
                    .iter()
                    .position(|&c| c == 0)
                    .unwrap_or(entry.sz_exe_file.len());
                let exe_name = String::from_utf16_lossy(&entry.sz_exe_file[..nul_pos]);
                map.insert(
                    entry.th32_process_id,
                    (entry.th32_parent_process_id, exe_name),
                );

                entry.dw_size = entry_size;
                if unsafe { Process32NextW(snapshot, &mut entry) } == 0 {
                    break;
                }
            }
        }

        let mut ancestry = Vec::with_capacity(max_depth);
        let mut visited = HashSet::with_capacity(max_depth);
        let mut current = target_pid;
        for _ in 0..max_depth {
            if !visited.insert(current) {
                break;
            }
            let Some((parent_pid, exe_name)) = map.get(&current) else {
                break;
            };
            ancestry.push((current, exe_name.clone()));
            if *parent_pid == 0 || *parent_pid == current {
                break;
            }
            current = *parent_pid;
        }

        ancestry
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

        for _ in 0..2 {
            // Add slack in case connections were added between calls.
            let mut buf = vec![0u8; (size as usize).saturating_add(4096)];
            let mut actual_size = u32::try_from(buf.len()).ok()?;
            let res = unsafe {
                GetExtendedTcpTable(
                    buf.as_mut_ptr().cast::<c_void>(),
                    &mut actual_size,
                    0,
                    af,
                    TCP_TABLE_OWNER_PID_CONNECTIONS,
                    0,
                )
            };
            if res == 0 {
                return Some(buf);
            }
            if res == ERROR_INSUFFICIENT_BUFFER && actual_size > 0 {
                size = actual_size;
                continue;
            }
            return None;
        }
        None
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
            if offset.checked_add(row_size).is_none_or(|end| end > buf.len()) {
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
            if offset.checked_add(row_size).is_none_or(|end| end > buf.len()) {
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
        if writeln!(stdout, "{WORKER_READY_LINE}").is_err() || stdout.flush().is_err() {
            return;
        }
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
                    if let Ok(json) = serde_json::to_string(&resp)
                        && (writeln!(stdout, "{json}").is_err() || stdout.flush().is_err())
                    {
                        break;
                    }
                }
            }
        }
    }

    fn read_console_title_for_pid(pid: u32) -> Option<String> {
        if pid == 0 || pid == u32::MAX {
            return None;
        }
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

    enum WorkerEvent {
        Ready,
        Response(Option<String>),
        InvalidStartup,
    }

    enum SpawnOutcome {
        Ready(ActiveWorker),
        TemporaryFailure,
        PermanentDisable,
    }

    struct ActiveWorker {
        child: Child,
        stdin: ChildStdin,
        resp_rx: mpsc::Receiver<WorkerEvent>,
    }

    impl Drop for ActiveWorker {
        fn drop(&mut self) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }

    struct WorkerSlot {
        worker: Option<ActiveWorker>,
        spawning: bool,
        last_spawn_failure: Option<Instant>,
        permanently_disabled: bool,
    }

    pub struct WindowsConsoleTitleClient {
        slot: Arc<Mutex<WorkerSlot>>,
    }

    impl Drop for WindowsConsoleTitleClient {
        fn drop(&mut self) {
            let worker = {
                let mut guard = self
                    .slot
                    .lock()
                    .unwrap_or_else(|poison| poison.into_inner());
                guard.permanently_disabled = true;
                guard.worker.take()
            };
            drop(worker);
        }
    }

    impl WindowsConsoleTitleClient {
        pub fn new() -> Self {
            Self {
                slot: Arc::new(Mutex::new(WorkerSlot {
                    worker: None,
                    spawning: false,
                    last_spawn_failure: None,
                    permanently_disabled: false,
                })),
            }
        }

        /// Triggers non-blocking background startup of the console-title worker if it is not
        /// already running, currently spawning, permanently disabled, or in respawn cooldown.
        pub fn ensure_worker_spawning(&self) {
            let mut guard = self
                .slot
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            self.maybe_spawn_locked(&mut guard);
        }

        fn maybe_spawn_locked(&self, guard: &mut WorkerSlot) {
            if guard.permanently_disabled || guard.spawning || guard.worker.is_some() {
                return;
            }
            if let Some(last_fail) = guard.last_spawn_failure
                && last_fail.elapsed() < WORKER_RESPAWN_COOLDOWN
            {
                return;
            }

            guard.spawning = true;
            let weak_slot = Arc::downgrade(&self.slot);
            let spawn_res = std::thread::Builder::new()
                .name("firefly-console-title-spawner".to_string())
                .spawn(move || {
                    let outcome = spawn_worker();
                    // If the client was already dropped, `upgrade()` returns `None` and any
                    // freshly spawned `ActiveWorker` in `outcome` is dropped immediately.
                    if let Some(slot_arc) = weak_slot.upgrade() {
                        let mut guard = slot_arc
                            .lock()
                            .unwrap_or_else(|poison| poison.into_inner());
                        guard.spawning = false;
                        if guard.permanently_disabled {
                            return;
                        }
                        match outcome {
                            SpawnOutcome::Ready(w) => {
                                guard.worker = Some(w);
                                guard.last_spawn_failure = None;
                            }
                            SpawnOutcome::TemporaryFailure => {
                                guard.last_spawn_failure = Some(Instant::now());
                            }
                            SpawnOutcome::PermanentDisable => {
                                guard.permanently_disabled = true;
                            }
                        }
                    }
                });

            if spawn_res.is_err() {
                guard.spawning = false;
                guard.last_spawn_failure = Some(Instant::now());
            }
        }

        pub fn query_title(&self, pid: u32) -> Option<String> {
            let mut guard = self
                .slot
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());

            if guard.permanently_disabled {
                return None;
            }

            if guard.worker.is_none() {
                self.maybe_spawn_locked(&mut guard);
                return None;
            }

            let worker = guard.worker.as_mut()?;
            if writeln!(worker.stdin, "{pid}").is_err() || worker.stdin.flush().is_err() {
                let failed = guard.worker.take();
                guard.last_spawn_failure = Some(Instant::now());
                drop(guard);
                drop(failed);
                return None;
            }

            match worker.resp_rx.recv_timeout(WORKER_QUERY_TIMEOUT) {
                Ok(WorkerEvent::Response(title)) => title,
                _ => {
                    let failed = guard.worker.take();
                    guard.last_spawn_failure = Some(Instant::now());
                    drop(guard);
                    drop(failed);
                    None
                }
            }
        }
    }

    fn spawn_worker() -> SpawnOutcome {
        let Ok(exe) = std::env::current_exe() else {
            return SpawnOutcome::TemporaryFailure;
        };
        let Ok(mut child) = Command::new(exe)
            .arg(CONSOLE_TITLE_WORKER_ARG)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .creation_flags(DETACHED_PROCESS)
            .spawn()
        else {
            return SpawnOutcome::TemporaryFailure;
        };

        let Some(stdin) = child.stdin.take() else {
            let _ = child.kill();
            let _ = child.wait();
            return SpawnOutcome::TemporaryFailure;
        };
        let Some(stdout) = child.stdout.take() else {
            let _ = child.kill();
            let _ = child.wait();
            return SpawnOutcome::TemporaryFailure;
        };
        let (tx, rx) = mpsc::channel::<WorkerEvent>();

        let spawned = std::thread::Builder::new()
            .name("firefly-console-title-reader".to_string())
            .spawn(move || {
                let mut reader = BufReader::new(stdout);
                let mut line = String::new();

                // First line must be the explicit readiness marker.
                match reader.read_line(&mut line) {
                    Ok(0) | Err(_) => return,
                    Ok(_) => {
                        if line.trim() != WORKER_READY_LINE {
                            let _ = tx.send(WorkerEvent::InvalidStartup);
                            return;
                        }
                        if tx.send(WorkerEvent::Ready).is_err() {
                            return;
                        }
                    }
                }

                loop {
                    line.clear();
                    match reader.read_line(&mut line) {
                        Ok(0) | Err(_) => break,
                        Ok(_) => {
                            let parsed = serde_json::from_str::<WorkerResponse>(line.trim()).ok();
                            let title = parsed.and_then(|r| if r.ok { r.title } else { None });
                            if tx.send(WorkerEvent::Response(title)).is_err() {
                                break;
                            }
                        }
                    }
                }
            });

        if spawned.is_err() {
            let _ = child.kill();
            let _ = child.wait();
            return SpawnOutcome::TemporaryFailure;
        }

        let worker = ActiveWorker {
            child,
            stdin,
            resp_rx: rx,
        };

        match worker.resp_rx.recv_timeout(WORKER_STARTUP_TIMEOUT) {
            Ok(WorkerEvent::Ready) => SpawnOutcome::Ready(worker),
            Ok(WorkerEvent::InvalidStartup | WorkerEvent::Response(_))
            | Err(mpsc::RecvTimeoutError::Disconnected) => SpawnOutcome::PermanentDisable,
            Err(mpsc::RecvTimeoutError::Timeout) => SpawnOutcome::TemporaryFailure,
        }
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

    /// Queries visible top-level window titles along `chain_pids` (which already excludes
    /// `WindowsTerminal.exe` so background tabs are never mislabeled with the active tab title).
    pub fn lookup_ancestor_window_title(chain_pids: &[u32]) -> Option<String> {
        if chain_pids.is_empty() {
            return None;
        }
        let mut search = EnumWindowSearch {
            target_pids: chain_pids.to_vec(),
            best_depth: usize::MAX,
            best_title: None,
        };
        unsafe {
            EnumWindows(
                enum_window_callback,
                (&mut search as *mut EnumWindowSearch) as isize,
            );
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
        let peer_hex = format!(
            "{:08X}:{:04X}",
            u32::from_ne_bytes(peer_ip.octets()),
            peer_port
        );
        let local_hex = format!(
            "{:08X}:{:04X}",
            u32::from_ne_bytes(local_ip.octets()),
            local_port
        );
        match_proc_net_table(
            &content,
            &peer_hex,
            &local_hex,
            local_ip.is_unspecified(),
            local_port,
        )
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
        match_proc_net_table(
            &content,
            &peer_hex,
            &local_hex,
            local_ip.is_unspecified(),
            local_port,
        )
    }

    fn match_proc_net_table(
        content: &str,
        peer_hex: &str,
        local_hex: &str,
        local_is_unspecified: bool,
        local_port: u16,
    ) -> Option<u64> {
        let local_port_suffix = format!(":{local_port:04X}");
        for line in content.lines().skip(1) {
            let cols: Vec<&str> = line.split_whitespace().collect();
            if cols.len() < 10 {
                continue;
            }
            let remote_matches = if local_is_unspecified {
                let remote_bytes = cols[2].as_bytes();
                let suffix_bytes = local_port_suffix.as_bytes();
                remote_bytes.len() >= suffix_bytes.len()
                    && remote_bytes[remote_bytes.len() - suffix_bytes.len()..]
                        .eq_ignore_ascii_case(suffix_bytes)
            } else {
                cols[2].eq_ignore_ascii_case(local_hex)
            };
            if cols[1].eq_ignore_ascii_case(peer_hex)
                && remote_matches
                && let Ok(inode) = cols[9].parse::<u64>()
                && inode != 0
            {
                return Some(inode);
            }
        }
        None
    }

    fn encode_proc_ipv6(ip: Ipv6Addr) -> String {
        let b = ip.octets();
        let mut out = String::with_capacity(32);
        for chunk in b.chunks_exact(4) {
            let word = u32::from_ne_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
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

#[cfg(any(target_os = "macos", test))]
mod macos {
    use std::net::{IpAddr, SocketAddr};

    /// Lightweight fallback on macOS using built-in `lsof` scoped to the exact TCP loopback port.
    #[cfg(target_os = "macos")]
    pub fn lookup_tcp_pid(peer_addr: SocketAddr, local_addr: SocketAddr) -> Option<u32> {
        let output = std::process::Command::new("lsof")
            .args(["-nP", "-F", "pn", &format!("-iTCP:{}", peer_addr.port())])
            .output()
            .ok()?;
        if !output.status.success() {
            return None;
        }
        let text = String::from_utf8_lossy(&output.stdout);
        parse_lsof_tcp_pid(&text, peer_addr, local_addr)
    }

    fn format_lsof_endpoint(addr: SocketAddr) -> String {
        match addr.ip() {
            IpAddr::V4(ip) => format!("{ip}:{}", addr.port()),
            IpAddr::V6(ip) => format!("[{ip}]:{}", addr.port()),
        }
    }

    pub(super) fn parse_lsof_tcp_pid(
        output: &str,
        peer_addr: SocketAddr,
        local_addr: SocketAddr,
    ) -> Option<u32> {
        let expected_local = format_lsof_endpoint(peer_addr);
        let expected_remote = format_lsof_endpoint(local_addr);
        let expected_remote_port = local_addr.port().to_string();
        let local_unspecified = local_addr.ip().is_unspecified();

        let mut current_pid: Option<u32> = None;
        for line in output.lines() {
            if let Some(pid_str) = line.strip_prefix('p') {
                current_pid = pid_str.trim().parse::<u32>().ok();
                continue;
            }
            if let Some(name) = line.strip_prefix('n')
                && let Some((sock_local, sock_remote)) = name.trim().split_once("->")
                && sock_local.eq_ignore_ascii_case(&expected_local)
            {
                let remote_matches = if local_unspecified {
                    sock_remote
                        .rsplit_once(':')
                        .is_some_and(|(_, port)| port == expected_remote_port)
                } else {
                    sock_remote.eq_ignore_ascii_case(&expected_remote)
                };
                if remote_matches && let Some(pid) = current_pid {
                    return Some(pid);
                }
            }
        }
        None
    }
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
        assert_eq!(normalize_terminal_title("⠋⠙◐"), "");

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
        assert!(!is_meaningful_explicit_title("管理员：Windows PowerShell"));
        assert!(!is_meaningful_explicit_title("Claude Code"));
        assert!(!is_meaningful_explicit_title("/bin/zsh"));

        assert!(is_meaningful_explicit_title("请求中的终端标题"));
        assert!(is_meaningful_explicit_title("npm run dev:client"));
        assert!(is_meaningful_explicit_title(
            "介绍项目的主要功能和用途 | tg-wxpusher-monitor"
        ));
        assert!(is_meaningful_explicit_title(
            r"C:\Tools\worker.exe - sync job"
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
            select_display_title(None, None, None, Some("/workspace/firefly/"), None),
            ("firefly".to_string(), false)
        );

        assert_eq!(
            select_display_title(None, None, None, None, Some("codex.exe")),
            ("codex".to_string(), false)
        );

        assert_eq!(
            select_display_title(None, None, Some("Windows Terminal"), Some(r"C:\"), None),
            ("Windows Terminal".to_string(), false)
        );

        assert_eq!(
            select_display_title(None, None, None, None, None),
            ("local-client".to_string(), false)
        );
    }

    #[test]
    fn explicit_header_resolver_builds_stable_key() {
        let src = resolve_from_explicit_header("  ◐  Docker Build Job  ").expect("resolved");
        assert_eq!(src.terminal_key, "header:Docker Build Job");
        assert_eq!(src.client_title, "Docker Build Job");
        assert!(src.client_title_is_explicit);
        assert_eq!(src.client_app.as_deref(), Some("Custom Header"));
        assert_eq!(src.client_cwd, None);
        assert_eq!(src.client_pid, None);

        let resolver = HeaderOnlyClientSourceResolver;
        assert_eq!(
            resolver.resolve(None, None, Some("  ◐  Docker Build Job  ")),
            Some(src)
        );
        assert_eq!(resolver.resolve(None, None, Some("   ◐  ")), None);
        assert_eq!(resolver.resolve(None, None, None), None);
    }

    #[test]
    fn helper_functions_handle_edge_cases() {
        assert_eq!(short_cwd_name(r"D:\Kai\Project\Rust\firefly\"), Some("firefly".to_string()));
        assert_eq!(short_cwd_name("/home/user/app/"), Some("app".to_string()));
        assert_eq!(short_cwd_name(r"C:\"), None);
        assert_eq!(short_cwd_name("/"), None);

        assert_eq!(
            canonical_host_app_name(r"C:\WindowsApps\WindowsTerminal.exe"),
            Some("Windows Terminal")
        );
        assert_eq!(canonical_host_app_name("Code - Insiders.exe"), Some("VS Code"));
        assert_eq!(canonical_host_app_name("iTerm2"), Some("iTerm2"));
        assert_eq!(canonical_host_app_name("unknown-shell"), None);

        assert_eq!(clean_process_name("claude.EXE"), "claude");
        assert_eq!(clean_process_name(".exe"), ".exe");
        assert_eq!(clean_process_name("中文"), "中文");
    }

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
        assert!(
            source
                .terminal_key
                .starts_with(&format!("pid:{}:", std::process::id()))
        );
        assert!(!source.client_title.is_empty());
        drop(client_stream);
    }

    #[test]
    fn system_resolver_skips_non_loopback_and_honors_explicit_header() {
        let resolver = SystemClientSourceResolver::new();
        let remote_peer: SocketAddr = "192.168.1.42:54321".parse().unwrap();
        let local_addr: SocketAddr = "127.0.0.1:8787".parse().unwrap();

        assert_eq!(resolver.resolve(Some(remote_peer), Some(local_addr), None), None);

        let overridden = resolver
            .resolve(
                Some(remote_peer),
                Some(local_addr),
                Some("  ✳ WSL2 Dev Shell  "),
            )
            .expect("explicit header should resolve even for non-loopback peer");
        assert_eq!(overridden.terminal_key, "header:WSL2 Dev Shell");
        assert_eq!(overridden.client_title, "WSL2 Dev Shell");
        assert!(overridden.client_title_is_explicit);
        assert_eq!(overridden.client_app.as_deref(), Some("Custom Header"));
        assert_eq!(overridden.client_pid, None);

        // Explicit header also overrides live loopback lookup.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        let server_addr = listener.local_addr().expect("local addr");
        let _client_stream = std::net::TcpStream::connect(server_addr).expect("connect");
        let (_accepted, peer_addr) = listener.accept().expect("accept");

        let header_override = resolver
            .resolve(Some(peer_addr), Some(server_addr), Some("Custom Task"))
            .expect("header should override loopback resolution");
        assert_eq!(header_override.terminal_key, "header:Custom Task");
        assert_eq!(header_override.client_title, "Custom Task");
        assert!(header_override.client_title_is_explicit);
        assert_eq!(header_override.client_pid, None);
    }

    #[test]
    fn system_resolver_resolves_current_process_for_ipv6_loopback_socket() {
        let Ok(listener) = std::net::TcpListener::bind("[::1]:0") else {
            return;
        };
        let server_addr = listener.local_addr().expect("local addr");
        let client_stream = std::net::TcpStream::connect(server_addr).expect("connect ipv6");
        let (_accepted, peer_addr) = listener.accept().expect("accept ipv6");

        let resolver = SystemClientSourceResolver::new();
        let source = resolver
            .resolve(Some(peer_addr), Some(server_addr), None)
            .expect("should resolve current test process over IPv6 loopback");

        assert_eq!(source.client_pid, Some(std::process::id()));
        assert!(
            source
                .terminal_key
                .starts_with(&format!("pid:{}:", std::process::id()))
        );
        assert!(!source.client_title.is_empty());
        drop(client_stream);
    }

    #[test]
    fn macos_lsof_parser_matches_endpoints_for_v4_v6_and_unspecified_local() {
        let sample_v4 = "\
p1000\n\
f7\n\
n127.0.0.1:8787->127.0.0.1:54321\n\
p2000\n\
f9\n\
n127.0.0.1:54321->127.0.0.1:8787\n";
        let peer_v4: SocketAddr = "127.0.0.1:54321".parse().unwrap();
        let local_v4: SocketAddr = "127.0.0.1:8787".parse().unwrap();
        let unspec_v4: SocketAddr = "0.0.0.0:8787".parse().unwrap();
        let wrong_port: SocketAddr = "0.0.0.0:9999".parse().unwrap();

        assert_eq!(
            macos::parse_lsof_tcp_pid(sample_v4, peer_v4, local_v4),
            Some(2000)
        );
        assert_eq!(
            macos::parse_lsof_tcp_pid(sample_v4, peer_v4, unspec_v4),
            Some(2000)
        );
        assert_eq!(
            macos::parse_lsof_tcp_pid(sample_v4, peer_v4, wrong_port),
            None
        );

        let sample_v6 = "\
p3000\n\
f5\n\
n[::1]:8787->[::1]:60000\n\
p3000\n\
f6\n\
n[::1]:60000->[::1]:8787\n";
        let peer_v6: SocketAddr = "[::1]:60000".parse().unwrap();
        let local_v6: SocketAddr = "[::1]:8787".parse().unwrap();
        let unspec_v6: SocketAddr = "[::]:8787".parse().unwrap();

        assert_eq!(
            macos::parse_lsof_tcp_pid(sample_v6, peer_v6, local_v6),
            Some(3000)
        );
        assert_eq!(
            macos::parse_lsof_tcp_pid(sample_v6, peer_v6, unspec_v6),
            Some(3000)
        );
    }

    #[cfg(windows)]
    #[test]
    fn windows_console_title_client_does_not_block_cold_start() {
        let client = win32::WindowsConsoleTitleClient::new();
        client.ensure_worker_spawning();
        let started = Instant::now();
        let _ = client.query_title(std::process::id());
        assert!(
            started.elapsed() < Duration::from_millis(100),
            "cold-start query_title must not block waiting for worker startup"
        );
    }

    #[cfg(windows)]
    #[test]
    fn windows_snapshot_ancestry_and_metadata_resolve_current_pid_fast() {
        let pid = std::process::id();
        let ancestry = win32::snapshot_process_ancestry(pid, MAX_ANCESTRY_DEPTH);

        assert!(!ancestry.is_empty(), "ancestry should include current PID");
        assert_eq!(ancestry[0].0, pid);
        assert!(!ancestry[0].1.is_empty());
        assert!(ancestry.len() <= MAX_ANCESTRY_DEPTH);

        let (meta, found) = fetch_pid_metadata(pid);
        assert!(found);
        assert!(meta.start_time > 0, "target PID start_time should be populated");
        assert!(meta.process_name.is_some());
        let expected_cwd = std::env::current_dir()
            .expect("current_dir")
            .to_string_lossy()
            .trim_end_matches(['\\', '/'])
            .to_string();
        let actual_cwd = meta
            .cwd
            .as_deref()
            .expect("target PID cwd should be populated")
            .trim_end_matches(['\\', '/'])
            .to_string();
        assert!(
            actual_cwd.eq_ignore_ascii_case(&expected_cwd),
            "expected cwd '{expected_cwd}', got '{actual_cwd}'"
        );
        assert!(
            meta.chain_pids.contains(&pid),
            "chain_pids should contain current test PID"
        );
    }
}
