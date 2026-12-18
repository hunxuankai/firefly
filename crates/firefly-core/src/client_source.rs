//! Local client/terminal source attribution for proxied requests.
//!
//! Maps loopback TCP peer addresses (or an explicit `X-Firefly-Terminal` header)
//! to a normalized [`ClientSource`] carrying a stable `terminal_key`, cleaned display
//! title, host terminal/app name, working directory, and PID.

use std::net::SocketAddr;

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
}
