# Firefly（萤火）Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Build Firefly（萤火）, a long-running, ultra-lightweight Tauri 2 + Rust multi-site AI proxy platform with an embedded QuickJS plugin runtime, three built-in plugins (`auto-retry`, `codex-compat`, `anyrouter-websearch`), pure-HTTPS GitHub plugin distribution/async updates, a polished React desktop console with destroy-on-close WebView2 memory release, a `--json` Agent Harness CLI + `SKILL.md`, and publish it open-source to GitHub with bilingual English/Chinese docs.

**Architecture:** `firefly-core` (Tokio + Axum + Hyper + Reqwest + SQLite WAL) owns the multi-site proxy (`127.0.0.1:17890`), streaming reliability engine (raw-byte replay, 64 KiB pre-output SSE probe, pre-connect retry, upstream idle timeout, SSE ping heartbeat, cancellation propagation), live state bus, and versioned Control API (`127.0.0.1:17891`). `firefly-plugins` runs isomorphic TypeScript-compiled JS plugins inside a bounded `rquickjs` `AsyncRuntime` worker pool with memory limits, interrupt timeouts, permission-gated host capabilities (`ctx`), ZIP packaging, and pure-HTTPS GitHub updates. `src-tauri` hosts the system tray and on-demand React WebView2 window (calling `window.destroy()` on close), while `firefly-cli` connects to the Control API for human and Agent Harness workflows.

**Tech Stack:** Rust 1.97 (Tokio 1, Axum 0.8, Reqwest 0.12, Rusqlite 0.34 bundled, RQuickJS 0.9+ with `futures`+`parallel`, Zip 2, Clap 4), Tauri 2, React 19, TypeScript 5, Tailwind CSS 4, Vite 6, esbuild, Vitest.

---

## File Map

```text
D:\Kai\Project\Rust\firefly\
├── Cargo.toml
├── package.json
├── pnpm-workspace.yaml
├── .gitignore
├── LICENSE
├── README.md
├── README.zh-CN.md
├── crates/
│   ├── firefly-core/
│   │   ├── Cargo.toml
│   │   └── src/
│   │       ├── lib.rs                 # Public facade & server bootstrap
│   │       ├── config.rs              # AppConfig, SiteConfig, atomic save + 5x backups, RuntimeInfo
│   │       ├── db.rs                  # SQLite WAL schema, logs, attempts, plugin_executions, KV, pruning
│   │       ├── protocol.rs            # Route parser (/s/<id> + default), OpenAI/Anthropic/Gemini detection
│   │       ├── sse.rs                 # Incremental CRLF/LF SSE frame splitter & heartbeat formatter
│   │       ├── live.rs                # LiveStateManager, broadcast channel, live-status.json writer
│   │       ├── hooks.rs               # Core PluginDispatcher trait (decouples core from QuickJS details)
│   │       ├── proxy.rs               # Streaming reliability engine, 64KiB probe, retries, idle timeout
│   │       └── control_api.rs         # /api/v1/* Axum router, Bearer auth, SDK/debug/replay endpoints
│   ├── firefly-plugins/
│   │   ├── Cargo.toml
│   │   └── src/
│   │       ├── lib.rs                 # PluginManager facade implementing PluginDispatcher
│   │       ├── manifest.rs            # PluginManifest, validation, static path/protocol matcher
│   │       ├── builtin.rs             # Embedded built-in plugins & SDK docs/types via include_str!
│   │       ├── runtime.rs             # Bounded QuickJS AsyncRuntime pool, GC/rotation, timeout guard
│   │       ├── bridge.rs              # Host `ctx` capability bridge (http, protocols, state, kv, fs)
│   │       ├── protocols_js.rs        # Native JS protocol helper bundle (Anthropic/OpenAI/Gemini)
│   │       ├── package.rs             # ZIP pack/export/validate/install + SHA-256 + atomic rollback
│   │       └── github.rs              # Pure-HTTPS GitHub installer & async non-blocking update checker
│   └── firefly-cli/
│       ├── Cargo.toml
│       └── src/
│           ├── main.rs                # Clap CLI entrypoint (--json + table output)
│           ├── client.rs              # Control API client discovering ~/.firefly/runtime.json
│           ├── scaffold.rs            # `firefly plugin scaffold` generator
│           └── skill.rs               # `firefly skill install` installer
├── packages/
│   └── plugin-sdk/
│       ├── package.json
│       ├── tsconfig.json
│       ├── index.d.ts                 # Canonical Plugin SDK TypeScript definitions
│       ├── manifest.schema.json       # JSON Schema for manifest.json
│       └── scripts/build-plugins.mjs  # Builds all built-in plugins with esbuild + validates manifests
├── plugins/
│   ├── auto-retry/                    # 智能自动重试
│   │   ├── manifest.json
│   │   ├── README.md
│   │   └── src/index.ts
│   ├── codex-compat/                  # Codex 协议兼容
│   │   ├── manifest.json
│   │   ├── README.md
│   │   └── src/index.ts
│   └── anyrouter-websearch/           # AnyRouter 搜索复活
│       ├── manifest.json
│       ├── README.md
│       └── src/index.ts
├── skill/
│   └── firefly/SKILL.md               # Official Agent Harness Skill
├── src-tauri/
│   ├── Cargo.toml
│   ├── build.rs
│   ├── tauri.conf.json
│   ├── capabilities/default.json
│   ├── icons/                         # Generated Firefly tray & app icons
│   └── src/
│       ├── main.rs
│       └── lib.rs                     # System tray, destroy-on-close, recreate window, core boot
└── ui/
    ├── package.json
    ├── vite.config.ts
    ├── tsconfig.json
    ├── index.html
    └── src/
        ├── main.tsx
        ├── App.tsx
        ├── api/client.ts              # Control API HTTP + SSE client (Tauri invoke / runtime discovery)
        ├── components/                # Layout, StatusBadge, SchemaForm, LiveRequestBar, PluginCard
        └── pages/                     # LivePage, SitesPage, PluginsPage, LogsPage, SettingsPage
```

---

### Task 1: Workspace & Toolchain Scaffolding

**Files:**
- Create: `Cargo.toml`
- Create: `package.json`
- Create: `pnpm-workspace.yaml`
- Create: `.gitignore`
- Create: `LICENSE`
- Create: `crates/firefly-core/Cargo.toml` & `crates/firefly-core/src/lib.rs`
- Create: `crates/firefly-plugins/Cargo.toml` & `crates/firefly-plugins/src/lib.rs`
- Create: `crates/firefly-cli/Cargo.toml` & `crates/firefly-cli/src/main.rs`

- [ ] **Step 1: Create root workspace manifests, `.gitignore`, and MIT `LICENSE`**

Create `D:\Kai\Project\Rust\firefly\Cargo.toml`:
```toml
[workspace]
resolver = "2"
members = [
  "crates/firefly-core",
  "crates/firefly-plugins",
  "crates/firefly-cli",
]
exclude = ["src-tauri"]

[workspace.package]
version = "0.1.0"
edition = "2024"
license = "MIT"
repository = "https://github.com/hunxuankai/firefly"

[workspace.dependencies]
anyhow = "1"
async-trait = "0.1"
axum = { version = "0.8", features = ["macros"] }
bytes = "1"
chrono = { version = "0.4", features = ["serde"] }
clap = { version = "4", features = ["derive"] }
dirs = "6"
flate2 = "1"
brotli = "7"
futures = "0.3"
http = "1"
http-body-util = "0.1"
hyper = { version = "1", features = ["full"] }
rand = "0.9"
regex = "1"
reqwest = { version = "0.12", default-features = false, features = ["rustls-tls", "stream", "json", "socks"] }
rquickjs = { version = "0.9", features = ["futures", "parallel", "loader"] }
rusqlite = { version = "0.34", features = ["bundled"] }
semver = "1"
serde = { version = "1", features = ["derive"] }
serde_json = "1"
sha2 = "0.10"
sysinfo = "0.33"
tempfile = "3"
thiserror = "2"
tokio = { version = "1", features = ["full"] }
tokio-stream = { version = "0.1", features = ["sync"] }
tokio-util = { version = "0.7", features = ["rt", "io"] }
tower-http = { version = "0.6", features = ["cors", "trace"] }
tracing = "0.1"
tracing-subscriber = { version = "0.3", features = ["env-filter", "json"] }
url = "2"
uuid = { version = "1", features = ["v4", "serde"] }
zip = { version = "2", default-features = false, features = ["deflate"] }
```

Create `D:\Kai\Project\Rust\firefly\.gitignore`:
```gitignore
/target
/src-tauri/target
node_modules/
dist/
*.log
.local/
.env
.env.*
~/.firefly/
```

Create `D:\Kai\Project\Rust\firefly\package.json`:
```json
{
  "name": "firefly-workspace",
  "private": true,
  "scripts": {
    "build:plugins": "node packages/plugin-sdk/scripts/build-plugins.mjs",
    "build:ui": "pnpm --dir ui build",
    "test:ui": "pnpm --dir ui test",
    "test:plugins": "pnpm --dir packages/plugin-sdk test"
  },
  "devDependencies": {
    "esbuild": "^0.25.0",
    "typescript": "^5.8.0"
  }
}
```

Create `D:\Kai\Project\Rust\firefly\pnpm-workspace.yaml`:
```yaml
packages:
  - "packages/*"
  - "plugins/*"
  - "ui"
```

- [ ] **Step 2: Create minimal crate manifests and stub entry files**

Create `crates/firefly-core/Cargo.toml`, `crates/firefly-plugins/Cargo.toml`, `crates/firefly-cli/Cargo.toml` referencing `[workspace.dependencies]`, plus stub `lib.rs`/`main.rs`.

- [ ] **Step 3: Verify Rust workspace builds cleanly (including `rquickjs` & `rusqlite` native C compilation)**

Run: `cargo check --workspace` in `D:\Kai\Project\Rust\firefly`
Expected: Compiles with exit code 0 (if `rquickjs` version or feature needs minor adjustment for Rust 1.97/MSVC, fix immediately and confirm green).

- [ ] **Step 4: Commit scaffolding**

```bash
git add Cargo.toml Cargo.lock package.json pnpm-workspace.yaml .gitignore LICENSE crates/
git commit -m "chore: scaffold Firefly Rust and pnpm workspace"
```

---

### Task 2: Config, Runtime Discovery & SQLite WAL Storage (`firefly-core`)

**Files:**
- Create: `crates/firefly-core/src/config.rs`
- Create: `crates/firefly-core/src/db.rs`
- Modify: `crates/firefly-core/src/lib.rs`
- Test: `crates/firefly-core/tests/storage_test.rs`

- [ ] **Step 1: Write failing tests for config atomic write/backups, runtime info, and SQLite WAL retention**

Create `crates/firefly-core/tests/storage_test.rs`:
```rust
use firefly_core::config::{AppConfig, AuthMode, ConfigStore, RuntimeInfo, SiteConfig};
use firefly_core::db::{Database, RequestLogRow};
use tempfile::TempDir;

#[test]
fn config_atomic_save_creates_backups_and_caps_at_five() {
    let dir = TempDir::new().unwrap();
    let store = ConfigStore::new(dir.path().to_path_buf());
    let mut cfg = AppConfig::default();
    for i in 0..7 {
        cfg.proxy_port = 17890 + i;
        store.save(&cfg).unwrap();
    }
    let loaded = store.load_or_default().unwrap();
    assert_eq!(loaded.proxy_port, 17896);
    let backups: Vec<_> = std::fs::read_dir(dir.path().join("backups"))
        .unwrap()
        .collect();
    assert!(backups.len() <= 5);
}

#[test]
fn runtime_info_writes_64_char_token_and_reads_back() {
    let dir = TempDir::new().unwrap();
    let rt = RuntimeInfo::generate(17890, 17891);
    assert_eq!(rt.token.len(), 64);
    rt.write_to_dir(dir.path()).unwrap();
    let loaded = RuntimeInfo::read_from_dir(dir.path()).unwrap();
    assert_eq!(loaded.token, rt.token);
    assert_eq!(loaded.control_port, 17891);
}

#[test]
fn sqlite_wal_stores_logs_kv_and_prunes_by_max_rows() {
    let dir = TempDir::new().unwrap();
    let db = Database::open(&dir.path().join("data.db")).unwrap();
    for i in 0..10 {
        db.insert_request_log(&RequestLogRow::stub(&format!("req-{i}"), "anyrouter", 200))
            .unwrap();
    }
    db.prune_logs(7, 5).unwrap();
    let rows = db.query_logs(&Default::default()).unwrap();
    assert_eq!(rows.len(), 5);

    db.kv_set("auto-retry", "k1", r#"{"count":1}"#).unwrap();
    assert_eq!(db.kv_get("auto-retry", "k1").unwrap().as_deref(), Some(r#"{"count":1}"#));
    db.kv_delete("auto-retry", "k1").unwrap();
    assert_eq!(db.kv_get("auto-retry", "k1").unwrap(), None);
}
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p firefly-core --test storage_test`
Expected: FAIL (missing modules `config` and `db`).

- [ ] **Step 3: Implement `config.rs` and `db.rs`**

`crates/firefly-core/src/config.rs` defines:
- `AppConfig`: `proxy_host` (`127.0.0.1`), `proxy_port` (`17890`), `control_port` (`17891`), `default_proxy_url: Option<String>`, `lightweight_tray_mode: bool` (default `true`), `launch_at_login: bool`, `github_token: Option<String>`, `log_retention_days: u32` (7), `log_max_rows: usize` (20000), `max_request_body_bytes: usize` (32 MiB), `active_site_id: Option<String>`, `sites: Vec<SiteConfig>`, `plugin_configs: HashMap<String, serde_json::Value>`, `disabled_plugins: Vec<String>`.
- `SiteConfig`: `id`, `name`, `base_url`, `protocols: Vec<String>`, `auth_mode: AuthMode` (`Passthrough` | `UseSiteKey`), `api_key: Option<String>`, `proxy_url: Option<String>`, `plugins: Vec<SitePluginBinding>` (`plugin_id`, `enabled`, `config: serde_json::Value`).
- `ConfigStore`: `load_or_default()`, `save()` (write `config.json.tmp` → `sync_all()` → backup old `config.json` into `backups/` → rename → prune backups to 5).
- `RuntimeInfo`: `proxy_port`, `control_port`, `pid`, `token` (64 hex chars from `rand::rng()`), `started_at`, atomic write/read of `runtime.json`.

`crates/firefly-core/src/db.rs` defines:
- `Database` wrapping `Arc<Mutex<Connection>>` with `PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL; PRAGMA foreign_keys=ON;`.
- Tables:
  - `request_logs` (`id`, `created_at`, `site_id`, `protocol`, `method`, `path`, `status`, `response_status`, `duration_ms`, `attempts`, `retries`, `rate_limit_kind`, `session_id`, `session_title`, `error_code`, `error_type`, `diagnostics_json`, `replay_payload_json`)
  - `attempt_logs` (`id`, `request_id`, `attempt`, `started_at`, `duration_ms`, `connection_phase`, `reused_socket`, `upstream_response_received`, `upstream_status`, `last_upstream_event`, `last_upstream_event_age_ms`, `retry_reason`, `retry_delay_ms`, `stop_reason`, `error_code`)
  - `plugin_executions` (`id`, `request_id`, `plugin_id`, `hook`, `duration_ms`, `action`, `error`, `created_at`)
  - `plugin_kv` (`plugin_id`, `key`, `value`, `updated_at`, PRIMARY KEY `(plugin_id, key)`)
  - `update_cache` (`plugin_id`, `latest_version`, `download_url`, `checked_at`, `error`)
- Query methods (`query_logs`, `get_request_trace`, `clear_logs`, `prune_logs`, `stats_today`, `kv_get/set/delete`, `get/set_update_cache`).

- [ ] **Step 4: Run tests to verify pass**

Run: `cargo test -p firefly-core --test storage_test`
Expected: PASS (3 passed).

- [ ] **Step 5: Commit**

```bash
git add crates/firefly-core/
git commit -m "feat(core): add atomic config store, runtime discovery, and SQLite WAL storage"
```

---

### Task 3: Protocol Detection, Route Resolution, SSE Framer & Live State Bus (`firefly-core`)

**Files:**
- Create: `crates/firefly-core/src/protocol.rs`
- Create: `crates/firefly-core/src/sse.rs`
- Create: `crates/firefly-core/src/live.rs`
- Create: `crates/firefly-core/src/hooks.rs`
- Modify: `crates/firefly-core/src/lib.rs`
- Test: `crates/firefly-core/tests/protocol_sse_test.rs`

- [ ] **Step 1: Write failing tests for route resolution, protocol classification, incremental SSE splitting, and live status snapshots**

Create `crates/firefly-core/tests/protocol_sse_test.rs`:
```rust
use firefly_core::live::{LivePatch, LiveStateManager};
use firefly_core::protocol::{Protocol, RouteTarget, detect_protocol, resolve_route};
use firefly_core::sse::SseFrameParser;
use tempfile::TempDir;

#[test]
fn route_resolution_handles_explicit_site_default_and_health() {
    assert_eq!(resolve_route("/__firefly/health"), RouteTarget::Health);
    assert_eq!(
        resolve_route("/s/anyrouter/v1/messages"),
        RouteTarget::Site {
            site_id: "anyrouter".into(),
            upstream_path: "/v1/messages".into(),
        }
    );
    assert_eq!(
        resolve_route("/v1/responses"),
        RouteTarget::DefaultSite {
            upstream_path: "/v1/responses".into(),
        }
    );
}

#[test]
fn protocol_detection_identifies_all_three_vendors() {
    assert_eq!(detect_protocol("/v1/messages"), Protocol::Anthropic);
    assert_eq!(detect_protocol("/v1/responses"), Protocol::OpenAi);
    assert_eq!(detect_protocol("/responses"), Protocol::OpenAi);
    assert_eq!(detect_protocol("/v1/chat/completions"), Protocol::OpenAi);
    assert_eq!(detect_protocol("/v1beta/models/gemini-4-neon:generateContent"), Protocol::Gemini);
    assert_eq!(detect_protocol("/custom/path"), Protocol::Unknown);
}

#[test]
fn sse_parser_handles_split_chunks_and_crlf() {
    let mut parser = SseFrameParser::new();
    let f1 = parser.push(b"event: ping\r\ndata: {\"type\":\"pi");
    assert!(f1.is_empty());
    let f2 = parser.push(b"ng\"}\r\n\r\nevent: error\ndata: {\"error\":{\"code\":429}}\n\n");
    assert_eq!(f2.len(), 2);
    assert_eq!(f2[0].event_type.as_deref(), Some("ping"));
    assert_eq!(f2[1].event_type.as_deref(), Some("error"));
    assert_eq!(f2[1].data, r#"{"error":{"code":429}}"#);
}

#[tokio::test]
async fn live_state_tracks_active_requests_and_writes_status_file() {
    let dir = TempDir::new().unwrap();
    let live = LiveStateManager::new(Some(dir.path().join("live-status.json")));
    let handle = live.register("req-1", "anyrouter", "AnyRouter", Protocol::Anthropic, "/v1/messages");
    live.update("req-1", LivePatch {
        phase: Some("retrying".into()),
        attempt: Some(3),
        retry_in_ms: Some(2500),
        reason: Some("rate_limit".into()),
        rate_limit_kind: Some("concurrency".into()),
        ..Default::default()
    });
    live.flush_status_file();
    let raw = std::fs::read_to_string(dir.path().join("live-status.json")).unwrap();
    assert!(raw.contains("anyrouter"));
    assert!(raw.contains("retrying"));
    drop(handle);
    assert!(live.snapshot().is_empty());
}
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p firefly-core --test protocol_sse_test`
Expected: FAIL.

- [ ] **Step 3: Implement `protocol.rs`, `sse.rs`, `live.rs`, and `hooks.rs`**

- `protocol.rs`: `Protocol` enum (`OpenAi`, `Anthropic`, `Gemini`, `Unknown`), `RouteTarget`, `resolve_route()`, `detect_protocol()`, `heartbeat_frame(Protocol)`.
- `sse.rs`: `SseFrame` (`raw: Bytes`, `event_type: Option<String>`, `data: String`, `json: Option<serde_json::Value>`), `SseFrameParser` supporting incremental push & `finish()`, `is_prelude_or_keepalive()` & `has_committed_output()` helpers modeled directly on `codex-api-compat`.
- `live.rs`: `LiveRequest` snapshot struct (`request_id`, `site_id`, `site_name`, `protocol`, `path`, `session_title`, `phase`, `attempt`, `retries`, `retry_in_ms`, `next_retry_at`, `started_at`, `elapsed_ms`, `reason`, `rate_limit_kind`, `message`), `LiveStateManager` with `broadcast::Sender<LiveEvent>`, per-request `CancellationToken` + `Arc<Notify>` (for `retry_now` / `cancel`), RAII `LiveRequestGuard`, and atomic `live-status.json` snapshot writer.
- `hooks.rs`: `#[async_trait] pub trait PluginDispatcher: Send + Sync` defining the 6 hook dispatch methods (`on_request`, `classify_attempt`, `on_response_headers`, `on_sse_event`, `on_response_body`, `on_enrich_diagnostics`) + `NoopDispatcher` for core-only tests.

- [ ] **Step 4: Run tests to verify pass**

Run: `cargo test -p firefly-core --test protocol_sse_test`
Expected: PASS (4 passed).

- [ ] **Step 5: Commit**

```bash
git add crates/firefly-core/
git commit -m "feat(core): add protocol router, incremental SSE framer, live state bus, and hook trait"
```

---

### Task 4: Streaming Reliability Engine & Multi-Site Proxy Gateway (`firefly-core`)

**Files:**
- Create: `crates/firefly-core/src/proxy.rs`
- Modify: `crates/firefly-core/src/lib.rs`
- Test: `crates/firefly-core/tests/proxy_reliability_test.rs`

- [ ] **Step 1: Write failing integration tests against local mock HTTP servers**

Create `crates/firefly-core/tests/proxy_reliability_test.rs` covering:
1. `/s/<site-id>/v1/messages` and default active site routing + header preservation + site API key injection vs passthrough.
2. Transparent gzip upstream response decompression (streaming SSE & JSON) with `content-encoding`/`content-length` cleaned.
3. 64 KiB pre-output SSE probe window: retries when upstream returns SSE inline error before output, and **refuses to replay** after a text delta has already been emitted to the client.
4. SSE `ping` heartbeat sent during retry wait without corrupting final response.
5. Upstream idle timeout triggers `504` (before SSE headers) or SSE `response.failed` (after SSE headers) and is not reset by local heartbeats.
6. Client disconnect cancels in-flight retry loop immediately (checked via mock upstream hit counter).

- [ ] **Step 2: Run tests to verify failure**

Run: `cargo test -p firefly-core --test proxy_reliability_test`
Expected: FAIL (`proxy` module missing).

- [ ] **Step 3: Implement `crates/firefly-core/src/proxy.rs`**

Key implementation details:
- `SiteClientPool`: maintains per-site `reqwest::Client` built with `pool_idle_timeout(Duration::from_secs(60))`, `tcp_keepalive(Duration::from_secs(30))`, `no_gzip()`, `no_brotli()`, `no_deflate()` (so we decode explicitly & preserve raw bytes), and optional per-site/global HTTP/HTTPS/SOCKS proxy. Rebuilds atomically when config changes.
- `ProxyState`: holds `Arc<RwLock<AppConfig>>`, `Arc<SiteClientPool>`, `Arc<Database>`, `Arc<LiveStateManager>`, `Arc<dyn PluginDispatcher>`.
- `proxy_handler`:
  1. Resolve route (`Health` → `200 {"ok":true}`, `Site` / `DefaultSite` → lookup `SiteConfig`).
  2. Read request body up to `max_request_body_bytes` (default 32 MiB) into immutable `Bytes` (if larger, stream directly with `retry_allowed = false`).
  3. Register `LiveRequestGuard` + `CancellationToken` (wired to Axum client drop via an async drop guard on the response stream).
  4. Run `dispatcher.on_request(...)` — handles `Pass`, `Rewrite` (path/query/headers/body), or `Respond` (immediate status/headers/body or synthesized SSE stream, e.g. `anyrouter-websearch`).
  5. Attempt loop:
     - Track `AttemptMetrics` (`connection_phase`, `reused_socket`, `upstream_response_received`, `upstream_status`, `last_upstream_event`, `last_upstream_event_age_ms`, `attempt_duration_ms`).
     - Send upstream request with `CancellationToken` + per-attempt `upstream_idle_timeout`.
     - If connect/send fails before response: classify pre-connect error (`is_connect()`) → call `dispatcher.classify_attempt(...)` → if `Retry`, open SSE heartbeat stream if wait exceeds threshold, sleep with `select!(cancel, retry_now, timer)`, continue.
     - On response headers: run `dispatcher.on_response_headers(...)`; detect `content-encoding` and wrap body in streaming `GzipDecoder` / `DeflateDecoder` / `BrotliDecoder` (`async-compression` or `flate2`/`brotli` chunked adapter).
     - For SSE responses: feed frames into 64 KiB pre-output probe buffer; inspect via `dispatcher.classify_attempt` (on error frames before output) and `dispatcher.on_sse_event`; once first non-prelude content frame arrives or probe exceeds 64 KiB, flush buffered frames, latch `output_committed = true`, and stream remaining frames directly.
     - For non-SSE responses: buffer up to 2 MiB for error inspection; if non-2xx or retryable JSON error, consult `dispatcher.classify_attempt`; otherwise run `dispatcher.on_response_body` and return (converting JSON terminal response to SSE if heartbeat already opened SSE stream).
  6. Run `dispatcher.on_enrich_diagnostics`, persist sanitized `RequestLogRow` + `AttemptLogRow` + `PluginExecutionRow` into SQLite WAL.

- [ ] **Step 4: Run integration tests**

Run: `cargo test -p firefly-core --test proxy_reliability_test`
Expected: PASS (all 6 integration tests pass).

- [ ] **Step 5: Commit**

```bash
git add crates/firefly-core/
git commit -m "feat(core): implement streaming reliability engine and multi-site proxy"
```

---

### Task 5: Plugin Manifest, Static Pre-Filter & Bounded QuickJS Runtime + Capability Bridge (`firefly-plugins`)

**Files:**
- Create: `crates/firefly-plugins/src/manifest.rs`
- Create: `crates/firefly-plugins/src/protocols_js.rs`
- Create: `crates/firefly-plugins/src/bridge.rs`
- Create: `crates/firefly-plugins/src/runtime.rs`
- Create: `crates/firefly-plugins/src/builtin.rs`
- Modify: `crates/firefly-plugins/src/lib.rs`
- Test: `crates/firefly-plugins/tests/runtime_bridge_test.rs`

- [ ] **Step 1: Write failing tests for QuickJS pool, host bridge, permissions, timeout isolation, and static pre-filter**

Create `crates/firefly-plugins/tests/runtime_bridge_test.rs` covering:
1. Manifest parsing & validation (requires `id`, `version`, `displayName`, `description`, `manifestVersion == 1`).
2. Static matcher skips QuickJS completely when method/path/protocol does not match.
3. Infinite-loop plugin is terminated by QuickJS interrupt handler timeout and falls back safely to passthrough without crashing host.
4. Plugin without `fs_read_whitelist` permission calling `ctx.fs.readText(...)` receives a permission-denied error; plugin with permission can read a whitelisted temp file within 250ms.
5. Plugin with `upstream_fetch` + `site_auth_delegate` calling `ctx.http.fetch({ useSiteBaseUrl: true, useSiteAuth: true })` hits local mock server with site's Authorization header while `ctx.site` never exposes raw API key.
6. `ctx.storage` persists KV in SQLite across calls, and `ctx.protocols.anthropic.sse` formats valid Anthropic SSE frames.

- [ ] **Step 2: Run test to verify failure**

Run: `cargo test -p firefly-plugins --test runtime_bridge_test`
Expected: FAIL.

- [ ] **Step 3: Implement `manifest.rs`, `protocols_js.rs`, `bridge.rs`, `runtime.rs`, `builtin.rs`, and `lib.rs`**

Key details:
- `QuickJsPool`: fixed pool (default 2 workers, configurable up to 4) behind a Tokio semaphore. Each worker holds an `AsyncRuntime` + `AsyncContext` configured with `set_memory_limit(32 * 1024 * 1024)` and `set_max_stack_size(1024 * 1024)`. Before every hook invocation, sets `set_interrupt_handler` checking an `Arc<AtomicBool>` tripped by a Tokio timeout (`5s` normal hooks, `120s` for `onRequest` when plugin declares `upstream_fetch`) or `CancellationToken`. Every 200 invocations runs `rt.run_gc().await`; every 2,000 invocations smoothly recreates the worker runtime to guarantee zero long-term heap creep.
- `bridge.rs`: injects `ctx` object with `apiVersion: "1.0"`, `hasCapability(name)`, `config`, `site` (id/name/baseUrl/protocols/hasProxy, no apiKey), `request`, `http.fetch` (via `Func::from(Async(...))`), `state.report`, `storage.{get,set,delete}`, `fs.readText` (canonicalize path, check whitelist roots, 250ms tokio timeout, 8 MiB cap), `log.{debug,info,warn,error}`, `metrics.inc`, `utils.{uuid,nowMs,sanitizeText}`, plus loads `protocols_js.rs` providing `ctx.protocols.{anthropic,openai,gemini,parseRetryAfter,classifyRateLimitKind}`.
- `PluginManager`: implements `firefly_core::hooks::PluginDispatcher`, loads built-in plugins + user plugins in `~/.firefly/plugins/` (user dir overrides built-in by `id` for online updates), supports hot reload (`reload_plugin(id)` / `reload_all()`).

- [ ] **Step 4: Run tests**

Run: `cargo test -p firefly-plugins --test runtime_bridge_test`
Expected: PASS (all 6 tests pass).

- [ ] **Step 5: Commit**

```bash
git add crates/firefly-plugins/
git commit -m "feat(plugins): implement bounded QuickJS runtime pool and host capability bridge"
```

---

### Task 6: Plugin SDK (`packages/plugin-sdk`) & Build Pipeline

**Files:**
- Create: `packages/plugin-sdk/package.json`
- Create: `packages/plugin-sdk/tsconfig.json`
- Create: `packages/plugin-sdk/index.d.ts`
- Create: `packages/plugin-sdk/manifest.schema.json`
- Create: `packages/plugin-sdk/scripts/build-plugins.mjs`
- Test: `packages/plugin-sdk/test/sdk.test.mjs`

- [ ] **Step 1: Write `index.d.ts` and `manifest.schema.json`**

Define complete, self-documenting TypeScript types for `definePlugin`, `PluginHooks`, `HostContext`, `HttpFetchOptions`, `HttpFetchResponse`, `AnthropicSseBuilder`, `OpenAiResponsesHelper`, `AttemptInfo`, `RetryDecision`, `SseFrameInput`, `DiagnosticsInput`, and JSON Schema for `manifest.json` (requiring `displayName` and `description`).

- [ ] **Step 2: Write `scripts/build-plugins.mjs` and SDK validation test**

`build-plugins.mjs` iterates over `plugins/*`, compiles `src/index.ts` → `dist/index.js` using `esbuild` (`bundle: true, format: "iife", globalName: "__fireflyPlugin", target: "es2022", platform: "neutral"`), validates `manifest.json`, and prints bundle sizes.

- [ ] **Step 3: Install JS devDependencies and verify build script runs cleanly**

Run: `pnpm install && pnpm --dir packages/plugin-sdk test`
Expected: PASS.

- [ ] **Step 4: Commit**

```bash
git add packages/plugin-sdk/ pnpm-lock.yaml
git commit -m "feat(sdk): add TypeScript Plugin SDK definitions, manifest schema, and esbuild pipeline"
```

---

### Task 7: Built-in Plugin 1 — `auto-retry`（智能自动重试）

**Files:**
- Create: `plugins/auto-retry/manifest.json`
- Create: `plugins/auto-retry/README.md`
- Create: `plugins/auto-retry/src/index.ts`
- Modify: `crates/firefly-plugins/src/builtin.rs`
- Test: `crates/firefly-plugins/tests/plugin_auto_retry_test.rs`

- [ ] **Step 1: Write failing integration test for `auto-retry` through full Rust proxy + QuickJS**

Create `crates/firefly-plugins/tests/plugin_auto_retry_test.rs` testing:
1. Mock upstream returns `429` twice with `Retry-After: 1` (or 100ms config), then `200` → client gets `200`, `LiveStateManager` records `attempt == 3`, `retries == 2`, `rate_limit_kind == "concurrency"`.
2. Mock upstream returns HTTP `200` SSE containing inline `rate_limit_exceeded` error event before any output → retries and succeeds on next attempt.
3. Exponential backoff respects `maxDelayMs` cap and `maxRetries` budget (`0` disables retries).

- [ ] **Step 2: Run test to verify failure**

Run: `cargo test -p firefly-plugins --test plugin_auto_retry_test`
Expected: FAIL.

- [ ] **Step 3: Implement `plugins/auto-retry/` (`manifest.json` with `displayName: "智能自动重试"`, Chinese `description`, `configSchema`, and `src/index.ts`) and build bundle**

Implement `classifyAttempt`:
- Checks configured `retryStatuses` (default `[429, 502, 503, 504, 529]`), built-in & custom regex patterns (`rate limit`, `high demand`, `overloaded`, `session_concurrency_limit`), and pre-connect network errors (`maxConnectionRetries`, default `2`).
- Computes delay (`fixed` or `exponential` with `baseDelayMs`, `maxDelayMs`, optional `jitter`), preferring valid `Retry-After`.
- Classifies `rateLimitKind` (`tokens` / `requests` / `concurrency` / `quota` / `unknown`) and calls `ctx.state.report({ phase: "retrying", attempt, retries, retryInMs, reason, rateLimitKind, message })`.
- Run `pnpm build:plugins` and embed `plugins/auto-retry/dist/index.js` + `manifest.json` + `README.md` in `builtin.rs`.

- [ ] **Step 4: Run tests to verify pass**

Run: `pnpm build:plugins && cargo test -p firefly-plugins --test plugin_auto_retry_test`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add plugins/auto-retry/ crates/firefly-plugins/
git commit -m "feat(plugins): add built-in auto-retry plugin with live retry telemetry"
```

---

### Task 8: Built-in Plugin 2 — `codex-compat`（Codex 协议兼容）

**Files:**
- Create: `plugins/codex-compat/manifest.json`
- Create: `plugins/codex-compat/README.md`
- Create: `plugins/codex-compat/src/index.ts`
- Modify: `crates/firefly-plugins/src/builtin.rs`
- Test: `crates/firefly-plugins/tests/plugin_codex_compat_test.rs`

- [ ] **Step 1: Write failing integration tests porting key edge cases from `codex-api-compat`**

Create `crates/firefly-plugins/tests/plugin_codex_compat_test.rs` testing:
1. `POST /responses` is rewritten to `/v1/responses` while preserving exact raw bytes (including `encrypted_content`, `previous_response_id`, `item_reference`).
2. `invalid_encrypted_content` (including when paired with HTTP 429 + rate limit text) uses independent `encrypted_content` bucket capped at `maxEncryptedContentRetries: 2` and **never escalates** into `auto-retry`'s infinite rate-limit retries; `/responses/compact` is never retried for encrypted content.
3. HTTP 200 `text/html` returns `upstream_protocol_error`; JSON numeric `error.code: 429` is normalized to `"429"`.
4. Upstream SSE `event: error` converts to `event: response.failed`; JSON terminal Response arriving after SSE heartbeat converts to `event: response.completed`.
5. `onEnrichDiagnostics` extracts `thread-id` UUID, resolves title from mock `session_index.jsonl` with control characters stripped, and records `encryptedReasoningItems` / `compactionItems` counts without logging prompt text or ciphertext.

- [ ] **Step 2: Run test to verify failure**

Run: `cargo test -p firefly-plugins --test plugin_codex_compat_test`
Expected: FAIL.

- [ ] **Step 3: Implement `plugins/codex-compat/` (`displayName: "Codex 协议兼容"`, Chinese `description`, `configSchema`, `src/index.ts`) and build bundle**

Port exact matching rules from `D:\Kai\Project\JavaScript\codex-api-compat\encrypted-context.mjs`, `diagnostics.mjs`, `session-titles.mjs`, and `server.mjs` onto Firefly's 6 hooks + `ctx.fs.readText` (with 1s fingerprint cache in module scope & 250ms timeout). Run `pnpm build:plugins` and register in `builtin.rs`.

- [ ] **Step 4: Run tests to verify pass**

Run: `pnpm build:plugins && cargo test -p firefly-plugins --test plugin_codex_compat_test`
Expected: PASS (all 5 integration tests pass, including coexistence with `auto-retry`).

- [ ] **Step 5: Commit**

```bash
git add plugins/codex-compat/ crates/firefly-plugins/
git commit -m "feat(plugins): add built-in codex-compat plugin migrating codex-api-compat"
```

---

### Task 9: Built-in Plugin 3 — `anyrouter-websearch`（AnyRouter 搜索复活）

**Files:**
- Create: `plugins/anyrouter-websearch/manifest.json`
- Create: `plugins/anyrouter-websearch/README.md`
- Create: `plugins/anyrouter-websearch/src/index.ts`
- Modify: `crates/firefly-plugins/src/builtin.rs`
- Test: `crates/firefly-plugins/tests/plugin_anyrouter_websearch_test.rs`

- [ ] **Step 1: Write failing integration tests**

Create `crates/firefly-plugins/tests/plugin_anyrouter_websearch_test.rs` testing:
1. Regular `POST /v1/messages` (without `web_search_*` tool) passes straight through to mock Anthropic endpoint untouched.
2. `POST /v1/messages` containing `tools: [{ type: "web_search_20250305", name: "web_search" }]` intercepts, calls mock `/v1beta/models/gemini-4-neon:generateContent` with `tools: [{ google_search: {} }]` using site auth header, resolves `vertexaisearch` 302 redirect to real URL (and falls back cleanly on timeout/error), applies `allowed_domains`/`blocked_domains`, and returns a valid Anthropic SSE stream containing `message_start`, `server_tool_use`, `input_json_delta`, `web_search_tool_result`, `text`, `message_delta`, `message_stop`.
3. When mock Gemini returns transient `429` once then `200`, the plugin retries and succeeds while reporting live status.
4. When original request sets `"stream": false`, returns standard non-streaming Anthropic JSON `message`.

- [ ] **Step 2: Run test to verify failure**

Run: `cargo test -p firefly-plugins --test plugin_anyrouter_websearch_test`
Expected: FAIL.

- [ ] **Step 3: Implement `plugins/anyrouter-websearch/` (`displayName: "AnyRouter 搜索复活"`, Chinese `description`, `configSchema`, `src/index.ts`) and build bundle**

Run `pnpm build:plugins` and embed in `builtin.rs`.

- [ ] **Step 4: Run tests to verify pass**

Run: `pnpm build:plugins && cargo test -p firefly-plugins --test plugin_anyrouter_websearch_test`
Expected: PASS (all 4 integration tests pass).

- [ ] **Step 5: Commit**

```bash
git add plugins/anyrouter-websearch/ crates/firefly-plugins/
git commit -m "feat(plugins): add built-in anyrouter-websearch plugin reviving Anthropic web_search via Gemini"
```

---

### Task 10: ZIP Packaging, Pure-HTTPS GitHub Installer, Async Update Checker & Rollback (`firefly-plugins`)

**Files:**
- Create: `crates/firefly-plugins/src/package.rs`
- Create: `crates/firefly-plugins/src/github.rs`
- Modify: `crates/firefly-plugins/src/lib.rs`
- Test: `crates/firefly-plugins/tests/distribution_test.rs`

- [ ] **Step 1: Write failing tests for ZIP export/import, SHA-256 verification, pure-HTTPS GitHub install/fallback, async update checking, and rollback**

Create `crates/firefly-plugins/tests/distribution_test.rs` using local mock HTTP server simulating GitHub Releases API and `raw.githubusercontent.com`:
1. Export built-in plugin to `.zip`, tamper 1 byte → import rejects SHA-256 mismatch; untouched `.zip` imports and hot-reloads cleanly.
2. Install plugin via pure-HTTPS GitHub mock (Releases ZIP asset path and raw fallback path) without invoking `gh`.
3. Async `check_updates()` respects 10-min cache debounce, bounded concurrency (4), per-source timeout, and detects newer semver version.
4. `update_plugin()` atomically replaces plugin and saves backup in `plugin-backups/<id>/<old-ver>/`; `rollback_plugin()` restores previous version and hot-reloads.

- [ ] **Step 2: Run test to verify failure**

Run: `cargo test -p firefly-plugins --test distribution_test`
Expected: FAIL.

- [ ] **Step 3: Implement `package.rs` and `github.rs`**

- `package.rs`: ZIP pack (`manifest.json`, `index.js`, optional `README.md`, `checksums.json`), validate + safe path extraction (reject ZipSlip `..`), atomic swap + backup + rollback.
- `github.rs`: configurable API/raw base URLs (defaults `https://api.github.com` & `https://raw.githubusercontent.com`, overridable for tests), uses global proxy + optional Bearer PAT, `tokio::sync::Semaphore(4)` concurrency cap, 8s timeout, SQLite `update_cache` 10-minute debounce.

- [ ] **Step 4: Run tests to verify pass**

Run: `cargo test -p firefly-plugins --test distribution_test`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add crates/firefly-plugins/
git commit -m "feat(plugins): add ZIP packaging, pure-HTTPS GitHub installer, async updater, and rollback"
```

---

### Task 11: Versioned Local Control API (`/api/v1/*`) & Debug/Replay Engine (`firefly-core`)

**Files:**
- Create: `crates/firefly-core/src/control_api.rs`
- Modify: `crates/firefly-core/src/lib.rs`
- Modify: `crates/firefly-plugins/src/lib.rs` (implement `PluginAdmin` trait consumed by Control API)
- Test: `crates/firefly-core/tests/control_api_test.rs`

- [ ] **Step 1: Write failing integration tests for Control API auth, CRUD, SDK self-docs, live SSE, logs, and debug/replay**

Create `crates/firefly-core/tests/control_api_test.rs` covering:
1. Missing/wrong Bearer token returns `401 Unauthorized`.
2. `GET /api/v1/system/info` returns `apiVersion: "1.0"` and `capabilities` list; `GET /api/v1/system/metrics` returns RSS memory, active connections, QuickJS pool stats.
3. Sites CRUD + `POST /api/v1/sites/:id/activate` + `POST /api/v1/sites/:id/probe`.
4. Plugins list (with Chinese `displayName`/`description`), `PUT /api/v1/plugins/:id/config`, `GET /api/v1/plugins/:id/export`, `POST /api/v1/plugins/check-updates` (non-blocking job/cached response), reload/update/rollback.
5. `GET /api/v1/sdk/overview`, `/types`, `/manifest-schema`, `/examples`, `/examples/anyrouter-websearch`.
6. `GET /api/v1/logs`, `GET /api/v1/logs/:reqId`, `POST /api/v1/debug/validate-plugin`, `POST /api/v1/debug/test-pipeline`, `POST /api/v1/debug/replay`.

- [ ] **Step 2: Run test to verify failure**

Run: `cargo test -p firefly-core --test control_api_test`
Expected: FAIL.

- [ ] **Step 3: Implement `control_api.rs` and `PluginAdmin` bridge**

Wire all endpoint groups cleanly into `axum::Router` on `127.0.0.1:<controlPort>` with Bearer token middleware, structured JSON error envelope `{ "error": { "code", "message", "details" } }`, and SSE `/api/v1/live/stream`.

- [ ] **Step 4: Run tests to verify pass**

Run: `cargo test -p firefly-core --test control_api_test`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add crates/firefly-core/ crates/firefly-plugins/
git commit -m "feat(core): add versioned /api/v1 Control API, SDK self-docs, and debug/replay engine"
```

---

### Task 12: Agent Harness CLI (`firefly-cli`) & Official Skill (`skill/firefly/SKILL.md`)

**Files:**
- Create: `crates/firefly-cli/src/client.rs`
- Create: `crates/firefly-cli/src/scaffold.rs`
- Create: `crates/firefly-cli/src/skill.rs`
- Modify: `crates/firefly-cli/src/main.rs`
- Create: `skill/firefly/SKILL.md`
- Test: `crates/firefly-cli/tests/cli_test.rs`

- [ ] **Step 1: Write failing CLI tests**

Create `crates/firefly-cli/tests/cli_test.rs` verifying:
1. `firefly status --json`, `firefly site list --json`, `firefly plugin list --json`, `firefly sdk types --json` against a running in-process test Control API server.
2. `firefly plugin scaffold <tempdir> --id my-plugin --protocol anthropic` creates valid `manifest.json`, `src/index.ts`, `package.json`, `README.md`.
3. `firefly plugin validate <tempdir> --json` validates the scaffolded plugin via Control API.
4. `firefly skill install --dest <tempdir>` installs `SKILL.md` cleanly.

- [ ] **Step 2: Run test to verify failure**

Run: `cargo test -p firefly-cli --test cli_test`
Expected: FAIL.

- [ ] **Step 3: Implement `firefly-cli` and `skill/firefly/SKILL.md`**

Commands implemented in `firefly-cli`:
- `serve` (headless daemon mode — starts proxy + control server without GUI, writes `runtime.json`)
- `status`, `live [--watch]`, `logs`, `trace <req-id>`
- `site list|show|add|activate|probe|remove`
- `plugin list|show|reload|enable|disable|config|install|pack|check-updates|update|rollback|scaffold|validate`
- `sdk overview|types|schema|examples [id]`
- `debug test|replay`
- `skill install [--target claude|agents] [--dest <dir>]`
Global `--json` flag and `--data-dir <path>` override.

Write `skill/firefly/SKILL.md` with clear instructions for Agent Harnesses (troubleshooting proxy/upstream errors via `status`/`live`/`logs`/`trace` and end-to-end plugin authoring via `sdk` → `scaffold` → `validate` → `reload` → `debug test`/`replay`).

- [ ] **Step 4: Run tests to verify pass**

Run: `cargo test -p firefly-cli --test cli_test`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add crates/firefly-cli/ skill/
git commit -m "feat(cli): add Agent Harness CLI (--json) and official Firefly SKILL.md"
```

---

### Task 13: Tauri 2 Desktop Shell (Tray + Destroy-on-Close) & Polished React Console (`src-tauri` + `ui`)

**Files:**
- Create: `ui/package.json`, `ui/vite.config.ts`, `ui/tsconfig.json`, `ui/index.html`, `ui/src/index.css`
- Create: `ui/src/api/client.ts`
- Create: `ui/src/components/Layout.tsx`, `LiveRequestBar.tsx`, `SchemaForm.tsx`, `PluginCard.tsx`
- Create: `ui/src/pages/LivePage.tsx`, `SitesPage.tsx`, `PluginsPage.tsx`, `LogsPage.tsx`, `SettingsPage.tsx`
- Create: `ui/src/App.tsx`, `ui/src/main.tsx`
- Create: `ui/src/__tests__/SchemaForm.test.tsx`, `ui/src/__tests__/PluginsPage.test.tsx`
- Create: `src-tauri/Cargo.toml`, `src-tauri/build.rs`, `src-tauri/tauri.conf.json`, `src-tauri/capabilities/default.json`, `src-tauri/icons/` (generated valid PNG/ICO icons)
- Create: `src-tauri/src/main.rs`, `src-tauri/src/lib.rs`

- [ ] **Step 1: Scaffold `ui/` with React 19, Tailwind CSS 4, Lucide icons, Vite 6, Vitest & Testing Library**

Write failing UI tests first:
- `SchemaForm.test.tsx`: verifies JSON Schema (`string`, `number`, `boolean`, `enum`, `array`) renders Chinese labels/descriptions and emits typed config changes.
- `PluginsPage.test.tsx`: verifies Chinese `displayName` & `description` render immediately on mount while `check-updates` runs asynchronously in the background and illuminates the update badge without blocking initial render.

- [ ] **Step 2: Run UI tests to verify failure**

Run: `pnpm install && pnpm --dir ui test`
Expected: FAIL.

- [ ] **Step 3: Build the 5 polished views (`Live`, `Sites`, `Plugins`, `Logs`, `Settings`)**

Design aesthetic: crisp dark/light adaptive console inspired by Magpie & CC-Switch — subtle warm amber Firefly accent glow for active/retrying indicators, clean slate surfaces, tabular monospace metrics, drag-sortable site plugin chains, auto-generated `SchemaForm`, ZIP drag-and-drop & pure-HTTPS GitHub install dialog, async non-blocking update badges on `PluginsPage`, slide-over trace timeline drawer on `LogsPage`, and lightweight mode toggle on `SettingsPage`.

- [ ] **Step 4: Run UI tests & production build**

Run: `pnpm --dir ui test && pnpm --dir ui build`
Expected: All Vitest tests PASS and `ui/dist/` builds cleanly.

- [ ] **Step 5: Implement Tauri 2 shell (`src-tauri/`) with system tray & destroy-on-close lightweight mode**

Key behaviors in `src-tauri/src/lib.rs`:
- Starts `firefly-core` proxy & control API inside Tauri's async runtime on app boot; exposes `get_runtime_info` Tauri command returning `{ proxyPort, controlPort, token }` to the frontend.
- Builds system tray with `TrayIconBuilder`:
  - Dynamic tooltip subscribed to `LiveStateManager` (shows idle summary or `Firefly · 重试中 1 个请求 (anyrouter #3 · 2.1s 后重试)`).
  - Menu: open console, active site radio/quick-switch items, reload plugins, quit.
  - Left-click tray: if `"main"` window exists, focus it; if destroyed (lightweight mode), recreate via `WebviewWindowBuilder::new(app, "main", WebviewUrl::App("index.html".into()))`.
- Window close handler (`on_window_event`): when `lightweight_tray_mode` is enabled, intercept `CloseRequested`, call `api.prevent_close()` and `window.destroy()` to release the entire WebView2 process; in `app.run(...)`, intercept `RunEvent::ExitRequested` (unless explicit quit flag is set) and call `api.prevent_exit()` so the Rust engine stays alive in tray at ~15–30 MB RAM.

- [ ] **Step 6: Verify Tauri backend builds cleanly**

Run: `cargo check --manifest-path src-tauri/Cargo.toml`
Expected: Compiles with exit code 0.

- [ ] **Step 7: Commit**

```bash
git add ui/ src-tauri/ pnpm-lock.yaml
git commit -m "feat(desktop): add Tauri 2 tray shell with destroy-on-close lightweight mode and React console"
```

---

### Task 14: End-to-End Live Verification, Bilingual Docs & GitHub Open-Source Release

**Files:**
- Create: `README.md` (English, linking to `README.zh-CN.md`)
- Create: `README.zh-CN.md` (Chinese, linking to `README.md`)

- [ ] **Step 1: Run full automated test suites across Rust, SDK, and UI**

Run:
```bash
pnpm build:plugins
cargo test --workspace
cargo build --manifest-path src-tauri/Cargo.toml
pnpm --dir ui test
pnpm --dir ui build
```
Expected: All tests pass and all binaries (`firefly` CLI + Tauri desktop app) compile cleanly.

- [ ] **Step 2: Real end-to-end smoke test (including live `anyrouter-websearch` verification)**

Start `firefly serve` with a temporary data dir configured with `anyrouter` site + `anyrouter-websearch` + `auto-retry`, send a real Anthropic `web_search_20250305` request through `http://127.0.0.1:<proxyPort>/s/anyrouter/v1/messages`, and verify:
- Returns HTTP 200 valid Anthropic SSE stream with `server_tool_use` + `web_search_tool_result` + `text`.
- `firefly logs --json` and `firefly trace <id> --json` show sanitized diagnostics with zero API key leakage.
- Stop temporary daemon and delete temporary data dir.

- [ ] **Step 3: Write polished bilingual `README.md` & `README.zh-CN.md` and audit git history for secrets**

Ensure both READMEs cover: project overview (Firefly / 萤火), architecture diagram, features (3 protocols, lightweight destroy-WebView tray mode, isomorphic QuickJS plugins, built-in plugins, pure-HTTPS GitHub distribution, Agent Harness CLI + Skill), quickstart, plugin development guide, and MIT license.
Run `git status` and grep staged/committed files to verify zero API keys, personal tokens, or local configs exist anywhere in the repo.

- [ ] **Step 4: Commit docs & publish open-source repository to GitHub**

```bash
git add README.md README.zh-CN.md
git commit -m "docs: add bilingual English and Chinese README"
gh repo create hunxuankai/firefly --public --source . --remote origin --push \
  --description "Firefly (萤火) — Lightweight local multi-site AI proxy platform with QuickJS plugin runtime, auto-retry, Codex compat & WebSearch revival | 轻量级本地多站点 AI 代理与插件基座"
gh repo edit hunxuankai/firefly \
  --add-topic ai-proxy --add-topic llm-gateway --add-topic tauri --add-topic rust \
  --add-topic claude-code --add-topic codex --add-topic quickjs --add-topic plugins
```
Expected: Public repo live at `https://github.com/hunxuankai/firefly` with bilingual README and About description.
