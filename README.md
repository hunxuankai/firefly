<div align="center">

<img src="assets/branding/firefly-app.svg" width="88" height="88" alt="Firefly Logo" />

# Firefly (萤火)

**A lightweight, programmable local multi-site AI proxy & plugin platform**

[![License: MIT](https://img.shields.io/badge/License-MIT-amber.svg)](LICENSE)
[![Rust](https://img.shields.io/badge/Rust-Edition%202024-orange.svg)](Cargo.toml)
[![Tauri 2](https://img.shields.io/badge/Tauri-2.x-blue.svg)](src-tauri/tauri.conf.json)

English | [简体中文](README.zh-CN.md)

</div>

---

**Firefly (萤火)** is a long-running local AI proxy gateway and desktop tray console built with **Rust + Tauri 2 + React + embedded QuickJS**. It sits between your AI coding agents (Claude Code, Codex, Gemini CLI, or any HTTP client) and multiple upstream relays/providers across **OpenAI (Chat & Responses)**, **Anthropic Messages**, and **Google Gemini** protocols.

Instead of hardcoding relay workarounds into a monolithic proxy, Firefly provides a rock-solid Rust streaming reliability foundation and exposes site-specific fixes as **isomorphic TypeScript/QuickJS plugins** that can be hot-reloaded, shared as `.zip` archives, or installed and updated over pure HTTPS from GitHub.

---

## Highlights

- **Ultra-Lightweight Tray Residency (True Destroy-on-Close Mode)**
  - Closing the desktop console calls Tauri's `window.destroy()` to terminate the entire WebView2 renderer process (~150–300 MB freed), leaving only the Rust proxy engine and tray icon alive (~15–30 MB RAM). Clicking the tray icon recreates the console on demand in under a second.
- **Multi-Site Routing & 3-Protocol Awareness**
  - Explicit per-site routing (`http://127.0.0.1:17890/s/<site-id>/...`) so multiple clients can bind to different relays simultaneously, plus a default active-site route (`http://127.0.0.1:17890/...`) switchable in one click.
  - Native protocol awareness for **OpenAI**, **Anthropic**, and **Gemini**, with per-site HTTP/HTTPS/SOCKS upstream proxy support and configurable `passthrough` vs. `use_site_key` auth policies.
- **Battle-Tested Streaming Reliability Engine (Rust Core)**
  - Raw request-byte preservation & replay (never corrupts `encrypted_content` or compressed request bodies).
  - **64 KiB pre-output SSE probe window**: retries inline SSE errors cleanly before output begins, and strictly locks out replay once model output or tool calls have been committed to the client.
  - Pre-connect TCP/TLS transient retry isolation, upstream idle timeout (paused during client backpressure and unaffected by keepalives), transparent `gzip` / RFC 1950 `deflate` / `br` streaming decompression, protocol-compliant SSE `ping` heartbeats, and instant cancellation propagation on client disconnect (`ESC` / `Ctrl+C`).
- **Four-Layer "Anti-Freeze" Live Telemetry**
  - Eliminates silent spinner hangs during retries via (1) SSE `ping` keepalives, (2) live tray hover status, (3) atomic `~/.firefly/live-status.json` snapshots for terminal status lines (e.g., Claude Code `statusLine`), and (4) real-time in-flight cards in the desktop console with **Retry Now** and **Cancel** controls.
- **Isomorphic QuickJS Plugin System (Zero Node/Bun Runtime Dependency)**
  - Built-in and third-party plugins follow the exact same package format (`manifest.json` + single-file ES2022 `index.js`), running inside a memory-bounded (32 MiB) & interrupt-timeout-guarded QuickJS worker pool with per-plugin `AsyncContext` sandbox isolation and periodic GC/rotation.
  - Pure-memory static pre-filtering guarantees non-matching traffic bypasses QuickJS completely with zero overhead.
  - Export/import `.zip` packages with SHA-256 verification and ZipSlip/bomb guards; install & asynchronously check for updates via **pure HTTPS from GitHub** (no `gh` CLI required) with automatic version backups and one-click rollback.
- **Built-In Agent Harness Self-Service (`firefly` CLI + `SKILL.md`)**
  - Versioned local Control API (`127.0.0.1:17891/api/v1/*`, Bearer-token protected), full `--json` CLI, self-documenting SDK endpoints (`firefly sdk types/overview/schema/examples`), plugin scaffolding, QuickJS sandbox validation, and sanitized request trace/replay—paired with an official `SKILL.md` so Claude Code or Codex can diagnose upstream errors and author/verify new plugins end-to-end.

---

## Architecture

```text
  Claude Code / Codex / Gemini CLI / Any Client
          │  http://127.0.0.1:17890[/s/<site-id>]/...
          ▼
┌───────────────────────────────────────────────────────────────────┐
│  Rust Core Engine (firefly-core, Tokio + Axum + Reqwest + SQLite) │
│  ├─ Multi-Site Router (/s/<id> + default) & 3-Protocol Detector   │
│  ├─ Streaming Reliability Engine (64KiB probe / heartbeat / retry)│
│  ├─ Bounded QuickJS Plugin Pool (firefly-plugins, per-plugin ctx) │
│  ├─ LiveState Bus (SSE + ~/.firefly/live-status.json) + WAL DB    │
│  └─ Versioned Control API (127.0.0.1:17891/api/v1/*, Bearer Auth) │
└────────────────┬────────────────────────────────┬─────────────────┘
                 │                                │
     ┌───────────▼───────────┐        ┌───────────▼───────────┐
     │  Tauri 2 Console UI   │        │  firefly CLI (--json) │
     │  React 19 + Tailwind  │        │  & Official SKILL.md  │
     │  destroy() on close   │        └───────────────────────┘
     └───────────────────────┘
```

---

## Built-In Plugins

| Plugin ID | Display Name | Scope | Summary |
| :--- | :--- | :--- | :--- |
| `auto-retry` | 智能自动重试 | `*` (All) | Retries HTTP `429`/`5xx`, inline SSE rate limits, high-demand spikes, custom regexes, and pre-connect failures with fixed or exponential backoff (`Retry-After` aware), rate-limit classification (`tokens`/`requests`/`concurrency`/`quota`), and real-time retry telemetry. |
| `codex-compat` | Codex 协议兼容 | `openai` | Preserves raw request bytes & `encrypted_content`, rewrites `/responses` → `/v1/responses`, applies an independent bounded retry bucket for `invalid_encrypted_content` (never escalates into infinite 429 retries), rejects HTML-on-200, normalizes numeric `error.code`, converts SSE `error`/post-heartbeat JSON to `response.failed`/`response.completed`, and resolves local Codex window titles from `~/.codex/session_index.jsonl`. |
| `anyrouter-websearch` | AnyRouter 搜索复活 | `anthropic` | Intercepts Anthropic native `web_search_20250305` requests that fail with 500 on Anthropic-to-Gemini relay bridges, invokes the same site's Gemini `google_search` endpoint, resolves redirect links with `allowed_domains`/`blocked_domains` filtering, and streams back a standard Anthropic SSE (`server_tool_use` + `web_search_tool_result` + `text`) response. |

---

## Quick Start

### Prerequisites
- **Rust** 1.88+ (Edition 2024)
- **Node.js** 20+ & **pnpm** 9+

### Build from Source

```bash
# 1. Install JS dependencies and build the 3 built-in QuickJS plugins
pnpm install
pnpm build:plugins

# 2. Build the React desktop console
pnpm build:ui

# 3. Build the Rust CLI & headless daemon
cargo build --release --bin firefly

# 4. Build the Tauri 2 desktop tray application (with embedded production UI)
cargo build --release --manifest-path src-tauri/Cargo.toml --features custom-protocol
```

### Headless Daemon & CLI Usage

```bash
# Start headless proxy (127.0.0.1:17890) + Control API (127.0.0.1:17891)
firefly serve

# Add a site with auto-retry and anyrouter-websearch enabled
firefly site add \
  --id anyrouter \
  --name "AnyRouter" \
  --base-url "https://anyrouter.top" \
  --protocols anthropic,openai,gemini \
  --auth-mode passthrough \
  --plugins auto-retry,anyrouter-websearch

# Set as default active site
firefly site activate anyrouter

# Point Claude Code or Codex to Firefly:
#   ANTHROPIC_BASE_URL=http://127.0.0.1:17890/s/anyrouter
#   or default route: http://127.0.0.1:17890

# Monitor live requests & retries in real time
firefly live --watch

# Inspect sanitized request logs and detailed attempt/plugin traces
firefly logs --status 429 --limit 20
firefly trace <request-id>
```

### Install the Agent Harness Skill

```bash
# Install official SKILL.md for Claude Code (~/.claude/skills/firefly/SKILL.md)
firefly skill install --target claude

# Or for generic Agents (~/.agents/skills/firefly/SKILL.md)
firefly skill install --target agents
```

---

## Developing & Sharing Plugins

Firefly plugins are authored in TypeScript against `@firefly/plugin-sdk` and compiled into a single ES2022 JS bundle:

```bash
# Inspect current host SDK types & built-in reference implementations
firefly sdk types
firefly sdk examples anyrouter-websearch --json

# Scaffold a new plugin (includes manifest.json, src/index.ts, SDK .d.ts, tsconfig.json)
firefly plugin scaffold ./my-plugin \
  --id my-plugin \
  --display-name "自定义站点修复" \
  --description "为指定中转站提供自定义请求改写与错误处理" \
  --protocol anthropic

# Build & validate inside Firefly's QuickJS sandbox
cd my-plugin && npm install && npm run typecheck && npm run build
firefly plugin validate . --json

# Package as a shareable .zip with SHA-256 checksums, or install from GitHub over HTTPS
firefly plugin pack my-plugin --out my-plugin-1.0.0.zip
firefly plugin install owner/repo/plugins/my-plugin
```

---

## Running Tests

```bash
pnpm build:plugins
pnpm test:plugins
pnpm test:ui
cargo test --workspace
cargo test --manifest-path src-tauri/Cargo.toml
```

---

## License

MIT © 2026 Firefly Contributors. See [LICENSE](LICENSE) for details.
