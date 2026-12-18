//! Versioned local Control API (`/api/v1/*`), decoupled [`PluginAdmin`] trait,
//! SDK self-documentation endpoints, live SSE stream, and debug/replay engine.

use std::collections::{HashMap, HashSet};
use std::convert::Infallible;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use async_trait::async_trait;
use axum::Router;
use axum::body::Body;
use axum::extract::{DefaultBodyLimit, FromRequest, Path as AxumPath, Query, Request, State};
use axum::http::header::{ACCEPT, AUTHORIZATION, CONTENT_DISPOSITION, CONTENT_TYPE, HeaderName};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode};
use axum::middleware::{self, Next};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::Json;
use bytes::Bytes;
use chrono::{DateTime, Duration as ChronoDuration, Local, NaiveTime, SecondsFormat, TimeZone, Utc};
use futures::stream::{self, Stream};
use http_body_util::{BodyExt, Limited};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Map, Value, json};
use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System};
use tokio::net::TcpListener;
use tokio::task::JoinHandle;
use tokio_stream::StreamExt as _;
use tokio_stream::wrappers::BroadcastStream;
use tokio_stream::wrappers::errors::BroadcastStreamRecvError;
use tokio_util::sync::CancellationToken;
use tower::ServiceExt as _;
use tower_http::cors::{AllowOrigin, CorsLayer};
use url::Url;
use uuid::Uuid;

use crate::VERSION;
use crate::client_source::{HeaderOnlyClientSourceResolver, SystemClientSourceResolver};
use crate::config::{AppConfig, AuthMode, ConfigStore, RuntimeInfo, SiteConfig, SitePluginBinding};
use crate::db::{DailyStats, Database, LogQueryFilter, LogSortOrder};
use crate::hooks::{
    AttemptDecision, AttemptFailureInput, DiagnosticsEnrichment, DiagnosticsInput, HookContextInfo,
    HookResult, PluginDispatcher, PluginExecutionRecord, RequestHookAction, RequestHookInput,
    ResponseBodyAction, ResponseHeadersAction, SseEventAction,
};
use crate::live::{LiveEvent, LiveStateManager};
use crate::protocol::detect_protocol;
use crate::proxy::{ProxyState, SiteClientPool, router as proxy_router};
use crate::sse::SseFrame;
use crate::terminal_tasks::{
    DEFAULT_IDLE_GAP_MS, TerminalTaskSort, aggregate_terminal_tasks, format_utc_ms,
    sample_from_live_request, sample_from_log_row,
};

/// Control API protocol version returned by `GET /api/v1/system/info`.
pub const CONTROL_API_VERSION: &str = "1.0";

/// Maximum accepted ZIP upload size for `POST /api/v1/plugins/install/zip` (10 MiB).
pub const MAX_ZIP_UPLOAD_BYTES: usize = 10 * 1024 * 1024;

/// Maximum upstream response body bytes captured by `POST /api/v1/debug/test-pipeline` when `executeUpstream` is true.
const MAX_DEBUG_RESPONSE_BYTES: usize = 2 * 1024 * 1024;

/// Timeout for upstream site reachability probes (`POST /api/v1/sites/{id}/probe`).
const SITE_PROBE_TIMEOUT: Duration = Duration::from_secs(8);

/// Keep-alive interval for `GET /api/v1/live/stream`.
const LIVE_SSE_KEEPALIVE_INTERVAL: Duration = Duration::from_secs(15);

/// Capability list advertised by `GET /api/v1/system/info`.
pub const SYSTEM_CAPABILITIES: &[&str] = &[
    "sites",
    "plugins",
    "plugins.zip",
    "plugins.github_https",
    "plugins.async_updates",
    "plugins.rollback",
    "sdk.self_docs",
    "live.sse",
    "logs.trace",
    "debug.validate",
    "debug.test_pipeline",
    "debug.replay",
    "settings",
];

// ============================================================================
// Decoupled PluginAdmin Trait & Serializable DTOs
// ============================================================================

/// Upstream repository metadata attached to a plugin manifest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginRepositoryDto {
    #[serde(rename = "type")]
    pub repo_type: String,
    pub repo: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subdir: Option<String>,
}

/// Cached or live update status for a plugin.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginUpdateStatusDto {
    pub plugin_id: String,
    pub current_version: String,
    pub latest_version: Option<String>,
    pub has_update: bool,
    pub checking: bool,
    pub checked_at: Option<String>,
    pub download_url: Option<String>,
    pub error: Option<String>,
}

/// Summary representation of an installed or built-in plugin.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginSummaryDto {
    pub id: String,
    pub version: String,
    pub name: String,
    pub display_name: String,
    pub description: String,
    pub author: Option<String>,
    pub tags: Vec<String>,
    pub protocols: Vec<String>,
    pub hooks: Vec<String>,
    pub permissions: Vec<String>,
    /// Origin: `"builtin"`, `"local"`, or `"github"`.
    pub source: String,
    pub builtin_override: bool,
    pub enabled: bool,
    pub repository: Option<PluginRepositoryDto>,
    pub config_schema: Value,
    pub default_config: Value,
    pub global_config: Option<Value>,
    pub has_readme: bool,
    pub backups: Vec<String>,
    pub update_status: Option<PluginUpdateStatusDto>,
}

/// Detailed representation of a plugin including its Markdown `README.md`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginDetailDto {
    #[serde(flatten)]
    pub summary: PluginSummaryDto,
    pub readme: Option<String>,
}

/// Telemetry snapshot of the embedded QuickJS worker pool.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PoolMetricsDto {
    pub pool_size: usize,
    pub active_workers: usize,
    pub total_invocations: u64,
    pub rotations: u64,
    pub timeouts: u64,
    pub errors: u64,
}

/// Reference SDK plugin example exported via `/api/v1/sdk/examples`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SdkExampleDto {
    pub id: String,
    pub display_name: String,
    pub description: String,
    pub manifest: Value,
    pub source_ts: String,
    pub readme: String,
}

/// Summary item returned by `GET /api/v1/sdk/examples`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SdkExampleSummaryDto {
    pub id: String,
    pub display_name: String,
    pub description: String,
}

/// Result of validating a local plugin directory or `.zip` package.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginValidationDto {
    pub valid: bool,
    pub manifest: Option<Value>,
    pub errors: Vec<String>,
    pub warnings: Vec<String>,
}

/// Administrative plugin lifecycle & SDK documentation interface implemented by
/// `firefly_plugins::PluginManager` and consumed by the Control API.
#[async_trait]
pub trait PluginAdmin: Send + Sync {
    fn list_plugins(&self) -> Vec<PluginSummaryDto>;
    fn get_plugin(&self, id: &str) -> Option<PluginDetailDto>;
    fn pool_metrics(&self) -> PoolMetricsDto;
    async fn reload_all(&self) -> Result<usize>;
    async fn reload_plugin(&self, id: &str) -> Result<PluginSummaryDto>;
    async fn export_plugin_zip(&self, id: &str) -> Result<(String, Vec<u8>)>;
    async fn install_from_zip(
        &self,
        zip_bytes: Vec<u8>,
        overwrite: bool,
    ) -> Result<PluginSummaryDto>;
    async fn install_from_github(
        &self,
        spec: &str,
        overwrite: bool,
    ) -> Result<PluginSummaryDto>;
    async fn check_updates(&self, force: bool, blocking: bool) -> Vec<PluginUpdateStatusDto>;
    async fn update_plugin(&self, id: &str) -> Result<PluginSummaryDto>;
    async fn rollback_plugin(
        &self,
        id: &str,
        version: Option<&str>,
    ) -> Result<PluginSummaryDto>;
    async fn validate_plugin_dir_or_zip(&self, path: &Path) -> Result<PluginValidationDto>;
    fn sdk_overview(&self) -> Value;
    fn sdk_types(&self) -> String;
    fn sdk_manifest_schema(&self) -> Value;
    fn sdk_examples(&self) -> Vec<SdkExampleDto>;
    fn sdk_example(&self, id: &str) -> Option<SdkExampleDto>;
}

/// No-op [`PluginAdmin`] implementation suitable for unit tests in `firefly-core`.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoopPluginAdmin;

#[async_trait]
impl PluginAdmin for NoopPluginAdmin {
    fn list_plugins(&self) -> Vec<PluginSummaryDto> {
        Vec::new()
    }

    fn get_plugin(&self, _id: &str) -> Option<PluginDetailDto> {
        None
    }

    fn pool_metrics(&self) -> PoolMetricsDto {
        PoolMetricsDto::default()
    }

    async fn reload_all(&self) -> Result<usize> {
        Ok(0)
    }

    async fn reload_plugin(&self, id: &str) -> Result<PluginSummaryDto> {
        Err(anyhow::anyhow!("plugin '{id}' not found"))
    }

    async fn export_plugin_zip(&self, id: &str) -> Result<(String, Vec<u8>)> {
        Err(anyhow::anyhow!("plugin '{id}' not found"))
    }

    async fn install_from_zip(
        &self,
        _zip_bytes: Vec<u8>,
        _overwrite: bool,
    ) -> Result<PluginSummaryDto> {
        Err(anyhow::anyhow!("plugin manager is not configured"))
    }

    async fn install_from_github(
        &self,
        _spec: &str,
        _overwrite: bool,
    ) -> Result<PluginSummaryDto> {
        Err(anyhow::anyhow!("plugin manager is not configured"))
    }

    async fn check_updates(&self, _force: bool, _blocking: bool) -> Vec<PluginUpdateStatusDto> {
        Vec::new()
    }

    async fn update_plugin(&self, id: &str) -> Result<PluginSummaryDto> {
        Err(anyhow::anyhow!("plugin '{id}' not found"))
    }

    async fn rollback_plugin(
        &self,
        id: &str,
        _version: Option<&str>,
    ) -> Result<PluginSummaryDto> {
        Err(anyhow::anyhow!("plugin '{id}' not found"))
    }

    async fn validate_plugin_dir_or_zip(&self, path: &Path) -> Result<PluginValidationDto> {
        Ok(PluginValidationDto {
            valid: false,
            manifest: None,
            errors: vec![format!(
                "plugin manager is not configured to validate {}",
                path.display()
            )],
            warnings: Vec::new(),
        })
    }

    fn sdk_overview(&self) -> Value {
        json!({
            "apiVersion": CONTROL_API_VERSION,
            "hostVersion": VERSION,
            "hooks": [
                "onRequest",
                "classifyAttempt",
                "onResponseHeaders",
                "onSseEvent",
                "onResponseBody",
                "onEnrichDiagnostics"
            ],
            "permissions": [
                "upstream_fetch",
                "site_auth_delegate",
                "storage",
                "fs_read_whitelist"
            ]
        })
    }

    fn sdk_types(&self) -> String {
        "// @firefly/plugin-sdk types are provided by firefly-plugins\n".to_string()
    }

    fn sdk_manifest_schema(&self) -> Value {
        json!({
            "title": "Firefly Plugin Manifest",
            "type": "object"
        })
    }

    fn sdk_examples(&self) -> Vec<SdkExampleDto> {
        Vec::new()
    }

    fn sdk_example(&self, _id: &str) -> Option<SdkExampleDto> {
        None
    }
}

// ============================================================================
// ControlState & Error Envelope
// ============================================================================

/// Shared state for the `/api/v1/*` local Control API router.
#[derive(Clone)]
pub struct ControlState {
    pub config_store: Arc<ConfigStore>,
    pub config: Arc<RwLock<AppConfig>>,
    pub clients: Arc<SiteClientPool>,
    pub db: Database,
    pub live: LiveStateManager,
    pub dispatcher: Arc<dyn PluginDispatcher>,
    pub plugins: Arc<dyn PluginAdmin>,
    pub auth_token: String,
    pub proxy_addr: String,
    pub started_at: String,
    pub started_instant: Instant,
}

impl ControlState {
    fn proxy_url(&self) -> String {
        let trimmed = self.proxy_addr.trim();
        if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
            trimmed.to_string()
        } else {
            format!("http://{trimmed}")
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct ApiErrorBody {
    pub code: String,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub details: Option<Value>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ApiErrorEnvelope {
    pub error: ApiErrorBody,
}

/// Structured HTTP API error rendered as `{"error": {"code", "message", "details?"}}`.
#[derive(Debug)]
pub struct ApiError {
    pub status: StatusCode,
    pub code: String,
    pub message: String,
    pub details: Option<Value>,
}

impl ApiError {
    pub fn new(
        status: StatusCode,
        code: impl Into<String>,
        message: impl Into<String>,
    ) -> Self {
        Self {
            status,
            code: code.into(),
            message: message.into(),
            details: None,
        }
    }

    pub fn with_details(mut self, details: Value) -> Self {
        self.details = Some(details);
        self
    }

    pub fn bad_request(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, code, message)
    }

    pub fn unauthorized(message: impl Into<String>) -> Self {
        Self::new(StatusCode::UNAUTHORIZED, "unauthorized", message)
    }

    pub fn not_found(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self::new(StatusCode::NOT_FOUND, code, message)
    }

    pub fn conflict(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self::new(StatusCode::CONFLICT, code, message)
    }

    pub fn payload_too_large(message: impl Into<String>) -> Self {
        Self::new(StatusCode::PAYLOAD_TOO_LARGE, "payload_too_large", message)
    }

    pub fn internal(message: impl Into<String>) -> Self {
        Self::new(StatusCode::INTERNAL_SERVER_ERROR, "internal_error", message)
    }

    fn from_plugin_error(err: anyhow::Error) -> Self {
        let msg = format!("{err:#}");
        let lower = msg.to_ascii_lowercase();
        if lower.contains("already installed") {
            Self::conflict("plugin_already_installed", msg)
        } else if lower.contains("not found") || lower.contains("is not installed") || lower.contains("no backup") {
            Self::not_found("plugin_not_found", msg)
        } else if lower.contains("invalid")
            || lower.contains("unsupported")
            || lower.contains("mismatched")
            || lower.contains("missing")
            || lower.contains("unsafe")
            || lower.contains("checksum")
            || lower.contains("does not declare")
            || lower.contains("must ")
            || lower.contains("exceeds")
            || lower.contains("failed js validation")
            || lower.contains("did not export")
        {
            Self::bad_request("plugin_error", msg)
        } else {
            Self::internal(msg)
        }
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (
            self.status,
            Json(ApiErrorEnvelope {
                error: ApiErrorBody {
                    code: self.code,
                    message: self.message,
                    details: self.details,
                },
            }),
        )
            .into_response()
    }
}

/// Custom JSON extractor that converts deserialization rejections into [`ApiError`].
struct ApiJson<T>(T);

impl<S, T> FromRequest<S> for ApiJson<T>
where
    S: Send + Sync,
    T: serde::de::DeserializeOwned,
{
    type Rejection = ApiError;

    async fn from_request(req: Request, state: &S) -> Result<Self, Self::Rejection> {
        match Json::<T>::from_request(req, state).await {
            Ok(Json(val)) => Ok(Self(val)),
            Err(rejection) => Err(ApiError::bad_request(
                "invalid_json",
                rejection.body_text(),
            )),
        }
    }
}

// ============================================================================
// Router & Middleware
// ============================================================================

/// Builds the Axum router for the versioned local Control API (`/api/v1/*`).
pub fn router(state: ControlState) -> Router {
    let install_zip_route =
        post(install_plugin_zip).layer(DefaultBodyLimit::disable());

    Router::new()
        // System
        .route("/api/v1/system/info", get(get_system_info))
        .route("/api/v1/system/metrics", get(get_system_metrics))
        .route(
            "/api/v1/system/settings",
            get(get_system_settings).put(update_system_settings),
        )
        .route("/api/v1/system/reload", post(reload_system))
        // Sites
        .route("/api/v1/sites", get(list_sites).post(create_site))
        .route(
            "/api/v1/sites/{id}",
            get(get_site).put(update_site).delete(delete_site),
        )
        .route("/api/v1/sites/{id}/activate", post(activate_site))
        .route("/api/v1/sites/{id}/probe", post(probe_site))
        // Plugins
        .route("/api/v1/plugins", get(list_plugins))
        .route("/api/v1/plugins/install/zip", install_zip_route)
        .route("/api/v1/plugins/install/github", post(install_plugin_github))
        .route("/api/v1/plugins/check-updates", post(check_plugin_updates))
        .route("/api/v1/plugins/{id}", get(get_plugin))
        .route("/api/v1/plugins/{id}/config", put(update_plugin_config))
        .route("/api/v1/plugins/{id}/reload", post(reload_plugin))
        .route("/api/v1/plugins/{id}/export", get(export_plugin_zip))
        .route("/api/v1/plugins/{id}/update", post(update_plugin))
        .route("/api/v1/plugins/{id}/rollback", post(rollback_plugin))
        // SDK Self-Documentation
        .route("/api/v1/sdk/overview", get(get_sdk_overview))
        .route("/api/v1/sdk/types", get(get_sdk_types))
        .route("/api/v1/sdk/manifest-schema", get(get_sdk_manifest_schema))
        .route("/api/v1/sdk/examples", get(get_sdk_examples))
        .route("/api/v1/sdk/examples/{id}", get(get_sdk_example))
        // Live State
        .route("/api/v1/live", get(get_live_snapshot))
        .route("/api/v1/live/stream", get(stream_live_events))
        .route("/api/v1/live/{req_id}/retry-now", post(live_retry_now))
        .route("/api/v1/live/{req_id}/cancel", post(live_cancel))
        // Logs & Trace
        .route("/api/v1/logs", get(query_logs).delete(clear_logs))
        .route("/api/v1/logs/{req_id}", get(get_log_trace))
        .route("/api/v1/terminals/tasks", get(get_terminal_tasks))
        // Debug & Replay
        .route("/api/v1/debug/validate-plugin", post(debug_validate_plugin))
        .route("/api/v1/debug/test-pipeline", post(debug_test_pipeline))
        .route("/api/v1/debug/replay", post(debug_replay))
        .fallback(handle_not_found)
        .layer(middleware::from_fn_with_state(
            state.clone(),
            bearer_auth_middleware,
        ))
        .layer(build_cors_layer())
        .with_state(state)
}

async fn handle_not_found() -> ApiError {
    ApiError::not_found("not_found", "API endpoint not found")
}

fn build_cors_layer() -> CorsLayer {
    CorsLayer::new()
        .allow_origin(AllowOrigin::predicate(|origin, _| {
            let Ok(origin_str) = origin.to_str() else {
                return false;
            };
            is_allowed_local_origin(origin_str)
        }))
        .allow_methods([
            Method::GET,
            Method::POST,
            Method::PUT,
            Method::DELETE,
            Method::PATCH,
            Method::OPTIONS,
        ])
        .allow_headers([AUTHORIZATION, CONTENT_TYPE, ACCEPT])
}

fn is_allowed_local_origin(origin: &str) -> bool {
    let Ok(parsed) = Url::parse(origin) else {
        return false;
    };
    if !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.query().is_some()
        || parsed.fragment().is_some()
        || !matches!(parsed.path(), "" | "/")
    {
        return false;
    }
    let scheme = parsed.scheme();
    let Some(host) = parsed.host_str() else {
        return false;
    };
    match scheme {
        "tauri" => host.eq_ignore_ascii_case("localhost"),
        "http" | "https" => {
            host.eq_ignore_ascii_case("localhost")
                || host.eq_ignore_ascii_case("tauri.localhost")
                || host == "127.0.0.1"
                || host == "[::1]"
                || host == "::1"
        }
        _ => false,
    }
}

/// Constant-time byte slice comparison to avoid timing side channels on bearer token verification.
fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    std::hint::black_box(diff) == 0
}

fn extract_bearer_token(headers: &HeaderMap) -> Option<&str> {
    let raw = headers.get(AUTHORIZATION)?.to_str().ok()?;
    let trimmed = raw.trim();
    if trimmed.len() >= 7 && trimmed[..7].eq_ignore_ascii_case("bearer ") {
        let token = trimmed[7..].trim();
        if !token.is_empty() {
            return Some(token);
        }
    }
    None
}

fn extract_query_token(uri: &axum::http::Uri) -> Option<String> {
    let query = uri.query()?;
    for (k, v) in url::form_urlencoded::parse(query.as_bytes()) {
        if k == "token" {
            let trimmed = v.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

async fn bearer_auth_middleware(
    State(state): State<ControlState>,
    req: Request,
    next: Next,
) -> Response {
    if state.auth_token.is_empty() {
        return ApiError::unauthorized("Control API authentication token is not configured")
            .into_response();
    }

    let provided_token: Option<String> = if req.headers().contains_key(AUTHORIZATION) {
        extract_bearer_token(req.headers()).map(str::to_string)
    } else if req.method() == Method::GET && req.uri().path() == "/api/v1/live/stream" {
        extract_query_token(req.uri())
    } else {
        None
    };

    let authorized = provided_token
        .as_deref()
        .is_some_and(|tok| constant_time_eq(tok.as_bytes(), state.auth_token.as_bytes()));

    if !authorized {
        return ApiError::unauthorized("Invalid or missing bearer token").into_response();
    }

    next.run(req).await
}

// ============================================================================
// Helper: Transactional Config Update & Validation
// ============================================================================

async fn update_config_atomically<F, R>(state: &ControlState, mutator: F) -> Result<R, ApiError>
where
    F: FnOnce(&mut AppConfig) -> Result<R, ApiError> + Send + 'static,
    R: Send + 'static,
{
    let config_lock = state.config.clone();
    let config_store = state.config_store.clone();
    tokio::task::spawn_blocking(move || {
        let mut guard = config_lock
            .write()
            .unwrap_or_else(|poison| poison.into_inner());
        let mut candidate = guard.clone();
        let out = mutator(&mut candidate)?;
        config_store
            .save(&candidate)
            .map_err(|err| ApiError::internal(format!("failed to persist config.json: {err:#}")))?;
        *guard = candidate;
        Ok(out)
    })
    .await
    .map_err(|err| ApiError::internal(format!("config update task failed: {err}")))?
}

fn is_valid_site_slug(id: &str) -> bool {
    let bytes = id.as_bytes();
    if bytes.is_empty() || bytes.len() > 64 {
        return false;
    }
    let first = bytes[0];
    if !(first.is_ascii_lowercase() || first.is_ascii_digit()) {
        return false;
    }
    bytes[1..]
        .iter()
        .all(|&b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
}

fn validate_http_url(raw: &str, field: &str) -> Result<String, ApiError> {
    let trimmed = raw.trim();
    let parsed = Url::parse(trimmed).map_err(|err| {
        ApiError::bad_request("invalid_url", format!("invalid {field} '{trimmed}': {err}"))
    })?;
    if parsed.scheme() != "http" && parsed.scheme() != "https" {
        return Err(ApiError::bad_request(
            "invalid_url",
            format!("{field} must use http:// or https:// scheme"),
        ));
    }
    if parsed.host_str().is_none() {
        return Err(ApiError::bad_request(
            "invalid_url",
            format!("{field} must contain a valid host"),
        ));
    }
    Ok(trimmed.trim_end_matches('/').to_string())
}

fn validate_proxy_url(raw: &str, field: &str) -> Result<String, ApiError> {
    let trimmed = raw.trim();
    let parsed = Url::parse(trimmed).map_err(|err| {
        ApiError::bad_request(
            "invalid_proxy_url",
            format!("invalid {field} '{trimmed}': {err}"),
        )
    })?;
    if !matches!(parsed.scheme(), "http" | "https" | "socks5" | "socks5h") {
        return Err(ApiError::bad_request(
            "invalid_proxy_url",
            format!("{field} must use http, https, socks5, or socks5h scheme"),
        ));
    }
    if parsed.host_str().is_none() {
        return Err(ApiError::bad_request(
            "invalid_proxy_url",
            format!("{field} must contain a valid host"),
        ));
    }
    Ok(trimmed.to_string())
}

/// Deserializes a JSON field into `Option<Option<String>>` so omitted (`None`),
/// explicit `null` (`Some(None)`), and string (`Some(Some(s))`) are distinguished.
fn deserialize_nullable_string<'de, D>(deserializer: D) -> Result<Option<Option<String>>, D::Error>
where
    D: Deserializer<'de>,
{
    Ok(Some(Option::<String>::deserialize(deserializer)?))
}

/// Deserializes a JSON field into `Option<Option<Value>>` so omitted (`None`),
/// explicit `null` (`Some(None)`), and non-null JSON values (`Some(Some(v))`) are distinguished.
fn deserialize_nullable_value<'de, D>(deserializer: D) -> Result<Option<Option<Value>>, D::Error>
where
    D: Deserializer<'de>,
{
    let val = Value::deserialize(deserializer)?;
    if val.is_null() {
        Ok(Some(None))
    } else {
        Ok(Some(Some(val)))
    }
}

fn sanitize_settings(cfg: &AppConfig) -> Value {
    let non_empty_gh = cfg
        .github_token
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    json!({
        "proxy_host": cfg.proxy_host,
        "proxy_port": cfg.proxy_port,
        "control_port": cfg.control_port,
        "default_proxy_url": cfg.default_proxy_url,
        "lightweight_tray_mode": cfg.lightweight_tray_mode,
        "launch_at_login": cfg.launch_at_login,
        "has_github_token": non_empty_gh.is_some(),
        "github_token_masked": non_empty_gh.map(crate::config::mask_secret),
        "log_retention_days": cfg.log_retention_days,
        "log_max_rows": cfg.log_max_rows,
        "max_request_body_bytes": cfg.max_request_body_bytes,
    })
}

fn current_process_rss_bytes() -> u64 {
    let pid = Pid::from_u32(std::process::id());
    let mut system = System::new();
    system.refresh_processes_specifics(
        ProcessesToUpdate::Some(&[pid]),
        true,
        ProcessRefreshKind::nothing().with_memory(),
    );
    system.process(pid).map(|p| p.memory()).unwrap_or(0)
}

fn elapsed_ms(started: Instant) -> u64 {
    u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX)
}

// ============================================================================
// 1. System Endpoints
// ============================================================================

async fn get_system_info(State(state): State<ControlState>) -> Json<Value> {
    let active_site_id = state
        .config
        .read()
        .unwrap_or_else(|poison| poison.into_inner())
        .active_site_id
        .clone();

    Json(json!({
        "app": "firefly",
        "displayName": "萤火",
        "version": VERSION,
        "apiVersion": CONTROL_API_VERSION,
        "proxyUrl": state.proxy_url(),
        "startedAt": state.started_at,
        "uptimeMs": elapsed_ms(state.started_instant),
        "activeSiteId": active_site_id,
        "capabilities": SYSTEM_CAPABILITIES,
    }))
}

async fn get_system_metrics(State(state): State<ControlState>) -> Result<Json<Value>, ApiError> {
    let db = state.db.clone();
    let (rss_bytes, today) = tokio::task::spawn_blocking(move || {
        let rss = current_process_rss_bytes();
        let stats = db.stats_today().unwrap_or_else(|err| {
            tracing::warn!(error = %err, "failed to query today's stats");
            DailyStats::default()
        });
        (rss, stats)
    })
    .await
    .map_err(|err| ApiError::internal(format!("metrics collection task failed: {err}")))?;

    let live_snap = state.live.status_snapshot();
    let quickjs = state.plugins.pool_metrics();

    Ok(Json(json!({
        "rssBytes": rss_bytes,
        "uptimeMs": elapsed_ms(state.started_instant),
        "activeRequests": live_snap.active_count,
        "retryingRequests": live_snap.retrying_count,
        "today": today,
        "quickjs": quickjs,
    })))
}

async fn get_system_settings(State(state): State<ControlState>) -> Json<Value> {
    let cfg = state
        .config
        .read()
        .unwrap_or_else(|poison| poison.into_inner())
        .clone();
    Json(sanitize_settings(&cfg))
}

#[derive(Debug, Deserialize)]
struct UpdateSettingsRequest {
    #[serde(default, alias = "proxyHost")]
    proxy_host: Option<String>,
    #[serde(default, alias = "proxyPort")]
    proxy_port: Option<u16>,
    #[serde(default, alias = "controlPort")]
    control_port: Option<u16>,
    #[serde(
        default,
        alias = "defaultProxyUrl",
        deserialize_with = "deserialize_nullable_string"
    )]
    default_proxy_url: Option<Option<String>>,
    #[serde(default, alias = "lightweightTrayMode")]
    lightweight_tray_mode: Option<bool>,
    #[serde(default, alias = "launchAtLogin")]
    launch_at_login: Option<bool>,
    #[serde(default, alias = "githubToken")]
    github_token: Option<String>,
    #[serde(default, alias = "clearGithubToken")]
    clear_github_token: Option<bool>,
    #[serde(default, alias = "logRetentionDays")]
    log_retention_days: Option<u32>,
    #[serde(default, alias = "logMaxRows")]
    log_max_rows: Option<usize>,
    #[serde(default, alias = "maxRequestBodyBytes")]
    max_request_body_bytes: Option<usize>,
}

async fn update_system_settings(
    State(state): State<ControlState>,
    ApiJson(req): ApiJson<UpdateSettingsRequest>,
) -> Result<Json<Value>, ApiError> {
    let updated = update_config_atomically(&state, move |cfg| {
        if let Some(host) = req.proxy_host {
            let trimmed = host.trim();
            if trimmed.is_empty() {
                return Err(ApiError::bad_request(
                    "invalid_settings",
                    "proxy_host must not be empty",
                ));
            }
            cfg.proxy_host = trimmed.to_string();
        }
        if let Some(port) = req.proxy_port {
            if port == 0 {
                return Err(ApiError::bad_request(
                    "invalid_settings",
                    "proxy_port must be > 0",
                ));
            }
            cfg.proxy_port = port;
        }
        if let Some(port) = req.control_port {
            if port == 0 {
                return Err(ApiError::bad_request(
                    "invalid_settings",
                    "control_port must be > 0",
                ));
            }
            cfg.control_port = port;
        }
        if let Some(proxy_opt) = req.default_proxy_url {
            match proxy_opt {
                None => cfg.default_proxy_url = None,
                Some(raw) if raw.trim().is_empty() => cfg.default_proxy_url = None,
                Some(raw) => {
                    cfg.default_proxy_url = Some(validate_proxy_url(&raw, "default_proxy_url")?);
                }
            }
        }
        if let Some(v) = req.lightweight_tray_mode {
            cfg.lightweight_tray_mode = v;
        }
        if let Some(v) = req.launch_at_login {
            cfg.launch_at_login = v;
        }
        if req.clear_github_token == Some(true) {
            cfg.github_token = None;
        } else if let Some(tok) = req.github_token {
            let trimmed = tok.trim();
            if !trimmed.is_empty() {
                cfg.github_token = Some(trimmed.to_string());
            }
        }
        if let Some(days) = req.log_retention_days {
            cfg.log_retention_days = days;
        }
        if let Some(max_rows) = req.log_max_rows {
            if max_rows == 0 {
                return Err(ApiError::bad_request(
                    "invalid_settings",
                    "log_max_rows must be >= 1",
                ));
            }
            cfg.log_max_rows = max_rows;
        }
        if let Some(max_body) = req.max_request_body_bytes {
            if max_body < 1024 {
                return Err(ApiError::bad_request(
                    "invalid_settings",
                    "max_request_body_bytes must be >= 1024",
                ));
            }
            cfg.max_request_body_bytes = max_body;
        }
        Ok(sanitize_settings(cfg))
    })
    .await?;

    state.clients.invalidate_all();
    Ok(Json(updated))
}

async fn reload_system(State(state): State<ControlState>) -> Result<Json<Value>, ApiError> {
    let store = state.config_store.clone();
    let config_lock = state.config.clone();
    let sites_count = tokio::task::spawn_blocking(move || -> Result<usize, ApiError> {
        let reloaded = store
            .load_or_default()
            .map_err(|err| ApiError::internal(format!("failed to reload config.json: {err:#}")))?;
        let count = reloaded.sites.len();
        let mut guard = config_lock
            .write()
            .unwrap_or_else(|poison| poison.into_inner());
        *guard = reloaded;
        Ok(count)
    })
    .await
    .map_err(|err| ApiError::internal(format!("reload task failed: {err}")))??;

    state.clients.invalidate_all();
    let plugins_count = state
        .plugins
        .reload_all()
        .await
        .map_err(ApiError::from_plugin_error)?;

    Ok(Json(json!({
        "ok": true,
        "sitesCount": sites_count,
        "pluginsCount": plugins_count,
    })))
}

// ============================================================================
// 2. Sites Endpoints
// ============================================================================

async fn list_sites(State(state): State<ControlState>) -> Json<Value> {
    let cfg = state
        .config
        .read()
        .unwrap_or_else(|poison| poison.into_inner());
    let sites: Vec<_> = cfg.sites.iter().map(SiteConfig::public_view).collect();
    Json(json!({
        "sites": sites,
        "activeSiteId": cfg.active_site_id,
        "proxyUrl": state.proxy_url(),
    }))
}

#[derive(Debug, Deserialize)]
struct CreateSiteRequest {
    id: String,
    name: String,
    #[serde(alias = "baseUrl")]
    base_url: String,
    #[serde(default)]
    protocols: Vec<String>,
    #[serde(default, alias = "authMode")]
    auth_mode: AuthMode,
    #[serde(default, alias = "apiKey")]
    api_key: Option<String>,
    #[serde(default, alias = "proxyUrl")]
    proxy_url: Option<String>,
    #[serde(default)]
    plugins: Vec<SitePluginBinding>,
}

async fn create_site(
    State(state): State<ControlState>,
    ApiJson(req): ApiJson<CreateSiteRequest>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let id = req.id.trim().to_string();
    if !is_valid_site_slug(&id) {
        return Err(ApiError::bad_request(
            "invalid_site_id",
            format!("invalid site id '{id}': must match ^[a-z0-9][a-z0-9_-]{{0,63}}$"),
        ));
    }
    let name = req.name.trim().to_string();
    if name.is_empty() {
        return Err(ApiError::bad_request(
            "invalid_site_name",
            "site name must not be empty",
        ));
    }
    let base_url = validate_http_url(&req.base_url, "base_url")?;
    let proxy_url = match req.proxy_url {
        Some(raw) if !raw.trim().is_empty() => Some(validate_proxy_url(&raw, "proxy_url")?),
        _ => None,
    };
    let api_key = req
        .api_key
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    let site = SiteConfig {
        id: id.clone(),
        name,
        base_url,
        protocols: req.protocols,
        auth_mode: req.auth_mode,
        api_key,
        proxy_url,
        plugins: req.plugins,
    };

    let view = update_config_atomically(&state, move |cfg| {
        if cfg.sites.iter().any(|s| s.id == site.id) {
            return Err(ApiError::conflict(
                "site_already_exists",
                format!("site '{}' already exists", site.id),
            ));
        }
        let view = site.public_view();
        cfg.sites.push(site);
        Ok(view)
    })
    .await?;

    state.clients.invalidate_all();
    Ok((StatusCode::CREATED, Json(json!(view))))
}

async fn get_site(
    State(state): State<ControlState>,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<Value>, ApiError> {
    let cfg = state
        .config
        .read()
        .unwrap_or_else(|poison| poison.into_inner());
    let site = cfg
        .sites
        .iter()
        .find(|s| s.id == id)
        .ok_or_else(|| ApiError::not_found("site_not_found", format!("site '{id}' not found")))?;
    Ok(Json(json!(site.public_view())))
}

#[derive(Debug, Deserialize)]
struct UpdateSiteRequest {
    #[serde(default)]
    name: Option<String>,
    #[serde(default, alias = "baseUrl")]
    base_url: Option<String>,
    #[serde(default)]
    protocols: Option<Vec<String>>,
    #[serde(default, alias = "authMode")]
    auth_mode: Option<AuthMode>,
    #[serde(default, alias = "apiKey")]
    api_key: Option<String>,
    #[serde(default, alias = "clearApiKey")]
    clear_api_key: Option<bool>,
    #[serde(
        default,
        alias = "proxyUrl",
        deserialize_with = "deserialize_nullable_string"
    )]
    proxy_url: Option<Option<String>>,
    #[serde(default)]
    plugins: Option<Vec<SitePluginBinding>>,
}

async fn update_site(
    State(state): State<ControlState>,
    AxumPath(id): AxumPath<String>,
    ApiJson(req): ApiJson<UpdateSiteRequest>,
) -> Result<Json<Value>, ApiError> {
    let view = update_config_atomically(&state, move |cfg| {
        let site = cfg
            .sites
            .iter_mut()
            .find(|s| s.id == id)
            .ok_or_else(|| ApiError::not_found("site_not_found", format!("site '{id}' not found")))?;

        if let Some(name) = req.name {
            let trimmed = name.trim();
            if trimmed.is_empty() {
                return Err(ApiError::bad_request(
                    "invalid_site_name",
                    "site name must not be empty",
                ));
            }
            site.name = trimmed.to_string();
        }
        if let Some(base_url) = req.base_url {
            site.base_url = validate_http_url(&base_url, "base_url")?;
        }
        if let Some(protocols) = req.protocols {
            site.protocols = protocols;
        }
        if let Some(auth_mode) = req.auth_mode {
            site.auth_mode = auth_mode;
        }
        if req.clear_api_key == Some(true) {
            site.api_key = None;
        } else if let Some(key) = req.api_key {
            let trimmed = key.trim();
            if !trimmed.is_empty() {
                site.api_key = Some(trimmed.to_string());
            }
        }
        if let Some(proxy_opt) = req.proxy_url {
            match proxy_opt {
                None => site.proxy_url = None,
                Some(raw) if raw.trim().is_empty() => site.proxy_url = None,
                Some(raw) => site.proxy_url = Some(validate_proxy_url(&raw, "proxy_url")?),
            }
        }
        if let Some(plugins) = req.plugins {
            site.plugins = plugins;
        }

        Ok(site.public_view())
    })
    .await?;

    state.clients.invalidate_all();
    Ok(Json(json!(view)))
}

async fn delete_site(
    State(state): State<ControlState>,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<Value>, ApiError> {
    let id_clone = id.clone();
    update_config_atomically(&state, move |cfg| {
        let before = cfg.sites.len();
        cfg.sites.retain(|s| s.id != id_clone);
        if cfg.sites.len() == before {
            return Err(ApiError::not_found(
                "site_not_found",
                format!("site '{id_clone}' not found"),
            ));
        }
        if cfg.active_site_id.as_deref() == Some(id_clone.as_str()) {
            cfg.active_site_id = None;
        }
        Ok(())
    })
    .await?;

    state.clients.invalidate_all();
    Ok(Json(json!({
        "deleted": true,
        "id": id,
    })))
}

async fn activate_site(
    State(state): State<ControlState>,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<Value>, ApiError> {
    let id_clone = id.clone();
    let view = update_config_atomically(&state, move |cfg| {
        let site = cfg
            .sites
            .iter()
            .find(|s| s.id == id_clone)
            .ok_or_else(|| {
                ApiError::not_found("site_not_found", format!("site '{id_clone}' not found"))
            })?;
        let view = site.public_view();
        cfg.active_site_id = Some(id_clone);
        Ok(view)
    })
    .await?;

    Ok(Json(json!({
        "activeSiteId": id,
        "site": view,
    })))
}

async fn probe_site(
    State(state): State<ControlState>,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<Value>, ApiError> {
    let (site, global_proxy) = {
        let cfg = state
            .config
            .read()
            .unwrap_or_else(|poison| poison.into_inner());
        let site = cfg
            .sites
            .iter()
            .find(|s| s.id == id)
            .cloned()
            .ok_or_else(|| ApiError::not_found("site_not_found", format!("site '{id}' not found")))?;
        (site, cfg.default_proxy_url.clone())
    };

    let client = state
        .clients
        .client_for_site(&site, global_proxy.as_deref())
        .map_err(|err| ApiError::bad_request("invalid_proxy_url", format!("{err:#}")))?;

    let base = site.base_url.trim_end_matches('/');
    let models_url = format!("{base}/v1/models");
    let started = Instant::now();

    let send_probe = |method: Method, url: &str| {
        let mut req = client.request(method, url).timeout(SITE_PROBE_TIMEOUT);
        if site.auth_mode == AuthMode::UseSiteKey
            && let Some(key) = site
                .api_key
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
        {
            req = req
                .header("authorization", format!("Bearer {key}"))
                .header("x-api-key", key)
                .header("x-goog-api-key", key);
        }
        req.send()
    };

    match send_probe(Method::GET, &models_url).await {
        Ok(resp) => {
            let mut status = resp.status().as_u16();
            if matches!(status, 404 | 405)
                && let Ok(head_resp) = send_probe(Method::HEAD, base).await
            {
                let head_status = head_resp.status().as_u16();
                if head_status < 400 {
                    status = head_status;
                }
            }
            let ok = (200..400).contains(&status);
            let error = if ok {
                None
            } else {
                Some(format!("Upstream responded with HTTP {status}"))
            };
            Ok(Json(json!({
                "ok": ok,
                "status": status,
                "latencyMs": elapsed_ms(started),
                "error": error,
            })))
        }
        Err(err) => Ok(Json(json!({
            "ok": false,
            "status": null,
            "latencyMs": elapsed_ms(started),
            "error": err.to_string(),
        }))),
    }
}

// ============================================================================
// 3. Plugins Endpoints
// ============================================================================

async fn list_plugins(State(state): State<ControlState>) -> Result<Json<Value>, ApiError> {
    let plugins_admin = Arc::clone(&state.plugins);
    let plugins = tokio::task::spawn_blocking(move || plugins_admin.list_plugins())
        .await
        .map_err(|err| ApiError::internal(format!("list plugins task failed: {err}")))?;
    Ok(Json(json!({ "plugins": plugins })))
}

async fn get_plugin(
    State(state): State<ControlState>,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<PluginDetailDto>, ApiError> {
    let plugins_admin = Arc::clone(&state.plugins);
    let id_lookup = id.clone();
    let detail = tokio::task::spawn_blocking(move || plugins_admin.get_plugin(&id_lookup))
        .await
        .map_err(|err| ApiError::internal(format!("get plugin task failed: {err}")))?
        .ok_or_else(|| ApiError::not_found("plugin_not_found", format!("plugin '{id}' not found")))?;
    Ok(Json(detail))
}

#[derive(Debug, Deserialize)]
struct UpdatePluginConfigRequest {
    #[serde(default, deserialize_with = "deserialize_nullable_value")]
    config: Option<Option<Value>>,
    #[serde(default)]
    enabled: Option<bool>,
}

async fn update_plugin_config(
    State(state): State<ControlState>,
    AxumPath(id): AxumPath<String>,
    ApiJson(req): ApiJson<UpdatePluginConfigRequest>,
) -> Result<Json<PluginSummaryDto>, ApiError> {
    let plugins_admin = Arc::clone(&state.plugins);
    let id_check = id.clone();
    let exists = tokio::task::spawn_blocking(move || plugins_admin.get_plugin(&id_check).is_some())
        .await
        .map_err(|err| ApiError::internal(format!("plugin lookup task failed: {err}")))?;
    if !exists {
        return Err(ApiError::not_found(
            "plugin_not_found",
            format!("plugin '{id}' not found"),
        ));
    }

    let id_clone = id.clone();
    update_config_atomically(&state, move |cfg| {
        if let Some(config_opt) = req.config {
            match config_opt {
                None => {
                    cfg.plugin_configs.remove(&id_clone);
                }
                Some(val) if val.is_object() => {
                    cfg.plugin_configs.insert(id_clone.clone(), val);
                }
                Some(_) => {
                    return Err(ApiError::bad_request(
                        "invalid_plugin_config",
                        "plugin config must be a JSON object or null",
                    ));
                }
            }
        }
        if let Some(enabled) = req.enabled {
            if enabled {
                cfg.disabled_plugins.retain(|p| p != &id_clone);
            } else if !cfg.disabled_plugins.iter().any(|p| p == &id_clone) {
                cfg.disabled_plugins.push(id_clone);
            }
        }
        Ok(())
    })
    .await?;

    let plugins_admin = Arc::clone(&state.plugins);
    let id_fetch = id.clone();
    let updated = tokio::task::spawn_blocking(move || plugins_admin.get_plugin(&id_fetch))
        .await
        .map_err(|err| ApiError::internal(format!("plugin lookup task failed: {err}")))?
        .ok_or_else(|| ApiError::not_found("plugin_not_found", format!("plugin '{id}' not found")))?;
    Ok(Json(updated.summary))
}

async fn reload_plugin(
    State(state): State<ControlState>,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<PluginSummaryDto>, ApiError> {
    let summary = state
        .plugins
        .reload_plugin(&id)
        .await
        .map_err(ApiError::from_plugin_error)?;
    Ok(Json(summary))
}

async fn export_plugin_zip(
    State(state): State<ControlState>,
    AxumPath(id): AxumPath<String>,
) -> Result<Response, ApiError> {
    let (filename, bytes) = state
        .plugins
        .export_plugin_zip(&id)
        .await
        .map_err(ApiError::from_plugin_error)?;

    let safe_filename: String = filename
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        .collect();
    let disposition = format!(
        "attachment; filename=\"{}\"",
        if safe_filename.is_empty() {
            "plugin.zip".to_string()
        } else {
            safe_filename
        }
    );

    let mut headers = HeaderMap::new();
    headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/zip"));
    if let Ok(val) = HeaderValue::from_str(&disposition) {
        headers.insert(CONTENT_DISPOSITION, val);
    }

    Ok((StatusCode::OK, headers, bytes).into_response())
}

#[derive(Debug, Default, Deserialize)]
struct InstallZipQuery {
    #[serde(default)]
    overwrite: Option<bool>,
}

#[derive(Debug, Deserialize)]
struct InstallZipPathRequest {
    path: String,
    #[serde(default)]
    overwrite: Option<bool>,
}

async fn install_plugin_zip(
    State(state): State<ControlState>,
    Query(query): Query<InstallZipQuery>,
    headers: HeaderMap,
    body: Body,
) -> Result<(StatusCode, Json<PluginSummaryDto>), ApiError> {
    let content_type = headers
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_ascii_lowercase();

    let collected = Limited::new(body, MAX_ZIP_UPLOAD_BYTES)
        .collect()
        .await
        .map_err(|err| {
            if err.downcast_ref::<http_body_util::LengthLimitError>().is_some() {
                ApiError::payload_too_large(format!(
                    "plugin ZIP exceeds maximum allowed size of {MAX_ZIP_UPLOAD_BYTES} bytes"
                ))
            } else {
                ApiError::bad_request("invalid_body", format!("failed to read request body: {err}"))
            }
        })?
        .to_bytes();

    let (zip_bytes, overwrite) = if content_type.starts_with("application/json") {
        let req: InstallZipPathRequest = serde_json::from_slice(&collected)
            .map_err(|err| ApiError::bad_request("invalid_json", err.to_string()))?;
        let path_str = req.path.trim().to_string();
        if path_str.is_empty() {
            return Err(ApiError::bad_request(
                "invalid_path",
                "path must not be empty",
            ));
        }
        let path = PathBuf::from(&path_str);
        let bytes = tokio::task::spawn_blocking(move || -> Result<Vec<u8>, ApiError> {
            let meta = std::fs::metadata(&path).map_err(|err| {
                ApiError::bad_request(
                    "file_not_found",
                    format!("failed to read ZIP file {}: {err}", path.display()),
                )
            })?;
            if !meta.is_file() {
                return Err(ApiError::bad_request(
                    "invalid_path",
                    format!("path is not a file: {}", path.display()),
                ));
            }
            if meta.len() > MAX_ZIP_UPLOAD_BYTES as u64 {
                return Err(ApiError::payload_too_large(format!(
                    "plugin ZIP exceeds maximum allowed size of {MAX_ZIP_UPLOAD_BYTES} bytes"
                )));
            }
            std::fs::read(&path).map_err(|err| {
                ApiError::bad_request(
                    "file_read_error",
                    format!("failed to read ZIP file {}: {err}", path.display()),
                )
            })
        })
        .await
        .map_err(|err| ApiError::internal(format!("read ZIP task failed: {err}")))??;

        let effective_overwrite = req.overwrite.or(query.overwrite).unwrap_or(false);
        (bytes, effective_overwrite)
    } else {
        if collected.is_empty() {
            return Err(ApiError::bad_request(
                "empty_body",
                "request body must contain plugin ZIP bytes",
            ));
        }
        (collected.to_vec(), query.overwrite.unwrap_or(false))
    };

    let summary = state
        .plugins
        .install_from_zip(zip_bytes, overwrite)
        .await
        .map_err(ApiError::from_plugin_error)?;

    Ok((StatusCode::CREATED, Json(summary)))
}

#[derive(Debug, Deserialize)]
struct InstallGithubRequest {
    spec: String,
    #[serde(default)]
    overwrite: bool,
}

async fn install_plugin_github(
    State(state): State<ControlState>,
    ApiJson(req): ApiJson<InstallGithubRequest>,
) -> Result<(StatusCode, Json<PluginSummaryDto>), ApiError> {
    let spec = req.spec.trim();
    if spec.is_empty() {
        return Err(ApiError::bad_request(
            "invalid_github_spec",
            "spec must not be empty",
        ));
    }
    let summary = state
        .plugins
        .install_from_github(spec, req.overwrite)
        .await
        .map_err(ApiError::from_plugin_error)?;
    Ok((StatusCode::CREATED, Json(summary)))
}

#[derive(Debug, Default, Deserialize)]
struct CheckUpdatesRequest {
    #[serde(default)]
    force: bool,
    #[serde(default)]
    blocking: bool,
}

async fn check_plugin_updates(
    State(state): State<ControlState>,
    body: Bytes,
) -> Result<Json<Value>, ApiError> {
    let req: CheckUpdatesRequest = if body.iter().all(u8::is_ascii_whitespace) {
        CheckUpdatesRequest::default()
    } else {
        serde_json::from_slice(&body)
            .map_err(|err| ApiError::bad_request("invalid_json", err.to_string()))?
    };

    let updates = state.plugins.check_updates(req.force, req.blocking).await;
    Ok(Json(json!({ "updates": updates })))
}

async fn update_plugin(
    State(state): State<ControlState>,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<PluginSummaryDto>, ApiError> {
    let summary = state
        .plugins
        .update_plugin(&id)
        .await
        .map_err(ApiError::from_plugin_error)?;
    Ok(Json(summary))
}

#[derive(Debug, Default, Deserialize)]
struct RollbackPluginRequest {
    #[serde(default)]
    version: Option<String>,
}

async fn rollback_plugin(
    State(state): State<ControlState>,
    AxumPath(id): AxumPath<String>,
    body: Bytes,
) -> Result<Json<PluginSummaryDto>, ApiError> {
    let req: RollbackPluginRequest = if body.iter().all(u8::is_ascii_whitespace) {
        RollbackPluginRequest::default()
    } else {
        serde_json::from_slice(&body)
            .map_err(|err| ApiError::bad_request("invalid_json", err.to_string()))?
    };

    let version = req
        .version
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let summary = state
        .plugins
        .rollback_plugin(&id, version)
        .await
        .map_err(ApiError::from_plugin_error)?;
    Ok(Json(summary))
}

// ============================================================================
// 4. SDK Self-Documentation Endpoints
// ============================================================================

async fn get_sdk_overview(State(state): State<ControlState>) -> Json<Value> {
    Json(state.plugins.sdk_overview())
}

#[derive(Debug, Default, Deserialize)]
struct SdkTypesQuery {
    #[serde(default)]
    format: Option<String>,
}

async fn get_sdk_types(
    State(state): State<ControlState>,
    Query(query): Query<SdkTypesQuery>,
    headers: HeaderMap,
) -> Response {
    let types = state.plugins.sdk_types();
    let wants_json = query
        .format
        .as_deref()
        .is_some_and(|f| f.eq_ignore_ascii_case("json"))
        || headers
            .get(ACCEPT)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|a| {
                let lower = a.to_ascii_lowercase();
                lower.contains("application/json") && !lower.contains("text/plain")
            });

    if wants_json {
        Json(json!({
            "apiVersion": CONTROL_API_VERSION,
            "contentType": "text/typescript",
            "content": types,
        }))
        .into_response()
    } else {
        (
            StatusCode::OK,
            [(CONTENT_TYPE, HeaderValue::from_static("text/plain; charset=utf-8"))],
            types,
        )
            .into_response()
    }
}

async fn get_sdk_manifest_schema(State(state): State<ControlState>) -> Json<Value> {
    Json(state.plugins.sdk_manifest_schema())
}

async fn get_sdk_examples(State(state): State<ControlState>) -> Json<Value> {
    let summaries: Vec<SdkExampleSummaryDto> = state
        .plugins
        .sdk_examples()
        .into_iter()
        .map(|ex| SdkExampleSummaryDto {
            id: ex.id,
            display_name: ex.display_name,
            description: ex.description,
        })
        .collect();
    Json(json!({ "examples": summaries }))
}

async fn get_sdk_example(
    State(state): State<ControlState>,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<SdkExampleDto>, ApiError> {
    let example = state.plugins.sdk_example(&id).ok_or_else(|| {
        ApiError::not_found(
            "sdk_example_not_found",
            format!("SDK example '{id}' not found"),
        )
    })?;
    Ok(Json(example))
}

// ============================================================================
// 5. Live State Endpoints
// ============================================================================

async fn get_live_snapshot(State(state): State<ControlState>) -> Json<Value> {
    Json(json!(state.live.status_snapshot()))
}

fn live_event_name(event: &LiveEvent) -> &'static str {
    match event {
        LiveEvent::Started { .. } => "started",
        LiveEvent::Updated { .. } => "updated",
        LiveEvent::Finished { .. } => "finished",
        LiveEvent::PluginUpdateCheck { .. } => "plugin_update_check",
    }
}

async fn stream_live_events(
    State(state): State<ControlState>,
) -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    // Subscribe BEFORE taking the initial snapshot so no intermediate event is missed.
    let rx = state.live.subscribe();
    let initial_snapshot = state.live.status_snapshot();
    let initial_event = Event::default()
        .event("snapshot")
        .json_data(initial_snapshot)
        .unwrap_or_else(|_| Event::default().event("snapshot").data("{}"));

    let live_for_lag = state.live.clone();
    let updates = BroadcastStream::new(rx).filter_map(move |item| {
        let live = live_for_lag.clone();
        match item {
            Ok(ev) => {
                let name = live_event_name(&ev);
                match Event::default().event(name).json_data(ev) {
                    Ok(sse_ev) => Some(Ok::<Event, Infallible>(sse_ev)),
                    Err(_) => None,
                }
            }
            Err(BroadcastStreamRecvError::Lagged(_)) => {
                let snap = live.status_snapshot();
                match Event::default().event("snapshot").json_data(snap) {
                    Ok(sse_ev) => Some(Ok::<Event, Infallible>(sse_ev)),
                    Err(_) => None,
                }
            }
        }
    });

    let combined = stream::once(async move { Ok::<Event, Infallible>(initial_event) }).chain(updates);

    Sse::new(combined).keep_alive(
        KeepAlive::new()
            .interval(LIVE_SSE_KEEPALIVE_INTERVAL)
            .text("ping"),
    )
}

async fn live_retry_now(
    State(state): State<ControlState>,
    AxumPath(req_id): AxumPath<String>,
) -> Result<Json<Value>, ApiError> {
    if state.live.retry_now(&req_id) {
        Ok(Json(json!({
            "ok": true,
            "requestId": req_id,
        })))
    } else {
        Err(ApiError::not_found(
            "live_request_not_retrying",
            format!("request '{req_id}' is not active or not currently retrying"),
        ))
    }
}

async fn live_cancel(
    State(state): State<ControlState>,
    AxumPath(req_id): AxumPath<String>,
) -> Result<Json<Value>, ApiError> {
    if state.live.cancel_request(&req_id) {
        Ok(Json(json!({
            "ok": true,
            "requestId": req_id,
        })))
    } else {
        Err(ApiError::not_found(
            "live_request_not_found",
            format!("active request '{req_id}' not found"),
        ))
    }
}

// ============================================================================
// 6. Logs & Trace Endpoints
// ============================================================================

#[derive(Debug, Default, Deserialize)]
struct LogsQueryParams {
    #[serde(default, alias = "siteId", alias = "site_id")]
    site: Option<String>,
    #[serde(default)]
    protocol: Option<String>,
    #[serde(default)]
    status: Option<u16>,
    #[serde(default, alias = "retriedOnly", alias = "retried_only")]
    retried_only: Option<bool>,
    #[serde(default, alias = "pluginId", alias = "plugin_id")]
    plugin: Option<String>,
    #[serde(default, alias = "sessionId", alias = "session_id")]
    session: Option<String>,
    #[serde(default, alias = "terminalKey", alias = "terminal_key")]
    terminal_key: Option<String>,
    #[serde(default, alias = "clientQuery", alias = "client_query")]
    client: Option<String>,
    #[serde(default)]
    since: Option<String>,
    #[serde(default)]
    until: Option<String>,
    #[serde(default)]
    sort: Option<String>,
    #[serde(default)]
    limit: Option<usize>,
    #[serde(default)]
    offset: Option<usize>,
}

async fn query_logs(
    State(state): State<ControlState>,
    Query(params): Query<LogsQueryParams>,
) -> Result<Json<Value>, ApiError> {
    let sort = match params
        .sort
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        None | Some("created_desc") => LogSortOrder::CreatedDesc,
        Some("duration_desc") => LogSortOrder::DurationDesc,
        Some(other) => {
            return Err(ApiError::bad_request(
                "invalid_sort",
                format!(
                    "unsupported sort '{other}'; expected 'created_desc' or 'duration_desc'"
                ),
            ));
        }
    };

    let filter = LogQueryFilter {
        site_id: params.site.filter(|s| !s.trim().is_empty()),
        protocol: params.protocol.filter(|s| !s.trim().is_empty()),
        status: params.status,
        retried_only: params.retried_only.unwrap_or(false),
        plugin_id: params.plugin.filter(|s| !s.trim().is_empty()),
        session_id: params.session.filter(|s| !s.trim().is_empty()),
        terminal_key: params
            .terminal_key
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty()),
        client_query: params
            .client
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty()),
        since: params.since.filter(|s| !s.trim().is_empty()),
        until: params.until.filter(|s| !s.trim().is_empty()),
        sort,
        limit: Some(params.limit.unwrap_or(100).clamp(1, 1000)),
        offset: params.offset,
    };

    let db = state.db.clone();
    let items = tokio::task::spawn_blocking(move || db.query_logs(&filter))
        .await
        .map_err(|err| ApiError::internal(format!("log query task failed: {err}")))?
        .map_err(|err| ApiError::internal(format!("failed to query logs: {err:#}")))?;

    Ok(Json(json!({ "items": items })))
}

async fn get_log_trace(
    State(state): State<ControlState>,
    AxumPath(req_id): AxumPath<String>,
) -> Result<Json<Value>, ApiError> {
    let db = state.db.clone();
    let req_id_clone = req_id.clone();
    let trace = tokio::task::spawn_blocking(move || db.get_request_trace(&req_id_clone))
        .await
        .map_err(|err| ApiError::internal(format!("log trace task failed: {err}")))?
        .map_err(|err| ApiError::internal(format!("failed to load request trace: {err:#}")))?;

    match trace {
        Some(t) => Ok(Json(json!(t))),
        None => Err(ApiError::not_found(
            "log_not_found",
            format!("request trace '{req_id}' not found"),
        )),
    }
}

async fn clear_logs(State(state): State<ControlState>) -> Result<Json<Value>, ApiError> {
    let db = state.db.clone();
    let deleted = tokio::task::spawn_blocking(move || db.clear_logs())
        .await
        .map_err(|err| ApiError::internal(format!("clear logs task failed: {err}")))?
        .map_err(|err| ApiError::internal(format!("failed to clear logs: {err:#}")))?;

    Ok(Json(json!({ "deleted": deleted })))
}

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

/// Computes local timezone midnight (`00:00:00`) for the current local date and
/// returns it as a UTC RFC 3339 millisecond-precision string.
fn local_midnight_utc_ms(now_utc: DateTime<Utc>) -> String {
    let local_date = now_utc.with_timezone(&Local).date_naive();
    let midnight_naive = local_date.and_time(NaiveTime::MIN);
    let midnight_utc = Local
        .from_local_datetime(&midnight_naive)
        .earliest()
        .or_else(|| {
            Local
                .from_local_datetime(&(midnight_naive + ChronoDuration::hours(1)))
                .earliest()
        })
        .map(|dt| dt.with_timezone(&Utc))
        .unwrap_or_else(|| now_utc - ChronoDuration::hours(24));
    midnight_utc.to_rfc3339_opts(SecondsFormat::Millis, true)
}

async fn get_terminal_tasks(
    State(state): State<ControlState>,
    Query(params): Query<TerminalTasksQueryParams>,
) -> Result<Json<Value>, ApiError> {
    let now_utc = Utc::now();

    let (window_str, default_since_utc) = match params
        .window
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        None | Some("today") => ("today", local_midnight_utc_ms(now_utc)),
        Some("24h") => (
            "24h",
            format_utc_ms((now_utc - ChronoDuration::hours(24)).timestamp_millis()),
        ),
        Some("7d") => (
            "7d",
            format_utc_ms((now_utc - ChronoDuration::days(7)).timestamp_millis()),
        ),
        Some(other) => {
            return Err(ApiError::bad_request(
                "invalid_window",
                format!("unsupported window '{other}'; expected 'today', '24h', or '7d'"),
            ));
        }
    };

    let since_utc = match params
        .since
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(raw_since) => {
            let parsed = DateTime::parse_from_rfc3339(raw_since).map_err(|_| {
                ApiError::bad_request(
                    "invalid_since",
                    format!("invalid RFC 3339 timestamp for since: '{raw_since}'"),
                )
            })?;
            parsed
                .with_timezone(&Utc)
                .to_rfc3339_opts(SecondsFormat::Millis, true)
        }
        None => default_since_utc,
    };

    let sort = match params
        .sort
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        None => TerminalTaskSort::SpanDesc,
        Some(raw) => TerminalTaskSort::parse(raw).ok_or_else(|| {
            ApiError::bad_request(
                "invalid_sort",
                format!(
                    "unsupported sort '{raw}'; expected 'span_desc', 'model_desc', or 'recent'"
                ),
            )
        })?,
    };

    let limit = params.limit.unwrap_or(50).clamp(1, 200);

    let db = state.db.clone();
    let since_for_db = since_utc;
    let completed_rows =
        tokio::task::spawn_blocking(move || db.query_terminal_logs_since(&since_for_db))
            .await
            .map_err(|err| ApiError::internal(format!("terminal tasks query task failed: {err}")))?
            .map_err(|err| ApiError::internal(format!("failed to query terminal logs: {err:#}")))?;

    let now_ms = Utc::now().timestamp_millis();
    let completed_samples: Vec<_> = completed_rows
        .iter()
        .filter_map(sample_from_log_row)
        .collect();
    let active_requests = state.live.snapshot();
    let active_samples: Vec<_> = active_requests
        .iter()
        .filter_map(|req| sample_from_live_request(req, now_ms))
        .collect();

    let mut items = aggregate_terminal_tasks(
        &completed_samples,
        &active_samples,
        now_ms,
        DEFAULT_IDLE_GAP_MS,
        sort,
        usize::MAX,
    );
    let active_terminals = items
        .iter()
        .filter(|t| t.is_active)
        .map(|t| t.terminal_key.as_str())
        .collect::<HashSet<&str>>()
        .len();
    items.truncate(limit);

    Ok(Json(json!({
        "window": window_str,
        "sort": sort.as_str(),
        "idleGapMs": DEFAULT_IDLE_GAP_MS,
        "activeTerminals": active_terminals,
        "items": items,
    })))
}

// ============================================================================
// 7. Debug & Replay Endpoints
// ============================================================================

#[derive(Debug, Deserialize)]
struct ValidatePluginRequest {
    path: String,
}

async fn debug_validate_plugin(
    State(state): State<ControlState>,
    ApiJson(req): ApiJson<ValidatePluginRequest>,
) -> Result<Json<PluginValidationDto>, ApiError> {
    let trimmed = req.path.trim();
    if trimmed.is_empty() {
        return Err(ApiError::bad_request(
            "invalid_path",
            "path must not be empty",
        ));
    }
    let result = state
        .plugins
        .validate_plugin_dir_or_zip(Path::new(trimmed))
        .await
        .map_err(ApiError::from_plugin_error)?;
    Ok(Json(result))
}

fn default_post_method() -> String {
    "POST".to_string()
}

#[derive(Debug, Clone, Deserialize)]
struct TestPipelineRequest {
    #[serde(default, alias = "siteId", alias = "site_id")]
    site_id: Option<String>,
    #[serde(default = "default_post_method")]
    method: String,
    path: String,
    #[serde(default)]
    query: Option<String>,
    #[serde(default)]
    headers: HashMap<String, String>,
    #[serde(default)]
    body: Option<Value>,
    #[serde(default, alias = "executeUpstream", alias = "execute_upstream")]
    execute_upstream: bool,
}

/// Wrapper around [`PluginDispatcher`] used when `executeUpstream: true` so
/// `on_request` executes exactly once inside the real proxy router while still
/// capturing its action and all hook execution telemetry.
struct RecordingDispatcher {
    inner: Arc<dyn PluginDispatcher>,
    on_request_action: Arc<Mutex<Option<RequestHookAction>>>,
    executions: Arc<Mutex<Vec<PluginExecutionRecord>>>,
}

impl RecordingDispatcher {
    fn new(inner: Arc<dyn PluginDispatcher>) -> Self {
        Self {
            inner,
            on_request_action: Arc::new(Mutex::new(None)),
            executions: Arc::new(Mutex::new(Vec::new())),
        }
    }

    fn record_execs(&self, execs: &[PluginExecutionRecord]) {
        if execs.is_empty() {
            return;
        }
        let mut guard = self
            .executions
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        guard.extend(execs.iter().cloned());
    }
}

#[async_trait]
impl PluginDispatcher for RecordingDispatcher {
    async fn on_request(
        &self,
        ctx: &HookContextInfo,
        input: &RequestHookInput,
    ) -> HookResult<RequestHookAction> {
        let res = self.inner.on_request(ctx, input).await;
        self.record_execs(&res.executions);
        let mut action_guard = self
            .on_request_action
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        *action_guard = Some(res.value.clone());
        res
    }

    async fn classify_attempt(
        &self,
        ctx: &HookContextInfo,
        input: &AttemptFailureInput,
    ) -> HookResult<AttemptDecision> {
        let res = self.inner.classify_attempt(ctx, input).await;
        self.record_execs(&res.executions);
        res
    }

    async fn on_response_headers(
        &self,
        ctx: &HookContextInfo,
        status: u16,
        headers: &HashMap<String, String>,
    ) -> HookResult<ResponseHeadersAction> {
        let res = self.inner.on_response_headers(ctx, status, headers).await;
        self.record_execs(&res.executions);
        res
    }

    async fn on_sse_event(
        &self,
        ctx: &HookContextInfo,
        frame: &SseFrame,
        heartbeat_opened: bool,
    ) -> HookResult<SseEventAction> {
        let res = self
            .inner
            .on_sse_event(ctx, frame, heartbeat_opened)
            .await;
        self.record_execs(&res.executions);
        res
    }

    async fn on_response_body(
        &self,
        ctx: &HookContextInfo,
        status: u16,
        content_type: &str,
        body: &Bytes,
        heartbeat_opened: bool,
    ) -> HookResult<ResponseBodyAction> {
        let res = self
            .inner
            .on_response_body(ctx, status, content_type, body, heartbeat_opened)
            .await;
        self.record_execs(&res.executions);
        res
    }

    async fn on_enrich_diagnostics(
        &self,
        ctx: &HookContextInfo,
        input: &DiagnosticsInput,
    ) -> HookResult<DiagnosticsEnrichment> {
        let res = self.inner.on_enrich_diagnostics(ctx, input).await;
        self.record_execs(&res.executions);
        res
    }

    fn site_timeouts(&self, site: &SiteConfig) -> (u64, u64) {
        self.inner.site_timeouts(site)
    }
}

fn format_request_action(
    action: &RequestHookAction,
    orig_path: &str,
    orig_query: Option<&str>,
    orig_headers: &HashMap<String, String>,
    orig_body: &Bytes,
) -> (&'static str, Value, Value) {
    match action {
        RequestHookAction::Pass => ("pass", Value::Null, Value::Null),
        RequestHookAction::Rewrite {
            path,
            query,
            headers,
            body,
        } => {
            let eff_path = path.as_deref().unwrap_or(orig_path);
            let eff_query = match query {
                Some(q) if q.is_empty() => None,
                Some(q) => Some(q.as_str()),
                None => orig_query,
            };
            let eff_headers = headers.as_ref().unwrap_or(orig_headers);
            let eff_body = body.as_ref().unwrap_or(orig_body);
            let body_text = String::from_utf8_lossy(eff_body).into_owned();
            let body_json = if eff_body.is_empty() {
                Value::Null
            } else {
                serde_json::from_slice::<Value>(eff_body).unwrap_or(Value::Null)
            };

            (
                "rewrite",
                json!({
                    "path": eff_path,
                    "query": eff_query,
                    "headers": eff_headers,
                    "bodyText": body_text,
                    "bodyJson": body_json,
                }),
                Value::Null,
            )
        }
        RequestHookAction::Respond {
            status,
            headers,
            body,
            sse_events,
        } => {
            let body_text = body
                .as_ref()
                .map(|b| String::from_utf8_lossy(b).into_owned());
            let body_json = body
                .as_ref()
                .and_then(|b| serde_json::from_slice::<Value>(b).ok())
                .unwrap_or(Value::Null);
            let events_val: Value = match sse_events {
                Some(events) => serde_json::to_value(events).unwrap_or(Value::Null),
                None => Value::Null,
            };
            (
                "respond",
                Value::Null,
                json!({
                    "status": status,
                    "headers": headers,
                    "bodyText": body_text,
                    "bodyJson": body_json,
                    "sseEvents": events_val,
                }),
            )
        }
    }
}

async fn read_body_prefix(mut body: Body, max_bytes: usize) -> Result<(Bytes, bool), ApiError> {
    let mut buf = Vec::new();
    let mut truncated = false;
    while let Some(frame_res) = body.frame().await {
        let frame = frame_res.map_err(|err| {
            ApiError::internal(format!("failed to read upstream response body: {err}"))
        })?;
        if let Ok(data) = frame.into_data() {
            if data.is_empty() {
                continue;
            }
            let remaining = max_bytes.saturating_sub(buf.len());
            if data.len() > remaining {
                if remaining > 0 {
                    buf.extend_from_slice(&data[..remaining]);
                }
                truncated = true;
                break;
            }
            buf.extend_from_slice(&data);
        }
    }
    Ok((Bytes::from(buf), truncated))
}

async fn execute_test_pipeline(
    state: &ControlState,
    req: TestPipelineRequest,
) -> Result<Value, ApiError> {
    let site = {
        let cfg = state
            .config
            .read()
            .unwrap_or_else(|poison| poison.into_inner());
        let target_id = req
            .site_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or(cfg.active_site_id.as_deref())
            .ok_or_else(|| {
                ApiError::bad_request(
                    "no_target_site",
                    "siteId is required when no active site is configured",
                )
            })?;
        cfg.sites
            .iter()
            .find(|s| s.id == target_id)
            .cloned()
            .ok_or_else(|| {
                ApiError::not_found("site_not_found", format!("site '{target_id}' not found"))
            })?
    };

    let method_upper = req.method.trim().to_ascii_uppercase();
    let http_method = Method::from_bytes(method_upper.as_bytes()).map_err(|_| {
        ApiError::bad_request("invalid_method", format!("invalid HTTP method '{}'", req.method))
    })?;

    let trimmed_path = req.path.trim();
    let (raw_path, embedded_query) = match trimmed_path.split_once('?') {
        Some((p, q)) => (p.trim(), Some(q.trim().trim_start_matches('?'))),
        None => (trimmed_path, None),
    };
    if raw_path.is_empty() {
        return Err(ApiError::bad_request(
            "invalid_path",
            "path must not be empty",
        ));
    }
    let normalized_path = if raw_path.starts_with('/') {
        raw_path.to_string()
    } else {
        format!("/{raw_path}")
    };

    let embedded_query = embedded_query.filter(|q| !q.is_empty());
    let explicit_query = req
        .query
        .as_deref()
        .map(str::trim)
        .map(|q| q.trim_start_matches('?'))
        .filter(|q| !q.is_empty());

    let query = match (embedded_query, explicit_query) {
        (Some(eq), Some(xq)) => Some(format!("{eq}&{xq}")),
        (Some(eq), None) => Some(eq.to_string()),
        (None, Some(xq)) => Some(xq.to_string()),
        (None, None) => None,
    };

    let mut headers: HashMap<String, String> = req
        .headers
        .into_iter()
        .map(|(k, v)| (k.to_ascii_lowercase(), v))
        .collect();

    let body_bytes = match req.body {
        None | Some(Value::Null) => Bytes::new(),
        Some(Value::String(s)) => Bytes::from(s),
        Some(other) => {
            headers
                .entry("content-type".to_string())
                .or_insert_with(|| "application/json".to_string());
            Bytes::from(
                serde_json::to_vec(&other)
                    .map_err(|err| ApiError::bad_request("invalid_body", err.to_string()))?,
            )
        }
    };

    let protocol = detect_protocol(&normalized_path);

    if !req.execute_upstream {
        let ctx = HookContextInfo {
            request_id: format!("debug-{}", Uuid::new_v4()),
            site: site.clone(),
            protocol,
            method: method_upper,
            path: normalized_path.clone(),
            query: query.clone(),
            attempt: 1,
            bucket_retries: HashMap::new(),
            total_retries: 0,
            elapsed_ms: 0,
            cancel: CancellationToken::new(),
        };
        let input = RequestHookInput {
            method: ctx.method.clone(),
            path: normalized_path.clone(),
            query: query.clone(),
            headers: headers.clone(),
            body: body_bytes.clone(),
            body_is_compressed: false,
        };

        let hook_res = state.dispatcher.on_request(&ctx, &input).await;
        let (action_name, rewritten, short_circuit) = format_request_action(
            &hook_res.value,
            &normalized_path,
            query.as_deref(),
            &headers,
            &body_bytes,
        );

        return Ok(json!({
            "siteId": site.id,
            "protocol": protocol.as_str(),
            "dryRun": true,
            "action": action_name,
            "rewritten": rewritten,
            "shortCircuit": short_circuit,
            "executions": hook_res.executions,
            "upstreamResponse": null,
        }));
    }

    // Live upstream execution through the real proxy router using `tower::ServiceExt::oneshot`.
    let recorder = Arc::new(RecordingDispatcher::new(state.dispatcher.clone()));
    let proxy_state = ProxyState {
        config: state.config.clone(),
        clients: state.clients.clone(),
        db: state.db.clone(),
        live: state.live.clone(),
        dispatcher: recorder.clone(),
        proxy_local_addr: None,
        client_resolver: Arc::new(HeaderOnlyClientSourceResolver),
    };

    let uri_str = match &query {
        Some(q) => format!("/s/{}{}?{}", site.id, normalized_path, q),
        None => format!("/s/{}{}", site.id, normalized_path),
    };

    let mut req_builder = Request::builder().method(http_method).uri(&uri_str);
    for (k, v) in &headers {
        if let (Ok(name), Ok(val)) = (
            HeaderName::from_bytes(k.as_bytes()),
            HeaderValue::from_str(v),
        ) {
            req_builder = req_builder.header(name, val);
        }
    }
    let http_req = req_builder
        .body(Body::from(body_bytes.clone()))
        .map_err(|err| ApiError::bad_request("invalid_request", err.to_string()))?;

    let proxy_app = proxy_router(proxy_state);
    let resp = proxy_app
        .oneshot(http_req)
        .await
        .map_err(|err| ApiError::internal(format!("proxy dispatch failed: {err}")))?;

    let resp_status = resp.status().as_u16();
    let mut resp_headers = HashMap::new();
    for (k, v) in resp.headers() {
        if let Ok(s) = v.to_str() {
            resp_headers.insert(k.as_str().to_ascii_lowercase(), s.to_string());
        }
    }
    let (resp_body_bytes, resp_body_truncated) =
        read_body_prefix(resp.into_body(), MAX_DEBUG_RESPONSE_BYTES).await?;
    let resp_body_text = String::from_utf8_lossy(&resp_body_bytes).into_owned();
    let resp_body_json = if resp_body_truncated || resp_body_bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice::<Value>(&resp_body_bytes).unwrap_or(Value::Null)
    };

    let recorded_action = recorder
        .on_request_action
        .lock()
        .unwrap_or_else(|poison| poison.into_inner())
        .clone()
        .unwrap_or(RequestHookAction::Pass);
    let recorded_execs = recorder
        .executions
        .lock()
        .unwrap_or_else(|poison| poison.into_inner())
        .clone();

    let (action_name, rewritten, short_circuit) = format_request_action(
        &recorded_action,
        &normalized_path,
        query.as_deref(),
        &headers,
        &body_bytes,
    );

    Ok(json!({
        "siteId": site.id,
        "protocol": protocol.as_str(),
        "dryRun": false,
        "action": action_name,
        "rewritten": rewritten,
        "shortCircuit": short_circuit,
        "executions": recorded_execs,
        "upstreamResponse": {
            "status": resp_status,
            "headers": resp_headers,
            "bodyText": resp_body_text,
            "bodyJson": resp_body_json,
            "truncated": resp_body_truncated,
        },
    }))
}

async fn debug_test_pipeline(
    State(state): State<ControlState>,
    ApiJson(req): ApiJson<TestPipelineRequest>,
) -> Result<Json<Value>, ApiError> {
    let result = execute_test_pipeline(&state, req).await?;
    Ok(Json(result))
}

#[derive(Debug, Deserialize)]
struct ReplayRequest {
    #[serde(alias = "requestId", alias = "request_id")]
    request_id: String,
    #[serde(default, alias = "siteId", alias = "site_id")]
    site_id: Option<String>,
    #[serde(default, alias = "dryRun", alias = "dry_run")]
    dry_run: Option<bool>,
}

async fn debug_replay(
    State(state): State<ControlState>,
    ApiJson(req): ApiJson<ReplayRequest>,
) -> Result<Json<Value>, ApiError> {
    let req_id = req.request_id.trim().to_string();
    if req_id.is_empty() {
        return Err(ApiError::bad_request(
            "invalid_request_id",
            "requestId must not be empty",
        ));
    }

    let db = state.db.clone();
    let req_id_lookup = req_id.clone();
    let trace = tokio::task::spawn_blocking(move || db.get_request_trace(&req_id_lookup))
        .await
        .map_err(|err| ApiError::internal(format!("replay lookup task failed: {err}")))?
        .map_err(|err| ApiError::internal(format!("failed to load request trace: {err:#}")))?
        .ok_or_else(|| {
            ApiError::not_found(
                "log_not_found",
                format!("request trace '{req_id}' not found"),
            )
        })?;

    let payload: Map<String, Value> = trace
        .request
        .replay_payload_json
        .as_deref()
        .and_then(|raw| serde_json::from_str::<Value>(raw).ok())
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default();

    let method = payload
        .get("method")
        .and_then(Value::as_str)
        .unwrap_or(&trace.request.method)
        .to_string();
    let path = payload
        .get("path")
        .and_then(Value::as_str)
        .unwrap_or(&trace.request.path)
        .to_string();
    let query = payload
        .get("query")
        .and_then(Value::as_str)
        .map(str::to_string);
    let headers: HashMap<String, String> = payload
        .get("headers")
        .and_then(Value::as_object)
        .map(|obj| {
            obj.iter()
                .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string())))
                .collect()
        })
        .unwrap_or_default();
    let body = payload.get("body").cloned();

    let target_site_id = req
        .site_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| trace.request.site_id.clone());

    let dry_run = req.dry_run.unwrap_or(true);
    let pipeline_req = TestPipelineRequest {
        site_id: Some(target_site_id),
        method,
        path,
        query,
        headers,
        body,
        execute_upstream: !dry_run,
    };

    let replay_result = execute_test_pipeline(&state, pipeline_req).await?;

    Ok(Json(json!({
        "originalRequestId": trace.request.id,
        "original": {
            "siteId": trace.request.site_id,
            "protocol": trace.request.protocol,
            "method": trace.request.method,
            "path": trace.request.path,
            "status": trace.request.status,
            "durationMs": trace.request.duration_ms,
            "attempts": trace.request.attempts,
            "retries": trace.request.retries,
            "errorCode": trace.request.error_code,
        },
        "replay": replay_result,
    })))
}

// ============================================================================
// Server Bootstrap Helper (`ServerBundle` / `start_servers`)
// ============================================================================

/// Handle to a running pair of Firefly local servers (proxy + Control API).
pub struct ServerBundle {
    pub proxy_addr: SocketAddr,
    pub control_addr: SocketAddr,
    pub runtime_info: RuntimeInfo,
    pub shutdown: CancellationToken,
    data_dir: PathBuf,
    proxy_task: JoinHandle<()>,
    control_task: JoinHandle<()>,
}

impl ServerBundle {
    /// Gracefully stops both servers and removes `<data_dir>/runtime.json`.
    pub async fn shutdown(self) {
        self.shutdown.cancel();
        let _ = self.proxy_task.await;
        let _ = self.control_task.await;
        RuntimeInfo::remove_from_dir(&self.data_dir);
    }
}

/// Starts both the Firefly HTTP proxy server and local Control API server,
/// writes `<data_dir>/runtime.json` with the actual bound ports and random bearer token,
/// and returns a [`ServerBundle`] supporting graceful shutdown.
pub async fn start_servers(
    config_store: Arc<ConfigStore>,
    config: Arc<RwLock<AppConfig>>,
    clients: Arc<SiteClientPool>,
    db: Database,
    live: LiveStateManager,
    dispatcher: Arc<dyn PluginDispatcher>,
    plugins: Arc<dyn PluginAdmin>,
) -> Result<ServerBundle> {
    let (proxy_host, proxy_port, control_port) = {
        let cfg = config
            .read()
            .unwrap_or_else(|poison| poison.into_inner());
        (cfg.proxy_host.clone(), cfg.proxy_port, cfg.control_port)
    };

    let proxy_listener = TcpListener::bind((proxy_host.as_str(), proxy_port))
        .await
        .with_context(|| format!("failed to bind proxy server on {proxy_host}:{proxy_port}"))?;
    let proxy_addr = proxy_listener
        .local_addr()
        .context("failed to read proxy listener local_addr")?;

    let control_listener = TcpListener::bind(format!("127.0.0.1:{control_port}"))
        .await
        .with_context(|| format!("failed to bind control API on 127.0.0.1:{control_port}"))?;
    let control_addr = control_listener
        .local_addr()
        .context("failed to read control listener local_addr")?;

    let runtime_info = RuntimeInfo::generate(proxy_host, proxy_addr.port(), control_addr.port());
    let data_dir = config_store.data_dir().to_path_buf();
    runtime_info
        .write_to_dir(&data_dir)
        .context("failed to write runtime.json")?;

    let proxy_state = ProxyState {
        config: config.clone(),
        clients: clients.clone(),
        db: db.clone(),
        live: live.clone(),
        dispatcher: dispatcher.clone(),
        proxy_local_addr: Some(proxy_addr),
        client_resolver: Arc::new(SystemClientSourceResolver::new()),
    };
    let control_state = ControlState {
        config_store,
        config,
        clients,
        db,
        live,
        dispatcher,
        plugins,
        auth_token: runtime_info.token.clone(),
        proxy_addr: proxy_addr.to_string(),
        started_at: runtime_info.started_at.clone(),
        started_instant: Instant::now(),
    };

    let shutdown = CancellationToken::new();
    let proxy_cancel = shutdown.clone();
    let control_cancel = shutdown.clone();

    let proxy_app = proxy_router(proxy_state);
    let control_app = router(control_state);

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

    let control_task = tokio::spawn(async move {
        if let Err(err) = axum::serve(control_listener, control_app)
            .with_graceful_shutdown(async move {
                control_cancel.cancelled().await;
            })
            .await
        {
            tracing::error!(error = %err, "control API server exited with error");
        }
    });

    Ok(ServerBundle {
        proxy_addr,
        control_addr,
        runtime_info,
        shutdown,
        data_dir,
        proxy_task,
        control_task,
    })
}
