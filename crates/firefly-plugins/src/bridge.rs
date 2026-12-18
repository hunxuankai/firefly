//! Rust-side host capability bridge exposed to QuickJS plugin hooks.
//!
//! Enforces capability permissions (`upstream_fetch`, `site_auth_delegate`, `storage`,
//! `fs_read_whitelist`), site auth delegation without ever exposing raw API keys to JS,
//! filesystem whitelist canonicalization & timeouts, and cancellation propagation.

use std::collections::{HashMap, HashSet};
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::Utc;
use firefly_core::config::{AuthMode, SiteConfig};
use firefly_core::db::Database;
use firefly_core::live::{LivePatch, LiveStateManager};
use firefly_core::protocol::{Protocol, detect_protocol};
use firefly_core::proxy::SiteClientPool;
use futures::StreamExt;
use rquickjs::prelude::{Async, Func};
use rquickjs::{Ctx, Exception, Function, Object};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;
use url::Url;
use uuid::Uuid;

const DEFAULT_HTTP_TIMEOUT_MS: u64 = 30_000;
const MIN_HTTP_TIMEOUT_MS: u64 = 100;
const MAX_HTTP_TIMEOUT_MS: u64 = 120_000;
const MAX_SLEEP_MS: u64 = 120_000;
const MAX_HTTP_FETCH_BODY_BYTES: usize = 16 * 1024 * 1024;
const MAX_FS_READ_BYTES: u64 = 8 * 1024 * 1024;
const FS_READ_TIMEOUT_MS: u64 = 250;
const ACCESS_DENIED_WHITELIST_ERR: &str = "Access denied: path is outside fs_read_whitelist";

/// Shared host dependencies injected into every plugin hook bridge.
#[derive(Clone)]
pub struct BridgeDeps {
    pub db: Database,
    pub live: LiveStateManager,
    pub clients: Arc<SiteClientPool>,
    pub global_proxy: Option<String>,
    pub fs_whitelist_roots: Vec<PathBuf>,
    pub metrics: Arc<Mutex<HashMap<String, u64>>>,
}

impl BridgeDeps {
    /// Creates [`BridgeDeps`] with default `fs_whitelist_roots` set to `[~/.codex]`.
    pub fn new(
        db: Database,
        live: LiveStateManager,
        clients: Arc<SiteClientPool>,
        global_proxy: Option<String>,
    ) -> Self {
        let default_codex_root = dirs::home_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join(".codex");
        Self {
            db,
            live,
            clients,
            global_proxy,
            fs_whitelist_roots: vec![default_codex_root],
            metrics: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    /// Overrides the allowed filesystem whitelist roots (useful for tests or custom environments).
    pub fn with_fs_whitelist_roots(mut self, roots: Vec<PathBuf>) -> Self {
        self.fs_whitelist_roots = roots;
        self
    }

    /// Returns a snapshot of recorded plugin metric counters.
    pub fn metrics_snapshot(&self) -> HashMap<String, u64> {
        self.metrics
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .clone()
    }
}

/// Per-invocation bridge state bound to a single plugin execution.
#[derive(Clone)]
pub struct HookBridgeState {
    pub plugin_id: String,
    pub permissions: HashSet<String>,
    pub site: SiteConfig,
    pub request_id: String,
    pub protocol: Protocol,
    pub cancel: CancellationToken,
    pub deps: BridgeDeps,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct HttpFetchOptions {
    #[serde(default)]
    url: Option<String>,
    #[serde(default)]
    path: Option<String>,
    #[serde(default)]
    method: Option<String>,
    #[serde(default)]
    headers: HashMap<String, String>,
    #[serde(default)]
    body: Option<Value>,
    #[serde(default)]
    use_site_base_url: bool,
    #[serde(default)]
    use_site_auth: bool,
    #[serde(default = "default_true")]
    use_site_proxy: bool,
    #[serde(default = "default_true")]
    follow_redirects: bool,
    #[serde(default)]
    timeout_ms: Option<u64>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct FsReadOptions {
    #[serde(default)]
    max_bytes: Option<usize>,
    #[serde(default)]
    tail_bytes: Option<usize>,
}

#[derive(Debug, Default, Deserialize)]
struct JsLivePatch {
    #[serde(default)]
    phase: Option<String>,
    #[serde(default)]
    attempt: Option<u32>,
    #[serde(default)]
    retries: Option<u32>,
    #[serde(default, alias = "retryInMs")]
    retry_in_ms: Option<u64>,
    #[serde(default, alias = "clearRetryIn")]
    clear_retry_in: bool,
    #[serde(default, alias = "sessionId")]
    session_id: Option<String>,
    #[serde(default, alias = "sessionTitle")]
    session_title: Option<String>,
    #[serde(default)]
    reason: Option<String>,
    #[serde(default, alias = "rateLimitKind")]
    rate_limit_kind: Option<String>,
    #[serde(default)]
    message: Option<String>,
}

impl From<JsLivePatch> for LivePatch {
    fn from(p: JsLivePatch) -> Self {
        Self {
            phase: p.phase,
            attempt: p.attempt,
            retries: p.retries,
            retry_in_ms: p.retry_in_ms,
            clear_retry_in: p.clear_retry_in,
            session_id: p.session_id,
            session_title: p.session_title,
            reason: p.reason,
            rate_limit_kind: p.rate_limit_kind,
            message: p.message,
            ..Default::default()
        }
    }
}

/// Builds a fresh JS host bridge object for a single plugin hook invocation.
pub fn build_host_object<'js>(
    ctx: &Ctx<'js>,
    state: HookBridgeState,
) -> rquickjs::Result<Object<'js>> {
    let host = Object::new(ctx.clone())?;

    // 1. Async httpFetch
    let http_state = state.clone();
    let http_fetch = Function::new(
        ctx.clone(),
        Async(move |ctx: Ctx<'js>, options_json: String| {
            let state = http_state.clone();
            async move {
                match execute_http_fetch(&state, &options_json).await {
                    Ok(json_str) => Ok(json_str),
                    Err(msg) => Err(Exception::throw_message(&ctx, &msg)),
                }
            }
        }),
    )?;
    host.set("httpFetch", http_fetch)?;

    // 2. Sync stateReport
    let report_state = state.clone();
    host.set(
        "stateReport",
        Func::from(move |patch_json: String| {
            match serde_json::from_str::<JsLivePatch>(&patch_json) {
                Ok(patch) => {
                    report_state
                        .deps
                        .live
                        .update(&report_state.request_id, patch.into());
                }
                Err(err) => {
                    tracing::warn!(
                        plugin_id = %report_state.plugin_id,
                        request_id = %report_state.request_id,
                        error = %err,
                        "invalid state.report patch JSON"
                    );
                }
            }
        }),
    )?;

    // 3. Sync storage KV (get / set / delete)
    let kv_get_state = state.clone();
    host.set(
        "kvGet",
        Func::from(move |ctx: Ctx<'js>, key: String| -> rquickjs::Result<Option<String>> {
            if !kv_get_state.permissions.contains("storage") {
                return Err(Exception::throw_message(&ctx, "Permission denied: storage"));
            }
            kv_get_state
                .deps
                .db
                .kv_get(&kv_get_state.plugin_id, &key)
                .map_err(|err| Exception::throw_message(&ctx, &format!("storage.get failed: {err}")))
        }),
    )?;

    let kv_set_state = state.clone();
    host.set(
        "kvSet",
        Func::from(move |ctx: Ctx<'js>, key: String, val: String| -> rquickjs::Result<()> {
            if !kv_set_state.permissions.contains("storage") {
                return Err(Exception::throw_message(&ctx, "Permission denied: storage"));
            }
            kv_set_state
                .deps
                .db
                .kv_set(&kv_set_state.plugin_id, &key, &val)
                .map_err(|err| Exception::throw_message(&ctx, &format!("storage.set failed: {err}")))
        }),
    )?;

    let kv_del_state = state.clone();
    host.set(
        "kvDelete",
        Func::from(move |ctx: Ctx<'js>, key: String| -> rquickjs::Result<bool> {
            if !kv_del_state.permissions.contains("storage") {
                return Err(Exception::throw_message(&ctx, "Permission denied: storage"));
            }
            kv_del_state
                .deps
                .db
                .kv_delete(&kv_del_state.plugin_id, &key)
                .map_err(|err| {
                    Exception::throw_message(&ctx, &format!("storage.delete failed: {err}"))
                })
        }),
    )?;

    // 4. Async fsReadText
    let fs_state = state.clone();
    let fs_read_text = Function::new(
        ctx.clone(),
        Async(move |ctx: Ctx<'js>, path: String, opts_json: String| {
            let state = fs_state.clone();
            async move {
                match execute_fs_read_text(&state, &path, &opts_json).await {
                    Ok(content) => Ok(content),
                    Err(msg) => Err(Exception::throw_message(&ctx, &msg)),
                }
            }
        }),
    )?;
    host.set("fsReadText", fs_read_text)?;

    // 5. Sync log
    let log_state = state.clone();
    host.set(
        "log",
        Func::from(move |level: String, message: String, meta_json: String| {
            let meta = if meta_json.is_empty() {
                None
            } else {
                Some(meta_json.as_str())
            };
            match level.as_str() {
                "debug" => tracing::debug!(
                    plugin_id = %log_state.plugin_id,
                    request_id = %log_state.request_id,
                    meta = ?meta,
                    "{message}"
                ),
                "warn" => tracing::warn!(
                    plugin_id = %log_state.plugin_id,
                    request_id = %log_state.request_id,
                    meta = ?meta,
                    "{message}"
                ),
                "error" => tracing::error!(
                    plugin_id = %log_state.plugin_id,
                    request_id = %log_state.request_id,
                    meta = ?meta,
                    "{message}"
                ),
                _ => tracing::info!(
                    plugin_id = %log_state.plugin_id,
                    request_id = %log_state.request_id,
                    meta = ?meta,
                    "{message}"
                ),
            }
        }),
    )?;

    // 6. Sync metricsInc
    let metrics_state = state.clone();
    host.set(
        "metricsInc",
        Func::from(move |name: String, delta: u64| {
            let mut map = metrics_state
                .deps
                .metrics
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            let entry = map.entry(name).or_insert(0);
            *entry = entry.saturating_add(delta);
        }),
    )?;

    // 7. Utils (uuid, nowMs, async sleep)
    host.set("uuid", Func::from(|| Uuid::new_v4().to_string()))?;
    host.set("nowMs", Func::from(|| Utc::now().timestamp_millis() as f64))?;

    let sleep_cancel = state.cancel.clone();
    let sleep_fn = Function::new(
        ctx.clone(),
        Async(move |ms: f64| {
            let cancel = sleep_cancel.clone();
            async move {
                if !ms.is_finite() || ms <= 0.0 || cancel.is_cancelled() {
                    return;
                }
                let clamped_ms = ms.min(MAX_SLEEP_MS as f64).round() as u64;
                if clamped_ms == 0 {
                    return;
                }
                tokio::select! {
                    biased;
                    _ = cancel.cancelled() => {}
                    _ = tokio::time::sleep(Duration::from_millis(clamped_ms)) => {}
                }
            }
        }),
    )?;
    host.set("sleep", sleep_fn)?;

    Ok(host)
}

/// Builds the sanitized `site` JSON object exposed to JS (NEVER contains `api_key`).
pub fn sanitized_site_for_js(site: &SiteConfig) -> Value {
    let has_proxy = site
        .proxy_url
        .as_deref()
        .map(str::trim)
        .is_some_and(|s| !s.is_empty());
    json!({
        "id": site.id,
        "name": site.name,
        "baseUrl": site.base_url,
        "protocols": site.protocols,
        "hasProxy": has_proxy,
    })
}

async fn execute_http_fetch(state: &HookBridgeState, options_json: &str) -> Result<String, String> {
    if !state.permissions.contains("upstream_fetch") {
        return Err("Permission denied: upstream_fetch".to_string());
    }

    let opts: HttpFetchOptions = serde_json::from_str(options_json)
        .map_err(|err| format!("Invalid http.fetch options: {err}"))?;

    if opts.use_site_auth && !state.permissions.contains("site_auth_delegate") {
        return Err("Permission denied: site_auth_delegate".to_string());
    }

    let target_url_str = resolve_fetch_url(&state.site.base_url, &opts)?;
    let parsed_url = Url::parse(&target_url_str)
        .map_err(|err| format!("Invalid http.fetch URL '{target_url_str}': {err}"))?;
    if !matches!(parsed_url.scheme(), "http" | "https") {
        return Err(format!(
            "Unsupported http.fetch URL scheme '{}'",
            parsed_url.scheme()
        ));
    }

    if opts.use_site_auth {
        let site_base_url = Url::parse(state.site.base_url.trim()).map_err(|err| {
            format!("Security error: useSiteAuth requires a valid site baseUrl: {err}")
        })?;
        if !matches!(site_base_url.scheme(), "http" | "https")
            || parsed_url.origin() != site_base_url.origin()
        {
            return Err(
                "Security error: useSiteAuth is only permitted for the site's origin".to_string(),
            );
        }
    }

    let effective_proxy = if opts.use_site_proxy {
        state
            .site
            .proxy_url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                state
                    .deps
                    .global_proxy
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            })
    } else {
        None
    };

    // Never follow redirects when delegating site credentials so Authorization / x-api-key /
    // x-goog-api-key can never leak to a cross-origin redirect target.
    let follow_redirects = opts.follow_redirects && !opts.use_site_auth;
    let client = state
        .deps
        .clients
        .fetch_client(effective_proxy, follow_redirects)
        .map_err(|err| format!("Failed to get HTTP client: {err}"))?;

    let method_str = opts.method.as_deref().unwrap_or("GET").to_ascii_uppercase();
    let method = reqwest::Method::from_bytes(method_str.as_bytes())
        .map_err(|err| format!("Invalid HTTP method '{method_str}': {err}"))?;

    let mut headers: HashMap<String, String> = HashMap::new();
    for (k, v) in opts.headers {
        headers.insert(k.to_ascii_lowercase(), v);
    }

    // Request uncompressed response by default because SiteClientPool disables auto-decompression.
    headers
        .entry("accept-encoding".to_string())
        .or_insert_with(|| "identity".to_string());

    if opts.use_site_auth
        && state.site.auth_mode == AuthMode::UseSiteKey
        && let Some(key) = state
            .site
            .api_key
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
    {
        headers.remove("authorization");
        headers.remove("x-api-key");
        headers.remove("x-goog-api-key");

        let target_protocol = match detect_protocol(parsed_url.path()) {
            Protocol::Unknown => state.protocol,
            detected => detected,
        };

        match target_protocol {
            Protocol::Anthropic => {
                headers.insert("x-api-key".into(), key.to_string());
                headers.insert("authorization".into(), format!("Bearer {key}"));
            }
            Protocol::Gemini => {
                headers.insert("x-goog-api-key".into(), key.to_string());
                headers.insert("authorization".into(), format!("Bearer {key}"));
            }
            Protocol::OpenAi | Protocol::Unknown => {
                headers.insert("authorization".into(), format!("Bearer {key}"));
            }
        }
    }

    let mut req_builder = client.request(method, parsed_url.clone());
    for (k, v) in &headers {
        req_builder = req_builder.header(k.as_str(), v.as_str());
    }

    if let Some(body) = opts.body {
        match body {
            Value::Null => {}
            Value::String(s) => {
                req_builder = req_builder.body(s);
            }
            other => {
                let serialized = serde_json::to_string(&other)
                    .map_err(|err| format!("Failed to serialize request body: {err}"))?;
                req_builder = req_builder.body(serialized);
            }
        }
    }

    let timeout_ms = opts
        .timeout_ms
        .unwrap_or(DEFAULT_HTTP_TIMEOUT_MS)
        .clamp(MIN_HTTP_TIMEOUT_MS, MAX_HTTP_TIMEOUT_MS);
    let deadline = tokio::time::Instant::now() + Duration::from_millis(timeout_ms);

    let send_res = tokio::select! {
        biased;
        _ = state.cancel.cancelled() => {
            return Ok(fetch_error_json("Request cancelled"));
        }
        _ = tokio::time::sleep_until(deadline) => {
            return Ok(fetch_error_json(&format!("http.fetch timed out after {timeout_ms}ms")));
        }
        res = req_builder.send() => res,
    };

    let resp = match send_res {
        Ok(r) => r,
        Err(err) => {
            return Ok(fetch_error_json(&err.to_string()));
        }
    };

    let status = resp.status();
    let mut resp_headers: HashMap<String, String> = HashMap::new();
    for (k, v) in resp.headers() {
        if let Ok(val) = v.to_str() {
            let lower = k.as_str().to_ascii_lowercase();
            resp_headers
                .entry(lower)
                .and_modify(|existing| {
                    existing.push_str(", ");
                    existing.push_str(val);
                })
                .or_insert_with(|| val.to_string());
        }
    }

    let mut body_buf = Vec::new();
    let mut stream = resp.bytes_stream();
    loop {
        let next = tokio::select! {
            biased;
            _ = state.cancel.cancelled() => {
                return Ok(fetch_error_json("Request cancelled while reading response body"));
            }
            _ = tokio::time::sleep_until(deadline) => {
                return Ok(fetch_error_json(&format!("http.fetch body timed out after {timeout_ms}ms")));
            }
            chunk = stream.next() => chunk,
        };

        match next {
            Some(Ok(chunk)) => {
                if body_buf.len().saturating_add(chunk.len()) > MAX_HTTP_FETCH_BODY_BYTES {
                    return Ok(fetch_error_json("http.fetch response body exceeded 16 MiB limit"));
                }
                body_buf.extend_from_slice(&chunk);
            }
            Some(Err(err)) => {
                return Ok(fetch_error_json(&format!(
                    "Failed reading response body: {err}"
                )));
            }
            None => break,
        }
    }

    let body_text = String::from_utf8_lossy(&body_buf).into_owned();
    Ok(json!({
        "ok": status.is_success(),
        "status": status.as_u16(),
        "headers": resp_headers,
        "bodyText": body_text,
    })
    .to_string())
}

fn fetch_error_json(err: &str) -> String {
    json!({
        "ok": false,
        "status": 0,
        "headers": {},
        "bodyText": "",
        "error": err,
    })
    .to_string()
}

fn resolve_fetch_url(site_base_url: &str, opts: &HttpFetchOptions) -> Result<String, String> {
    if opts.use_site_base_url {
        let base = site_base_url.trim().trim_end_matches('/');
        if base.is_empty() {
            return Err("Site baseUrl is empty".to_string());
        }
        let rel = opts
            .path
            .as_deref()
            .or(opts.url.as_deref())
            .unwrap_or("");
        if rel.is_empty() {
            return Ok(base.to_string());
        }
        let trimmed_rel = rel.trim_start_matches('/');
        return Ok(format!("{base}/{trimmed_rel}"));
    }

    if let Some(url) = opts.url.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        return Ok(url.to_string());
    }

    if let Some(path) = opts.path.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        let base = site_base_url.trim().trim_end_matches('/');
        if base.is_empty() {
            return Err("http.fetch requires url or non-empty site baseUrl".to_string());
        }
        return Ok(format!("{base}/{}", path.trim_start_matches('/')));
    }

    Err("http.fetch requires either 'url' or 'path'".to_string())
}

async fn execute_fs_read_text(
    state: &HookBridgeState,
    raw_path: &str,
    opts_json: &str,
) -> Result<String, String> {
    if !state.permissions.contains("fs_read_whitelist") {
        return Err("Permission denied: fs_read_whitelist".to_string());
    }

    let opts: FsReadOptions = if opts_json.trim().is_empty() {
        FsReadOptions::default()
    } else {
        serde_json::from_str(opts_json)
            .map_err(|err| format!("Invalid fs.readText options: {err}"))?
    };

    if is_unc_or_verbatim_path(raw_path) {
        return Err(ACCESS_DENIED_WHITELIST_ERR.to_string());
    }

    let expanded = expand_tilde(raw_path)?;
    if expanded
        .to_str()
        .is_some_and(is_unc_or_verbatim_path)
    {
        return Err(ACCESS_DENIED_WHITELIST_ERR.to_string());
    }
    let roots = state.deps.fs_whitelist_roots.clone();

    let blocking_fut = tokio::task::spawn_blocking(move || read_whitelisted_file(&expanded, &roots, &opts));

    match tokio::time::timeout(Duration::from_millis(FS_READ_TIMEOUT_MS), blocking_fut).await {
        Ok(Ok(res)) => res,
        Ok(Err(join_err)) => Err(format!("fs.readText worker failed: {join_err}")),
        Err(_) => Err(format!("fs.readText timed out after {FS_READ_TIMEOUT_MS}ms")),
    }
}

fn is_unc_or_verbatim_path(raw: &str) -> bool {
    let trimmed = raw.trim();
    trimmed.starts_with(r"\\")
        || trimmed.starts_with("//")
        || trimmed.starts_with(r"/\")
        || trimmed.starts_with(r"\/")
}

fn expand_tilde(raw: &str) -> Result<PathBuf, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("fs.readText path must be non-empty".to_string());
    }
    if trimmed == "~" {
        return dirs::home_dir().ok_or_else(|| "Unable to resolve home directory".to_string());
    }
    if let Some(rest) = trimmed
        .strip_prefix("~/")
        .or_else(|| trimmed.strip_prefix("~\\"))
    {
        let home = dirs::home_dir().ok_or_else(|| "Unable to resolve home directory".to_string())?;
        return Ok(home.join(rest));
    }
    Ok(PathBuf::from(trimmed))
}

fn read_whitelisted_file(
    target: &Path,
    whitelist_roots: &[PathBuf],
    opts: &FsReadOptions,
) -> Result<String, String> {
    let canonical_target = std::fs::canonicalize(target)
        .map_err(|_| ACCESS_DENIED_WHITELIST_ERR.to_string())?;

    let mut allowed = false;
    for root in whitelist_roots {
        if let Ok(canonical_root) = std::fs::canonicalize(root)
            && canonical_target.starts_with(&canonical_root)
        {
            allowed = true;
            break;
        }
    }

    if !allowed {
        return Err(ACCESS_DENIED_WHITELIST_ERR.to_string());
    }

    let file = std::fs::File::open(&canonical_target)
        .map_err(|_| ACCESS_DENIED_WHITELIST_ERR.to_string())?;
    let meta = file
        .metadata()
        .map_err(|err| format!("Failed to stat file: {err}"))?;
    if !meta.is_file() {
        return Err("Access denied: target is not a regular file".to_string());
    }
    if meta.len() > MAX_FS_READ_BYTES {
        return Err(format!("File exceeds 8 MiB limit ({} bytes)", meta.len()));
    }

    let mut bytes = Vec::with_capacity(meta.len().min(MAX_FS_READ_BYTES) as usize);
    file.take(MAX_FS_READ_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|err| format!("Failed to read file: {err}"))?;
    if bytes.len() as u64 > MAX_FS_READ_BYTES {
        return Err(format!(
            "File exceeds 8 MiB limit (> {MAX_FS_READ_BYTES} bytes)"
        ));
    }

    let text = String::from_utf8_lossy(&bytes);
    let mut slice: &str = text.as_ref();

    if let Some(tail) = opts.tail_bytes
        && tail > 0
        && slice.len() > tail
    {
        let start = slice.ceil_char_boundary(slice.len() - tail);
        slice = &slice[start..];
    }

    if let Some(max_b) = opts.max_bytes
        && max_b > 0
        && slice.len() > max_b
    {
        let end = slice.floor_char_boundary(max_b);
        slice = &slice[..end];
    }

    Ok(slice.to_string())
}
