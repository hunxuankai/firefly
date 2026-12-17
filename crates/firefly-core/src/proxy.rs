//! Multi-site HTTP reverse proxy and streaming reliability engine.
//!
//! Handles explicit `/s/<site-id>/...` and default active-site routing, transparent upstream
//! decompression (`gzip`, `deflate`, `br`), protocol-aware SSE heartbeats, a 64 KiB pre-output
//! SSE probe window for safe transparent retries, client-disconnect cancellation propagation,
//! plugin hook orchestration, and sanitized SQLite trace persistence.

use std::collections::{HashMap, HashSet};
use std::pin::Pin;
use std::sync::{Arc, RwLock};
use std::task::{Context as TaskContext, Poll};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use async_compression::tokio::bufread::{BrotliDecoder, DeflateDecoder, GzipDecoder};
use axum::Router;
use axum::body::Body;
use axum::extract::State;
use axum::http::header::{HeaderName, HeaderValue};
use axum::http::{HeaderMap, Method, Request, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::routing::any;
use bytes::{Bytes, BytesMut};
use futures::stream::{self, BoxStream};
use futures::{Stream, StreamExt, TryStreamExt};
use serde_json::{Map, Value, json};
use tokio::sync::{Notify, mpsc, oneshot};
use tokio_stream::wrappers::ReceiverStream;
use tokio_util::io::{ReaderStream, StreamReader};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::config::{AppConfig, AuthMode, SiteConfig};
use crate::db::{
    AttemptLogRow, Database, PluginExecutionRow, RequestLogRow, now_utc_timestamp,
};
use crate::hooks::{
    AttemptDecision, AttemptFailureInput, DiagnosticsEnrichment, DiagnosticsInput,
    HookContextInfo, PluginDispatcher, PluginExecutionRecord, RequestHookAction,
    RequestHookInput, ResponseBodyAction, ResponseHeadersAction, SseEventAction,
    SynthesizedSseEvent,
};
use crate::live::{LivePatch, LiveRequestGuard, LiveStateManager};
use crate::protocol::{
    Protocol, RouteTarget, detect_protocol, heartbeat_frame, is_openai_responses_path,
    resolve_route,
};
use crate::sse::{SseFrame, SseFrameParser};

/// Maximum bytes buffered in the pre-output SSE probe window before committing to the client.
const SSE_PROBE_LIMIT: usize = 64 * 1024;
/// Maximum bytes buffered for non-SSE upstream responses.
const MAX_BUFFERED_RESPONSE_BYTES: usize = 2 * 1024 * 1024;
/// Capacity of the channel feeding SSE response chunks to the client.
const SSE_CHANNEL_CAPACITY: usize = 64;

const HOP_BY_HOP_HEADERS: &[&str] = &[
    "connection",
    "keep-alive",
    "proxy-authenticate",
    "proxy-authorization",
    "te",
    "trailer",
    "transfer-encoding",
    "upgrade",
];

const SENSITIVE_LOG_HEADERS: &[&str] = &[
    "authorization",
    "x-api-key",
    "x-goog-api-key",
    "proxy-authorization",
    "cookie",
    "set-cookie",
];

// ============================================================================
// SiteClientPool
// ============================================================================

#[derive(Clone)]
struct CachedClient {
    proxy_url: Option<String>,
    client: reqwest::Client,
}

/// Thread-safe cache of per-site [`reqwest::Client`] instances keyed by site ID and effective proxy.
#[derive(Default)]
pub struct SiteClientPool {
    clients: Arc<RwLock<HashMap<String, CachedClient>>>,
}

impl SiteClientPool {
    pub fn new() -> Self {
        Self::default()
    }

    /// Builds a [`reqwest::Client`] configured with keep-alive, disabled automatic decompression
    /// (so Firefly handles decompression transparently without buffering SSE), and optional proxy.
    pub fn build_client(proxy_url: Option<&str>, follow_redirects: bool) -> Result<reqwest::Client> {
        let mut builder = reqwest::Client::builder()
            .pool_idle_timeout(Duration::from_secs(60))
            .tcp_keepalive(Duration::from_secs(30))
            .no_gzip()
            .no_brotli()
            .no_deflate();

        if !follow_redirects {
            builder = builder.redirect(reqwest::redirect::Policy::none());
        }

        let trimmed_proxy = proxy_url.map(str::trim).filter(|s| !s.is_empty());
        if let Some(url) = trimmed_proxy {
            let proxy = reqwest::Proxy::all(url)
                .with_context(|| format!("invalid proxy URL: {url}"))?;
            builder = builder.proxy(proxy);
        } else {
            builder = builder.no_proxy();
        }

        builder.build().context("failed to build reqwest client")
    }

    /// Returns a cached [`reqwest::Client`] for `site`, rebuilding it if the effective proxy URL changed.
    pub fn client_for_site(
        &self,
        site: &SiteConfig,
        global_proxy: Option<&str>,
    ) -> Result<reqwest::Client> {
        let effective_proxy = site
            .proxy_url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| global_proxy.map(str::trim).filter(|s| !s.is_empty()))
            .map(str::to_string);

        {
            let guard = self
                .clients
                .read()
                .unwrap_or_else(|poison| poison.into_inner());
            if let Some(cached) = guard.get(&site.id)
                && cached.proxy_url == effective_proxy
            {
                return Ok(cached.client.clone());
            }
        }

        let client = Self::build_client(effective_proxy.as_deref(), false)?;
        let mut guard = self
            .clients
            .write()
            .unwrap_or_else(|poison| poison.into_inner());
        guard.insert(
            site.id.clone(),
            CachedClient {
                proxy_url: effective_proxy,
                client: client.clone(),
            },
        );
        Ok(client)
    }

    /// Evicts all cached clients (e.g. after configuration reload).
    pub fn invalidate_all(&self) {
        let mut guard = self
            .clients
            .write()
            .unwrap_or_else(|poison| poison.into_inner());
        guard.clear();
    }
}

// ============================================================================
// ProxyState & Router
// ============================================================================

/// Shared state for the multi-site HTTP proxy router.
#[derive(Clone)]
pub struct ProxyState {
    pub config: Arc<RwLock<AppConfig>>,
    pub clients: Arc<SiteClientPool>,
    pub db: Database,
    pub live: LiveStateManager,
    pub dispatcher: Arc<dyn PluginDispatcher>,
}

/// Builds the Axum proxy router handling all HTTP methods and paths.
pub fn router(state: ProxyState) -> Router {
    Router::new().fallback(any(proxy_handler)).with_state(state)
}

// ============================================================================
// Cancellation Propagation Guards
// ============================================================================

/// Cancels `cancel` if dropped before [`CancelOnDropGuard::disarm`] is called.
/// Ensures client disconnects before HTTP response headers are sent abort in-flight work.
struct CancelOnDropGuard {
    cancel: CancellationToken,
    armed: bool,
}

impl CancelOnDropGuard {
    fn new(cancel: CancellationToken) -> Self {
        Self {
            cancel,
            armed: true,
        }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for CancelOnDropGuard {
    fn drop(&mut self) {
        if self.armed {
            self.cancel.cancel();
        }
    }
}

/// Stream wrapper that triggers `cancel` if dropped by Axum/Hyper before reaching EOF.
struct CancelOnDropStream {
    inner: ReceiverStream<Result<Bytes, std::io::Error>>,
    cancel: CancellationToken,
    completed: bool,
}

impl CancelOnDropStream {
    fn new(rx: mpsc::Receiver<Result<Bytes, std::io::Error>>, cancel: CancellationToken) -> Self {
        Self {
            inner: ReceiverStream::new(rx),
            cancel,
            completed: false,
        }
    }
}

impl Stream for CancelOnDropStream {
    type Item = Result<Bytes, std::io::Error>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<Option<Self::Item>> {
        let poll = Pin::new(&mut self.inner).poll_next(cx);
        if matches!(poll, Poll::Ready(None)) {
            self.completed = true;
        }
        poll
    }
}

impl Drop for CancelOnDropStream {
    fn drop(&mut self) {
        if !self.completed {
            self.cancel.cancel();
        }
    }
}

// ============================================================================
// Request Body Buffering / Streaming Fallback
// ============================================================================

enum RequestBodySource {
    Buffered(Bytes),
    Streaming(BoxStream<'static, Result<Bytes, std::io::Error>>),
}

async fn collect_or_stream_request_body(
    headers: &HeaderMap,
    body: Body,
    max_bytes: usize,
) -> Result<(RequestBodySource, usize, bool), (StatusCode, String)> {
    let declared_len = headers
        .get(http::header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.trim().parse::<usize>().ok());

    if let Some(len) = declared_len
        && len > max_bytes
    {
        let data_stream = body
            .into_data_stream()
            .map_err(std::io::Error::other);
        return Ok((RequestBodySource::Streaming(Box::pin(data_stream)), len, false));
    }

    let mut data_stream = body.into_data_stream();
    let mut chunks: Vec<Bytes> = Vec::new();
    let mut total = 0usize;

    while let Some(next) = data_stream.next().await {
        let chunk = next.map_err(|err| {
            (
                StatusCode::BAD_REQUEST,
                format!("failed to read request body: {err}"),
            )
        })?;
        total = total.saturating_add(chunk.len());
        chunks.push(chunk);
        if total > max_bytes {
            // Exceeded cap on chunked request: downgrade to streaming passthrough without retry.
            let prefix = stream::iter(chunks.into_iter().map(Ok::<Bytes, std::io::Error>));
            let tail = data_stream.map_err(std::io::Error::other);
            let combined = prefix.chain(tail);
            return Ok((RequestBodySource::Streaming(Box::pin(combined)), total, false));
        }
    }

    let bytes = if chunks.is_empty() {
        Bytes::new()
    } else if chunks.len() == 1 {
        chunks.pop().unwrap()
    } else {
        let mut buf = BytesMut::with_capacity(total);
        for c in chunks {
            buf.extend_from_slice(&c);
        }
        buf.freeze()
    };

    Ok((RequestBodySource::Buffered(bytes), total, true))
}

// ============================================================================
// Top-Level Proxy Handler
// ============================================================================

async fn proxy_handler(State(state): State<ProxyState>, req: Request<Body>) -> Response {
    let started_at = now_utc_timestamp();
    let started_instant = Instant::now();
    let (parts, body) = req.into_parts();
    let method = parts.method;
    let uri: Uri = parts.uri;
    let incoming_headers = parts.headers;
    let initial_query = uri.query().map(str::to_string);

    // Step A: Route & site resolution.
    let (site, upstream_path, global_proxy, max_body_bytes) = {
        let cfg = state
            .config
            .read()
            .unwrap_or_else(|poison| poison.into_inner());
        match resolve_route(uri.path()) {
            RouteTarget::Health => {
                return (
                    StatusCode::OK,
                    axum::Json(json!({ "ok": true, "service": "firefly" })),
                )
                    .into_response();
            }
            RouteTarget::Site {
                site_id,
                upstream_path,
            } => {
                let Some(site) = cfg.sites.iter().find(|s| s.id == site_id).cloned() else {
                    return json_error_response(
                        StatusCode::NOT_FOUND,
                        "site_not_found",
                        &format!("Site '{site_id}' was not found"),
                    );
                };
                (
                    site,
                    upstream_path,
                    cfg.default_proxy_url.clone(),
                    cfg.max_request_body_bytes,
                )
            }
            RouteTarget::DefaultSite { upstream_path } => {
                let resolved = if let Some(active_id) = cfg.active_site_id.as_deref() {
                    cfg.sites.iter().find(|s| s.id == active_id).cloned()
                } else if cfg.sites.len() == 1 {
                    cfg.sites.first().cloned()
                } else {
                    None
                };
                let Some(site) = resolved else {
                    return json_error_response(
                        StatusCode::SERVICE_UNAVAILABLE,
                        "no_active_site",
                        "No active upstream site is configured",
                    );
                };
                (
                    site,
                    upstream_path,
                    cfg.default_proxy_url.clone(),
                    cfg.max_request_body_bytes,
                )
            }
        }
    };

    // Step B: Buffer request body up to max_request_body_bytes (or downgrade to streaming passthrough).
    let body_is_compressed = incoming_headers
        .get(http::header::CONTENT_ENCODING)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|s| !s.trim().is_empty() && !s.trim().eq_ignore_ascii_case("identity"));

    let (body_source, req_body_len, retry_allowed) =
        match collect_or_stream_request_body(&incoming_headers, body, max_body_bytes).await {
            Ok(res) => res,
            Err((status, msg)) => return json_error_response(status, "invalid_request_body", &msg),
        };

    let request_id = Uuid::new_v4().to_string();
    let initial_protocol = detect_protocol(&upstream_path);

    // Step C: Register live request & wire cancellation propagation.
    let guard = state.live.register(
        request_id.clone(),
        site.id.clone(),
        site.name.clone(),
        initial_protocol,
        upstream_path.clone(),
    );
    let cancel = guard.cancel_token();
    let retry_notify = guard.retry_notify();

    // If the client disconnects before response headers arrive, this guard cancels the coordinator.
    let mut pre_header_cancel_guard = CancelOnDropGuard::new(cancel.clone());

    let (response_tx, response_rx) = oneshot::channel::<Response>();

    let job = ProxyJob {
        state,
        request_id,
        started_at,
        started_instant,
        method,
        site,
        global_proxy,
        upstream_path,
        query: initial_query,
        incoming_headers,
        body_source,
        req_body_len,
        body_is_compressed,
        retry_allowed,
        guard,
        cancel,
        retry_notify,
        response_tx: Some(response_tx),
    };

    tokio::spawn(run_proxy_job(job));

    match response_rx.await {
        Ok(resp) => {
            pre_header_cancel_guard.disarm();
            resp
        }
        Err(_) => {
            // Coordinator exited without sending a response (e.g. cancelled).
            pre_header_cancel_guard.disarm();
            json_error_response(
                StatusCode::BAD_GATEWAY,
                "proxy_aborted",
                "Proxy request terminated before upstream response",
            )
        }
    }
}

// ============================================================================
// Coordinator Task & Streaming Reliability Loop
// ============================================================================

struct ProxyJob {
    state: ProxyState,
    request_id: String,
    started_at: String,
    started_instant: Instant,
    method: Method,
    site: SiteConfig,
    global_proxy: Option<String>,
    upstream_path: String,
    query: Option<String>,
    incoming_headers: HeaderMap,
    body_source: RequestBodySource,
    req_body_len: usize,
    body_is_compressed: bool,
    retry_allowed: bool,
    guard: LiveRequestGuard,
    cancel: CancellationToken,
    retry_notify: Arc<Notify>,
    response_tx: Option<oneshot::Sender<Response>>,
}

struct FinalizeMeta {
    status: Option<u16>,
    response_status: Option<String>,
    attempts: u32,
    retries: u32,
    rate_limit_kind: Option<String>,
    error_code: Option<String>,
    error_type: Option<String>,
}

async fn run_proxy_job(mut job: ProxyJob) {
    let mut effective_path = job.upstream_path.clone();
    let mut effective_query = job.query.clone();
    let mut effective_headers = header_map_to_lowercase_map(&job.incoming_headers);
    let mut plugin_exec_rows: Vec<PluginExecutionRow> = Vec::new();
    let mut attempts_log: Vec<AttemptLogRow> = Vec::new();

    let mut protocol = detect_protocol(&effective_path);

    // Step D: Execute `on_request` hook.
    let hook_body = match &job.body_source {
        RequestBodySource::Buffered(b) => b.clone(),
        RequestBodySource::Streaming(_) => Bytes::new(),
    };

    let req_hook_ctx = HookContextInfo {
        request_id: job.request_id.clone(),
        site: job.site.clone(),
        protocol,
        method: job.method.as_str().to_string(),
        path: effective_path.clone(),
        query: effective_query.clone(),
        attempt: 0,
        bucket_retries: HashMap::new(),
        total_retries: 0,
        elapsed_ms: elapsed_ms(job.started_instant),
        cancel: job.cancel.clone(),
    };
    let req_hook_input = RequestHookInput {
        method: job.method.as_str().to_string(),
        path: effective_path.clone(),
        query: effective_query.clone(),
        headers: effective_headers.clone(),
        body: hook_body,
        body_is_compressed: job.body_is_compressed,
    };

    let req_hook_res = job
        .state
        .dispatcher
        .on_request(&req_hook_ctx, &req_hook_input)
        .await;
    record_plugin_executions(&job.request_id, req_hook_res.executions, &mut plugin_exec_rows);

    match req_hook_res.value {
        RequestHookAction::Pass => {}
        RequestHookAction::Rewrite {
            path,
            query,
            headers,
            body,
        } => {
            if let Some(new_path) = path {
                effective_path = format!("/{}", new_path.trim_start_matches('/'));
                protocol = detect_protocol(&effective_path);
            }
            if let Some(new_query) = query {
                effective_query = if new_query.is_empty() {
                    None
                } else {
                    Some(new_query)
                };
            }
            if let Some(hdr_overrides) = headers {
                for (k, v) in hdr_overrides {
                    effective_headers.insert(k.to_ascii_lowercase(), v);
                }
            }
            if let Some(new_body) = body {
                job.req_body_len = new_body.len();
                job.body_source = RequestBodySource::Buffered(new_body);
                job.retry_allowed = true;
                // Body changed -> remove stale content-length so reqwest recomputes it.
                effective_headers.remove("content-length");
            }
        }
        RequestHookAction::Respond {
            status,
            headers,
            body,
            sse_events,
        } => {
            let resp = build_short_circuit_response(status, headers, body, sse_events);
            let meta = FinalizeMeta {
                status: Some(status),
                response_status: Some("plugin_respond".to_string()),
                attempts: 0,
                retries: 0,
                rate_limit_kind: None,
                error_code: None,
                error_type: None,
            };
            finalize_and_persist(
                &mut job,
                protocol,
                &effective_path,
                &effective_query,
                &effective_headers,
                meta,
                &attempts_log,
                &mut plugin_exec_rows,
            )
            .await;
            if let Some(tx) = job.response_tx.take() {
                let _ = tx.send(resp);
            }
            return;
        }
    }

    // Build client for site.
    let client = match job
        .state
        .clients
        .client_for_site(&job.site, job.global_proxy.as_deref())
    {
        Ok(c) => c,
        Err(err) => {
            let msg = format!("Failed to initialize HTTP client for site '{}': {err}", job.site.id);
            let meta = FinalizeMeta {
                status: Some(StatusCode::BAD_GATEWAY.as_u16()),
                response_status: Some("client_init_error".into()),
                attempts: 0,
                retries: 0,
                rate_limit_kind: None,
                error_code: Some("client_init_error".into()),
                error_type: Some("proxy_error".into()),
            };
            finalize_and_persist(
                &mut job,
                protocol,
                &effective_path,
                &effective_query,
                &effective_headers,
                meta,
                &attempts_log,
                &mut plugin_exec_rows,
            )
            .await;
            if let Some(tx) = job.response_tx.take() {
                let _ = tx.send(json_error_response(
                    StatusCode::BAD_GATEWAY,
                    "client_init_error",
                    &msg,
                ));
            }
            return;
        }
    };

    // Determine whether the client expects an SSE stream.
    let buffered_body_for_detect = match &job.body_source {
        RequestBodySource::Buffered(b) => Some(b),
        RequestBodySource::Streaming(_) => None,
    };
    let wants_sse = detect_wants_sse(
        &effective_headers,
        &effective_path,
        buffered_body_for_detect,
        job.body_is_compressed,
    );

    // Step E: Build upstream URL and outgoing request headers (auth injection + hop-by-hop strip).
    let upstream_url = build_upstream_url(&job.site.base_url, &effective_path, effective_query.as_deref());
    let upstream_headers =
        prepare_upstream_headers(&effective_headers, &job.site, protocol);

    // Step F: Attempt loop with streaming reliability.
    let (default_hb_ms, default_idle_ms) = job.state.dispatcher.site_timeouts(&job.site);
    let mut heartbeat_ms = default_hb_ms;
    let mut idle_timeout_ms = default_idle_ms;

    let mut attempt: u32 = 0;
    let mut bucket_retries: HashMap<String, u32> = HashMap::new();
    let mut total_retries: u32 = 0;
    let mut consecutive_connect_retries: u32 = 0;
    let mut output_committed = false;
    let mut heartbeat_opened = false;
    let mut sse_tx: Option<mpsc::Sender<Result<Bytes, std::io::Error>>> = None;

    let mut final_status: Option<u16> = None;
    let mut final_response_status: Option<String> = None;
    let mut final_rate_limit_kind: Option<String> = None;
    let mut final_error_code: Option<String> = None;
    let mut final_error_type: Option<String> = None;
    let mut pending_response: Option<Response> = None;

    // Move streaming body out if non-buffered (can only be used once).
    let mut body_source = std::mem::replace(
        &mut job.body_source,
        RequestBodySource::Buffered(Bytes::new()),
    );
    let request_body_snapshot = match &body_source {
        RequestBodySource::Buffered(b) => Some(b.clone()),
        RequestBodySource::Streaming(_) => None,
    };

    loop {
        if job.cancel.is_cancelled() {
            final_error_code = Some("client_disconnected".into());
            final_response_status = Some("cancelled".into());
            break;
        }

        attempt += 1;
        let attempt_started_at = now_utc_timestamp();
        let attempt_instant = Instant::now();

        job.state.live.update(
            &job.request_id,
            LivePatch {
                phase: Some("connecting".into()),
                attempt: Some(attempt),
                retries: Some(total_retries),
                clear_retry_in: true,
                ..Default::default()
            },
        );

        let req_method = match reqwest::Method::from_bytes(job.method.as_str().as_bytes()) {
            Ok(m) => m,
            Err(_) => {
                final_status = Some(StatusCode::BAD_REQUEST.as_u16());
                final_error_code = Some("invalid_method".into());
                pending_response = Some(json_error_response(
                    StatusCode::BAD_REQUEST,
                    "invalid_method",
                    "Unsupported HTTP method",
                ));
                break;
            }
        };

        let mut req_builder = client.request(req_method, &upstream_url);
        for (k, v) in &upstream_headers {
            req_builder = req_builder.header(k.as_str(), v.as_str());
        }

        match &mut body_source {
            RequestBodySource::Buffered(bytes) => {
                if !bytes.is_empty() {
                    req_builder = req_builder.body(bytes.clone());
                }
            }
            RequestBodySource::Streaming(_) => {
                let owned = std::mem::replace(
                    &mut body_source,
                    RequestBodySource::Buffered(Bytes::new()),
                );
                if let RequestBodySource::Streaming(stream) = owned {
                    req_builder = req_builder.body(reqwest::Body::wrap_stream(stream));
                }
            }
        }

        // Send upstream request with idle timeout, cancellation, and active SSE heartbeats.
        let send_outcome = send_with_reliability(
            req_builder.send(),
            &job.cancel,
            idle_timeout_ms,
            heartbeat_ms,
            heartbeat_opened,
            &sse_tx,
            protocol,
            &effective_path,
        )
        .await;

        let upstream_resp = match send_outcome {
            SendOutcome::Cancelled => {
                attempts_log.push(AttemptLogRow {
                    id: None,
                    request_id: job.request_id.clone(),
                    attempt,
                    started_at: attempt_started_at,
                    duration_ms: elapsed_ms(attempt_instant) as i64,
                    connection_phase: Some("connecting".into()),
                    reused_socket: None,
                    upstream_response_received: false,
                    upstream_status: None,
                    last_upstream_event: None,
                    last_upstream_event_age_ms: None,
                    retry_reason: None,
                    retry_delay_ms: None,
                    stop_reason: Some("client_disconnected".into()),
                    error_code: Some("client_disconnected".into()),
                });
                final_error_code = Some("client_disconnected".into());
                final_response_status = Some("cancelled".into());
                break;
            }
            SendOutcome::IdleTimeout => {
                let ctx = make_hook_ctx(
                    &job,
                    protocol,
                    &effective_path,
                    &effective_query,
                    attempt,
                    &bucket_retries,
                    total_retries,
                );
                let failure = AttemptFailureInput {
                    stage: "idle_timeout".into(),
                    status: None,
                    headers: HashMap::new(),
                    body_text: None,
                    sse_event: None,
                    connect_error_code: Some("upstream_idle_timeout".into()),
                    is_pre_connect: false,
                    consecutive_connect_retries,
                    output_committed,
                    has_response_output: output_committed,
                };
                if job.retry_allowed && !output_committed {
                    let decision = job.state.dispatcher.classify_attempt(&ctx, &failure).await;
                    record_plugin_executions(
                        &job.request_id,
                        decision.executions,
                        &mut plugin_exec_rows,
                    );
                    if let Some(retry_plan) = try_consume_retry_budget(
                        decision.value,
                        &mut bucket_retries,
                        &mut total_retries,
                        &mut heartbeat_ms,
                        &mut idle_timeout_ms,
                    ) {
                        attempts_log.push(AttemptLogRow {
                            id: None,
                            request_id: job.request_id.clone(),
                            attempt,
                            started_at: attempt_started_at,
                            duration_ms: elapsed_ms(attempt_instant) as i64,
                            connection_phase: Some("waiting_headers".into()),
                            reused_socket: None,
                            upstream_response_received: false,
                            upstream_status: None,
                            last_upstream_event: None,
                            last_upstream_event_age_ms: None,
                            retry_reason: Some(retry_plan.reason.clone()),
                            retry_delay_ms: Some(retry_plan.delay_ms as i64),
                            stop_reason: None,
                            error_code: Some("upstream_idle_timeout".into()),
                        });
                        if let Some(rl) = &retry_plan.rate_limit_kind {
                            final_rate_limit_kind = Some(rl.clone());
                        }
                        let wait = wait_before_retry(
                            &mut job,
                            &retry_plan,
                            total_retries,
                            wants_sse,
                            heartbeat_ms,
                            protocol,
                            &effective_path,
                            &mut heartbeat_opened,
                            &mut sse_tx,
                        )
                        .await;
                        if matches!(wait, WaitOutcome::Cancelled) {
                            final_error_code = Some("client_disconnected".into());
                            final_response_status = Some("cancelled".into());
                            break;
                        }
                        continue;
                    }
                }

                attempts_log.push(AttemptLogRow {
                    id: None,
                    request_id: job.request_id.clone(),
                    attempt,
                    started_at: attempt_started_at,
                    duration_ms: elapsed_ms(attempt_instant) as i64,
                    connection_phase: Some("waiting_headers".into()),
                    reused_socket: None,
                    upstream_response_received: false,
                    upstream_status: None,
                    last_upstream_event: None,
                    last_upstream_event_age_ms: None,
                    retry_reason: None,
                    retry_delay_ms: None,
                    stop_reason: Some("upstream_idle_timeout".into()),
                    error_code: Some("upstream_idle_timeout".into()),
                });
                final_error_code = Some("upstream_idle_timeout".into());
                final_error_type = Some("timeout".into());
                final_response_status = Some("timeout".into());
                if let Some(tx) = &sse_tx {
                    final_status = Some(StatusCode::OK.as_u16());
                    let frame = terminal_sse_error_frame(
                        protocol,
                        &effective_path,
                        "upstream_idle_timeout",
                        "Upstream timed out before sending response headers",
                    );
                    let _ = tx.send(Ok(frame)).await;
                } else {
                    final_status = Some(StatusCode::GATEWAY_TIMEOUT.as_u16());
                    pending_response = Some(json_error_response(
                        StatusCode::GATEWAY_TIMEOUT,
                        "upstream_idle_timeout",
                        "Upstream timed out before sending response headers",
                    ));
                }
                break;
            }
            SendOutcome::Err(err) => {
                let is_pre_connect = err.is_connect() || err.is_timeout();
                let err_code = classify_reqwest_error(&err);
                let ctx = make_hook_ctx(
                    &job,
                    protocol,
                    &effective_path,
                    &effective_query,
                    attempt,
                    &bucket_retries,
                    total_retries,
                );
                let failure = AttemptFailureInput {
                    stage: "connect".into(),
                    status: None,
                    headers: HashMap::new(),
                    body_text: Some(err.to_string()),
                    sse_event: None,
                    connect_error_code: Some(err_code.clone()),
                    is_pre_connect,
                    consecutive_connect_retries,
                    output_committed,
                    has_response_output: output_committed,
                };

                struct FailMeta {
                    stop_reason: Option<String>,
                    rate_limit_kind: Option<String>,
                    error_code: Option<String>,
                    error_type: Option<String>,
                }

                let mut fail_meta: Option<FailMeta> = None;
                if job.retry_allowed && !output_committed {
                    let decision = job.state.dispatcher.classify_attempt(&ctx, &failure).await;
                    record_plugin_executions(
                        &job.request_id,
                        decision.executions,
                        &mut plugin_exec_rows,
                    );
                    match decision.value {
                        AttemptDecision::Fail {
                            stop_reason,
                            rate_limit_kind,
                            error_code,
                            error_type,
                        } => {
                            fail_meta = Some(FailMeta {
                                stop_reason,
                                rate_limit_kind,
                                error_code,
                                error_type,
                            });
                        }
                        other => {
                            if let Some(retry_plan) = try_consume_retry_budget(
                                other,
                                &mut bucket_retries,
                                &mut total_retries,
                                &mut heartbeat_ms,
                                &mut idle_timeout_ms,
                            ) {
                                consecutive_connect_retries += 1;
                                attempts_log.push(AttemptLogRow {
                                    id: None,
                                    request_id: job.request_id.clone(),
                                    attempt,
                                    started_at: attempt_started_at,
                                    duration_ms: elapsed_ms(attempt_instant) as i64,
                                    connection_phase: Some("connecting".into()),
                                    reused_socket: None,
                                    upstream_response_received: false,
                                    upstream_status: None,
                                    last_upstream_event: None,
                                    last_upstream_event_age_ms: None,
                                    retry_reason: Some(retry_plan.reason.clone()),
                                    retry_delay_ms: Some(retry_plan.delay_ms as i64),
                                    stop_reason: None,
                                    error_code: Some(err_code),
                                });
                                if let Some(rl) = &retry_plan.rate_limit_kind {
                                    final_rate_limit_kind = Some(rl.clone());
                                }
                                let wait = wait_before_retry(
                                    &mut job,
                                    &retry_plan,
                                    total_retries,
                                    wants_sse,
                                    heartbeat_ms,
                                    protocol,
                                    &effective_path,
                                    &mut heartbeat_opened,
                                    &mut sse_tx,
                                )
                                .await;
                                if matches!(wait, WaitOutcome::Cancelled) {
                                    final_error_code = Some("client_disconnected".into());
                                    final_response_status = Some("cancelled".into());
                                    break;
                                }
                                continue;
                            }
                        }
                    }
                }

                let FailMeta {
                    stop_reason,
                    rate_limit_kind: rl_kind,
                    error_code: custom_err_code,
                    error_type: custom_err_type,
                } = fail_meta.unwrap_or_else(|| FailMeta {
                    stop_reason: Some(err_code.clone()),
                    rate_limit_kind: None,
                    error_code: Some(err_code.clone()),
                    error_type: Some("connect_error".into()),
                });
                attempts_log.push(AttemptLogRow {
                    id: None,
                    request_id: job.request_id.clone(),
                    attempt,
                    started_at: attempt_started_at,
                    duration_ms: elapsed_ms(attempt_instant) as i64,
                    connection_phase: Some("connecting".into()),
                    reused_socket: None,
                    upstream_response_received: false,
                    upstream_status: None,
                    last_upstream_event: None,
                    last_upstream_event_age_ms: None,
                    retry_reason: None,
                    retry_delay_ms: None,
                    stop_reason,
                    error_code: custom_err_code.clone().or(Some(err_code.clone())),
                });

                let status_code = if err.is_timeout() {
                    StatusCode::GATEWAY_TIMEOUT
                } else {
                    StatusCode::BAD_GATEWAY
                };
                final_rate_limit_kind = rl_kind.or(final_rate_limit_kind);
                final_error_code = custom_err_code.or(Some(err_code.clone()));
                final_error_type = custom_err_type.or(Some("connect_error".into()));
                final_response_status = Some("error".into());
                let msg = format!("Upstream connection failed: {err}");
                if let Some(tx) = &sse_tx {
                    final_status = Some(StatusCode::OK.as_u16());
                    let frame = terminal_sse_error_frame(
                        protocol,
                        &effective_path,
                        final_error_code.as_deref().unwrap_or("upstream_connect_error"),
                        &msg,
                    );
                    let _ = tx.send(Ok(frame)).await;
                } else {
                    final_status = Some(status_code.as_u16());
                    pending_response = Some(json_error_response(
                        status_code,
                        final_error_code.as_deref().unwrap_or("upstream_connect_error"),
                        &msg,
                    ));
                }
                break;
            }
            SendOutcome::Ok(resp) => resp,
        };

        // Headers received -> reset consecutive pre-connect retries.
        consecutive_connect_retries = 0;

        let status = upstream_resp.status().as_u16();
        let raw_resp_headers = upstream_resp.headers().clone();
        let content_encoding = raw_resp_headers
            .get(http::header::CONTENT_ENCODING)
            .and_then(|v| v.to_str().ok())
            .map(|s| s.trim().to_ascii_lowercase());
        let content_type = raw_resp_headers
            .get(http::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_string();
        let is_sse = content_type.to_ascii_lowercase().contains("text/event-stream");

        let (mut decoded_stream, was_decompressed) =
            decompress_response_stream(upstream_resp, content_encoding.as_deref());

        let mut resp_headers_map = clean_response_headers(&raw_resp_headers, was_decompressed);

        // Execute `on_response_headers` hook.
        let hdr_ctx = make_hook_ctx(
            &job,
            protocol,
            &effective_path,
            &effective_query,
            attempt,
            &bucket_retries,
            total_retries,
        );
        let hdr_res = job
            .state
            .dispatcher
            .on_response_headers(&hdr_ctx, status, &resp_headers_map)
            .await;
        record_plugin_executions(&job.request_id, hdr_res.executions, &mut plugin_exec_rows);

        match hdr_res.value {
            ResponseHeadersAction::Pass => {}
            ResponseHeadersAction::ModifyHeaders(overrides) => {
                for (k, v) in overrides {
                    resp_headers_map.insert(k.to_ascii_lowercase(), v);
                }
            }
            ResponseHeadersAction::ProtocolError {
                status: err_status,
                code,
                message,
            } => {
                attempts_log.push(AttemptLogRow {
                    id: None,
                    request_id: job.request_id.clone(),
                    attempt,
                    started_at: attempt_started_at,
                    duration_ms: elapsed_ms(attempt_instant) as i64,
                    connection_phase: Some("headers".into()),
                    reused_socket: None,
                    upstream_response_received: true,
                    upstream_status: Some(status),
                    last_upstream_event: None,
                    last_upstream_event_age_ms: None,
                    retry_reason: None,
                    retry_delay_ms: None,
                    stop_reason: Some("protocol_error".into()),
                    error_code: Some(code.clone()),
                });
                final_error_code = Some(code.clone());
                final_error_type = Some("protocol_error".into());
                final_response_status = Some("error".into());
                if let Some(tx) = &sse_tx {
                    final_status = Some(StatusCode::OK.as_u16());
                    let frame = terminal_sse_error_frame(
                        protocol,
                        &effective_path,
                        &code,
                        &message,
                    );
                    let _ = tx.send(Ok(frame)).await;
                } else {
                    let st = StatusCode::from_u16(err_status).unwrap_or(StatusCode::BAD_GATEWAY);
                    final_status = Some(st.as_u16());
                    pending_response = Some(json_error_response(st, &code, &message));
                }
                break;
            }
        }

        // Branch 1: Streaming SSE response (with 64 KiB pre-output probe window).
        if is_sse && status < 400 {
            job.state.live.update(
                &job.request_id,
                LivePatch {
                    phase: Some("streaming".into()),
                    attempt: Some(attempt),
                    retries: Some(total_retries),
                    clear_retry_in: true,
                    ..Default::default()
                },
            );

            let sse_outcome = handle_sse_attempt(
                &mut job,
                &mut decoded_stream,
                status,
                &resp_headers_map,
                protocol,
                &effective_path,
                &effective_query,
                attempt,
                &bucket_retries,
                total_retries,
                consecutive_connect_retries,
                heartbeat_ms,
                idle_timeout_ms,
                &mut output_committed,
                &mut heartbeat_opened,
                &mut sse_tx,
                &mut plugin_exec_rows,
            )
            .await;

            match sse_outcome {
                SseAttemptOutcome::Finished {
                    last_event,
                    last_event_age_ms,
                    error_code,
                    error_type,
                } => {
                    attempts_log.push(AttemptLogRow {
                        id: None,
                        request_id: job.request_id.clone(),
                        attempt,
                        started_at: attempt_started_at,
                        duration_ms: elapsed_ms(attempt_instant) as i64,
                        connection_phase: Some("streaming".into()),
                        reused_socket: None,
                        upstream_response_received: true,
                        upstream_status: Some(status),
                        last_upstream_event: last_event,
                        last_upstream_event_age_ms: last_event_age_ms,
                        retry_reason: None,
                        retry_delay_ms: None,
                        stop_reason: error_code.clone(),
                        error_code: error_code.clone(),
                    });
                    final_status = Some(status);
                    final_response_status = Some(if error_code.is_some() {
                        "stream_error".into()
                    } else {
                        "completed".into()
                    });
                    final_error_code = error_code;
                    final_error_type = error_type;
                    break;
                }
                SseAttemptOutcome::RetryRequested {
                    decision,
                    last_event,
                    last_event_age_ms,
                    error_code,
                } => {
                    if let Some(retry_plan) = try_consume_retry_budget(
                        decision,
                        &mut bucket_retries,
                        &mut total_retries,
                        &mut heartbeat_ms,
                        &mut idle_timeout_ms,
                    ) {
                        attempts_log.push(AttemptLogRow {
                            id: None,
                            request_id: job.request_id.clone(),
                            attempt,
                            started_at: attempt_started_at,
                            duration_ms: elapsed_ms(attempt_instant) as i64,
                            connection_phase: Some("sse_probe".into()),
                            reused_socket: None,
                            upstream_response_received: true,
                            upstream_status: Some(status),
                            last_upstream_event: last_event,
                            last_upstream_event_age_ms: last_event_age_ms,
                            retry_reason: Some(retry_plan.reason.clone()),
                            retry_delay_ms: Some(retry_plan.delay_ms as i64),
                            stop_reason: None,
                            error_code,
                        });
                        if let Some(rl) = &retry_plan.rate_limit_kind {
                            final_rate_limit_kind = Some(rl.clone());
                        }
                        let wait = wait_before_retry(
                            &mut job,
                            &retry_plan,
                            total_retries,
                            wants_sse,
                            heartbeat_ms,
                            protocol,
                            &effective_path,
                            &mut heartbeat_opened,
                            &mut sse_tx,
                        )
                        .await;
                        if matches!(wait, WaitOutcome::Cancelled) {
                            final_error_code = Some("client_disconnected".into());
                            final_response_status = Some("cancelled".into());
                            break;
                        }
                        continue;
                    }

                    // Retry budget exhausted while in probe -> send terminal error.
                    attempts_log.push(AttemptLogRow {
                        id: None,
                        request_id: job.request_id.clone(),
                        attempt,
                        started_at: attempt_started_at,
                        duration_ms: elapsed_ms(attempt_instant) as i64,
                        connection_phase: Some("sse_probe".into()),
                        reused_socket: None,
                        upstream_response_received: true,
                        upstream_status: Some(status),
                        last_upstream_event: last_event,
                        last_upstream_event_age_ms: last_event_age_ms,
                        retry_reason: None,
                        retry_delay_ms: None,
                        stop_reason: Some("retry_budget_exhausted".into()),
                        error_code: error_code.clone(),
                    });
                    let code = error_code.unwrap_or_else(|| "sse_probe_error".into());
                    final_error_code = Some(code.clone());
                    final_response_status = Some("error".into());
                    if let Some(tx) = &sse_tx {
                        final_status = Some(StatusCode::OK.as_u16());
                        let frame = terminal_sse_error_frame(
                            protocol,
                            &effective_path,
                            &code,
                            "Upstream SSE error and retry budget exhausted",
                        );
                        let _ = tx.send(Ok(frame)).await;
                    } else {
                        final_status = Some(StatusCode::BAD_GATEWAY.as_u16());
                        pending_response = Some(json_error_response(
                            StatusCode::BAD_GATEWAY,
                            &code,
                            "Upstream SSE error and retry budget exhausted",
                        ));
                    }
                    break;
                }
                SseAttemptOutcome::IdleTimeoutPreCommit {
                    last_event,
                    last_event_age_ms,
                } => {
                    attempts_log.push(AttemptLogRow {
                        id: None,
                        request_id: job.request_id.clone(),
                        attempt,
                        started_at: attempt_started_at,
                        duration_ms: elapsed_ms(attempt_instant) as i64,
                        connection_phase: Some("sse_probe".into()),
                        reused_socket: None,
                        upstream_response_received: true,
                        upstream_status: Some(status),
                        last_upstream_event: last_event,
                        last_upstream_event_age_ms: last_event_age_ms,
                        retry_reason: None,
                        retry_delay_ms: None,
                        stop_reason: Some("upstream_idle_timeout".into()),
                        error_code: Some("upstream_idle_timeout".into()),
                    });
                    final_error_code = Some("upstream_idle_timeout".into());
                    final_error_type = Some("timeout".into());
                    final_response_status = Some("timeout".into());
                    if let Some(tx) = &sse_tx {
                        final_status = Some(StatusCode::OK.as_u16());
                        let frame = terminal_sse_error_frame(
                            protocol,
                            &effective_path,
                            "upstream_idle_timeout",
                            "Upstream stream went idle before producing output",
                        );
                        let _ = tx.send(Ok(frame)).await;
                    } else {
                        final_status = Some(StatusCode::GATEWAY_TIMEOUT.as_u16());
                        pending_response = Some(json_error_response(
                            StatusCode::GATEWAY_TIMEOUT,
                            "upstream_idle_timeout",
                            "Upstream stream went idle before producing output",
                        ));
                    }
                    break;
                }
                SseAttemptOutcome::Cancelled {
                    last_event,
                    last_event_age_ms,
                } => {
                    attempts_log.push(AttemptLogRow {
                        id: None,
                        request_id: job.request_id.clone(),
                        attempt,
                        started_at: attempt_started_at,
                        duration_ms: elapsed_ms(attempt_instant) as i64,
                        connection_phase: Some("streaming".into()),
                        reused_socket: None,
                        upstream_response_received: true,
                        upstream_status: Some(status),
                        last_upstream_event: last_event,
                        last_upstream_event_age_ms: last_event_age_ms,
                        retry_reason: None,
                        retry_delay_ms: None,
                        stop_reason: Some("client_disconnected".into()),
                        error_code: Some("client_disconnected".into()),
                    });
                    final_status = Some(status);
                    final_error_code = Some("client_disconnected".into());
                    final_response_status = Some("cancelled".into());
                    break;
                }
            }
        }

        // Branch 2: Non-SSE response (or error HTTP status >= 400).
        let read_outcome = read_buffered_response_body(
            &mut decoded_stream,
            &job.cancel,
            idle_timeout_ms,
            heartbeat_ms,
            heartbeat_opened,
            &sse_tx,
            protocol,
            &effective_path,
            MAX_BUFFERED_RESPONSE_BYTES,
        )
        .await;

        let body_bytes = match read_outcome {
            BodyReadOutcome::Ok(bytes) => bytes,
            BodyReadOutcome::Cancelled => {
                attempts_log.push(AttemptLogRow {
                    id: None,
                    request_id: job.request_id.clone(),
                    attempt,
                    started_at: attempt_started_at,
                    duration_ms: elapsed_ms(attempt_instant) as i64,
                    connection_phase: Some("response_body".into()),
                    reused_socket: None,
                    upstream_response_received: true,
                    upstream_status: Some(status),
                    last_upstream_event: None,
                    last_upstream_event_age_ms: None,
                    retry_reason: None,
                    retry_delay_ms: None,
                    stop_reason: Some("client_disconnected".into()),
                    error_code: Some("client_disconnected".into()),
                });
                final_error_code = Some("client_disconnected".into());
                final_response_status = Some("cancelled".into());
                break;
            }
            BodyReadOutcome::IdleTimeout => {
                attempts_log.push(AttemptLogRow {
                    id: None,
                    request_id: job.request_id.clone(),
                    attempt,
                    started_at: attempt_started_at,
                    duration_ms: elapsed_ms(attempt_instant) as i64,
                    connection_phase: Some("response_body".into()),
                    reused_socket: None,
                    upstream_response_received: true,
                    upstream_status: Some(status),
                    last_upstream_event: None,
                    last_upstream_event_age_ms: None,
                    retry_reason: None,
                    retry_delay_ms: None,
                    stop_reason: Some("upstream_idle_timeout".into()),
                    error_code: Some("upstream_idle_timeout".into()),
                });
                final_error_code = Some("upstream_idle_timeout".into());
                final_error_type = Some("timeout".into());
                final_response_status = Some("timeout".into());
                if let Some(tx) = &sse_tx {
                    final_status = Some(StatusCode::OK.as_u16());
                    let frame = terminal_sse_error_frame(
                        protocol,
                        &effective_path,
                        "upstream_idle_timeout",
                        "Upstream timed out while streaming response body",
                    );
                    let _ = tx.send(Ok(frame)).await;
                } else {
                    final_status = Some(StatusCode::GATEWAY_TIMEOUT.as_u16());
                    pending_response = Some(json_error_response(
                        StatusCode::GATEWAY_TIMEOUT,
                        "upstream_idle_timeout",
                        "Upstream timed out while streaming response body",
                    ));
                }
                break;
            }
            BodyReadOutcome::IoError(err) => {
                attempts_log.push(AttemptLogRow {
                    id: None,
                    request_id: job.request_id.clone(),
                    attempt,
                    started_at: attempt_started_at,
                    duration_ms: elapsed_ms(attempt_instant) as i64,
                    connection_phase: Some("response_body".into()),
                    reused_socket: None,
                    upstream_response_received: true,
                    upstream_status: Some(status),
                    last_upstream_event: None,
                    last_upstream_event_age_ms: None,
                    retry_reason: None,
                    retry_delay_ms: None,
                    stop_reason: Some("upstream_read_error".into()),
                    error_code: Some("upstream_read_error".into()),
                });
                let msg = format!("Failed reading upstream response body: {err}");
                final_error_code = Some("upstream_read_error".into());
                final_response_status = Some("error".into());
                if let Some(tx) = &sse_tx {
                    final_status = Some(StatusCode::OK.as_u16());
                    let frame = terminal_sse_error_frame(
                        protocol,
                        &effective_path,
                        "upstream_read_error",
                        &msg,
                    );
                    let _ = tx.send(Ok(frame)).await;
                } else {
                    final_status = Some(StatusCode::BAD_GATEWAY.as_u16());
                    pending_response = Some(json_error_response(
                        StatusCode::BAD_GATEWAY,
                        "upstream_read_error",
                        &msg,
                    ));
                }
                break;
            }
        };

        // Classify retryable non-SSE errors (status >= 400).
        let mut body_stop_reason: Option<String> = None;
        if status >= 400 && job.retry_allowed && !output_committed {
            let body_text = String::from_utf8_lossy(&body_bytes).into_owned();
            let ctx = make_hook_ctx(
                &job,
                protocol,
                &effective_path,
                &effective_query,
                attempt,
                &bucket_retries,
                total_retries,
            );
            let failure = AttemptFailureInput {
                stage: "response_body".into(),
                status: Some(status),
                headers: resp_headers_map.clone(),
                body_text: Some(body_text),
                sse_event: None,
                connect_error_code: None,
                is_pre_connect: false,
                consecutive_connect_retries,
                output_committed,
                has_response_output: false,
            };
            let decision = job.state.dispatcher.classify_attempt(&ctx, &failure).await;
            record_plugin_executions(&job.request_id, decision.executions, &mut plugin_exec_rows);

            match decision.value {
                AttemptDecision::Fail {
                    stop_reason,
                    rate_limit_kind,
                    error_code,
                    error_type,
                } => {
                    body_stop_reason = stop_reason;
                    final_rate_limit_kind = rate_limit_kind.or(final_rate_limit_kind);
                    final_error_code = error_code.or(final_error_code);
                    final_error_type = error_type.or(final_error_type);
                }
                other => {
                    if let Some(retry_plan) = try_consume_retry_budget(
                        other,
                        &mut bucket_retries,
                        &mut total_retries,
                        &mut heartbeat_ms,
                        &mut idle_timeout_ms,
                    ) {
                        attempts_log.push(AttemptLogRow {
                            id: None,
                            request_id: job.request_id.clone(),
                            attempt,
                            started_at: attempt_started_at,
                            duration_ms: elapsed_ms(attempt_instant) as i64,
                            connection_phase: Some("response_body".into()),
                            reused_socket: None,
                            upstream_response_received: true,
                            upstream_status: Some(status),
                            last_upstream_event: None,
                            last_upstream_event_age_ms: None,
                            retry_reason: Some(retry_plan.reason.clone()),
                            retry_delay_ms: Some(retry_plan.delay_ms as i64),
                            stop_reason: None,
                            error_code: Some(format!("http_{status}")),
                        });
                        if let Some(rl) = &retry_plan.rate_limit_kind {
                            final_rate_limit_kind = Some(rl.clone());
                        }
                        let wait = wait_before_retry(
                            &mut job,
                            &retry_plan,
                            total_retries,
                            wants_sse,
                            heartbeat_ms,
                            protocol,
                            &effective_path,
                            &mut heartbeat_opened,
                            &mut sse_tx,
                        )
                        .await;
                        if matches!(wait, WaitOutcome::Cancelled) {
                            final_error_code = Some("client_disconnected".into());
                            final_response_status = Some("cancelled".into());
                            break;
                        }
                        continue;
                    }
                }
            }
        }

        // Run `on_response_body` hook.
        let body_ctx = make_hook_ctx(
            &job,
            protocol,
            &effective_path,
            &effective_query,
            attempt,
            &bucket_retries,
            total_retries,
        );
        let body_res = job
            .state
            .dispatcher
            .on_response_body(
                &body_ctx,
                status,
                &content_type,
                &body_bytes,
                heartbeat_opened,
            )
            .await;
        record_plugin_executions(&job.request_id, body_res.executions, &mut plugin_exec_rows);

        let final_body = match body_res.value {
            ResponseBodyAction::Pass => body_bytes,
            ResponseBodyAction::Replace(replaced) => replaced,
        };

        attempts_log.push(AttemptLogRow {
            id: None,
            request_id: job.request_id.clone(),
            attempt,
            started_at: attempt_started_at,
            duration_ms: elapsed_ms(attempt_instant) as i64,
            connection_phase: Some("response_body".into()),
            reused_socket: None,
            upstream_response_received: true,
            upstream_status: Some(status),
            last_upstream_event: None,
            last_upstream_event_age_ms: None,
            retry_reason: None,
            retry_delay_ms: None,
            stop_reason: body_stop_reason,
            error_code: (status >= 400).then(|| {
                final_error_code
                    .clone()
                    .unwrap_or_else(|| format!("http_{status}"))
            }),
        });

        final_status = Some(status);
        final_response_status = Some(if status < 400 {
            "completed".into()
        } else {
            "error".into()
        });
        if status >= 400 && final_error_code.is_none() {
            final_error_code = Some(format!("http_{status}"));
        }

        if let Some(tx) = &sse_tx {
            // Heartbeat SSE stream was already opened: wrap terminal non-SSE payload as SSE frame.
            let frame = if status >= 400 {
                let text = String::from_utf8_lossy(&final_body);
                terminal_sse_error_frame(
                    protocol,
                    &effective_path,
                    final_error_code.as_deref().unwrap_or("upstream_error"),
                    text.trim(),
                )
            } else {
                let text = String::from_utf8_lossy(&final_body);
                SynthesizedSseEvent {
                    event: None,
                    data: text.into_owned(),
                }
                .to_wire_bytes()
            };
            let _ = tx.send(Ok(frame)).await;
        } else {
            pending_response = Some(build_buffered_response(
                status,
                &resp_headers_map,
                final_body,
            ));
        }

        break;
    }

    // Restore buffered request body snapshot for diagnostics enrichment if present.
    if let Some(b) = request_body_snapshot {
        job.body_source = RequestBodySource::Buffered(b);
    }

    // Finalize diagnostics and persist SQLite records BEFORE closing SSE / sending buffered response
    // so callers observing response completion immediately see persisted traces.
    let meta = FinalizeMeta {
        status: final_status,
        response_status: final_response_status,
        attempts: attempt,
        retries: total_retries,
        rate_limit_kind: final_rate_limit_kind,
        error_code: final_error_code,
        error_type: final_error_type,
    };
    finalize_and_persist(
        &mut job,
        protocol,
        &effective_path,
        &effective_query,
        &effective_headers,
        meta,
        &attempts_log,
        &mut plugin_exec_rows,
    )
    .await;

    // Close SSE stream (if open) or deliver buffered HTTP response.
    drop(sse_tx);
    if let Some(resp) = pending_response
        && let Some(tx) = job.response_tx.take()
    {
        let _ = tx.send(resp);
    }
}

// ============================================================================
// SSE Streaming & 64 KiB Pre-Output Probe Window
// ============================================================================

enum SseAttemptOutcome {
    Finished {
        last_event: Option<String>,
        last_event_age_ms: Option<i64>,
        error_code: Option<String>,
        error_type: Option<String>,
    },
    RetryRequested {
        decision: AttemptDecision,
        last_event: Option<String>,
        last_event_age_ms: Option<i64>,
        error_code: Option<String>,
    },
    IdleTimeoutPreCommit {
        last_event: Option<String>,
        last_event_age_ms: Option<i64>,
    },
    Cancelled {
        last_event: Option<String>,
        last_event_age_ms: Option<i64>,
    },
}

#[allow(clippy::too_many_arguments)]
async fn handle_sse_attempt(
    job: &mut ProxyJob,
    decoded_stream: &mut BoxStream<'static, Result<Bytes, std::io::Error>>,
    status: u16,
    resp_headers: &HashMap<String, String>,
    protocol: Protocol,
    effective_path: &str,
    effective_query: &Option<String>,
    attempt: u32,
    bucket_retries: &HashMap<String, u32>,
    total_retries: u32,
    consecutive_connect_retries: u32,
    heartbeat_ms: u64,
    idle_timeout_ms: u64,
    output_committed: &mut bool,
    heartbeat_opened: &mut bool,
    sse_tx: &mut Option<mpsc::Sender<Result<Bytes, std::io::Error>>>,
    plugin_exec_rows: &mut Vec<PluginExecutionRow>,
) -> SseAttemptOutcome {
    let mut parser = SseFrameParser::new();
    let mut probe_frames: Vec<SseFrame> = Vec::new();
    let mut probe_bytes: usize = 0;

    let mut last_event: Option<String> = None;
    let mut last_progress_instant = Instant::now();
    let mut idle_deadline = (idle_timeout_ms > 0)
        .then(|| tokio::time::Instant::now() + Duration::from_millis(idle_timeout_ms));
    let mut next_hb_deadline = (heartbeat_ms > 0)
        .then(|| tokio::time::Instant::now() + Duration::from_millis(heartbeat_ms));

    let mut stream_error_code: Option<String> = None;
    let mut stream_error_type: Option<String> = None;

    loop {
        let idle_fut = async {
            match idle_deadline {
                Some(dl) => tokio::time::sleep_until(dl).await,
                None => std::future::pending::<()>().await,
            }
        };
        let hb_fut = async {
            match next_hb_deadline {
                Some(dl) => tokio::time::sleep_until(dl).await,
                None => std::future::pending::<()>().await,
            }
        };

        tokio::select! {
            biased;
            _ = job.cancel.cancelled() => {
                return SseAttemptOutcome::Cancelled {
                    last_event,
                    last_event_age_ms: Some(elapsed_ms(last_progress_instant) as i64),
                };
            }
            _ = idle_fut => {
                let age_ms = Some(elapsed_ms(last_progress_instant) as i64);
                if !*output_committed && job.retry_allowed {
                    let ctx = make_hook_ctx(
                        job,
                        protocol,
                        effective_path,
                        effective_query,
                        attempt,
                        bucket_retries,
                        total_retries,
                    );
                    let failure = AttemptFailureInput {
                        stage: "idle_timeout".into(),
                        status: Some(status),
                        headers: resp_headers.clone(),
                        body_text: None,
                        sse_event: None,
                        connect_error_code: Some("upstream_idle_timeout".into()),
                        is_pre_connect: false,
                        consecutive_connect_retries,
                        output_committed: false,
                        has_response_output: false,
                    };
                    let decision = job.state.dispatcher.classify_attempt(&ctx, &failure).await;
                    record_plugin_executions(&job.request_id, decision.executions, plugin_exec_rows);
                    if matches!(decision.value, AttemptDecision::Retry { .. }) {
                        return SseAttemptOutcome::RetryRequested {
                            decision: decision.value,
                            last_event,
                            last_event_age_ms: age_ms,
                            error_code: Some("upstream_idle_timeout".into()),
                        };
                    }
                }

                if *output_committed || *heartbeat_opened {
                    if let Some(tx) = sse_tx.as_ref() {
                        let frame = terminal_sse_error_frame(
                            protocol,
                            effective_path,
                            "upstream_idle_timeout",
                            "Upstream SSE stream went idle without progress",
                        );
                        let _ = tx.send(Ok(frame)).await;
                    }
                    return SseAttemptOutcome::Finished {
                        last_event,
                        last_event_age_ms: age_ms,
                        error_code: Some("upstream_idle_timeout".into()),
                        error_type: Some("timeout".into()),
                    };
                }

                return SseAttemptOutcome::IdleTimeoutPreCommit {
                    last_event,
                    last_event_age_ms: age_ms,
                };
            }
            _ = hb_fut => {
                // Local heartbeat between SSE frames — MUST NOT reset `idle_deadline`.
                if !*heartbeat_opened && !*output_committed {
                    ensure_sse_open(
                        &mut job.response_tx,
                        sse_tx,
                        status,
                        resp_headers,
                        &job.cancel,
                    );
                    *heartbeat_opened = true;
                }
                if let Some(tx) = sse_tx.as_ref() {
                    let hb = Bytes::from_static(heartbeat_frame(protocol, effective_path));
                    if tx.send(Ok(hb)).await.is_err() {
                        return SseAttemptOutcome::Cancelled {
                            last_event,
                            last_event_age_ms: Some(elapsed_ms(last_progress_instant) as i64),
                        };
                    }
                }
                if heartbeat_ms > 0 {
                    next_hb_deadline =
                        Some(tokio::time::Instant::now() + Duration::from_millis(heartbeat_ms));
                }
            }
            chunk_opt = decoded_stream.next() => {
                match chunk_opt {
                    Some(Ok(chunk)) => {
                        let frames = parser.push(&chunk);
                        for frame in frames {
                            if frame.is_progress_event() {
                                last_progress_instant = Instant::now();
                                last_event = frame.effective_type().map(str::to_string);
                                if idle_timeout_ms > 0 {
                                    idle_deadline = Some(
                                        tokio::time::Instant::now()
                                            + Duration::from_millis(idle_timeout_ms),
                                    );
                                }
                            }

                            if !*output_committed {
                                if frame.is_error_frame() && !frame.has_committed_output() {
                                    let age_ms = Some(elapsed_ms(last_progress_instant) as i64);
                                    if job.retry_allowed {
                                        let ctx = make_hook_ctx(
                                            job,
                                            protocol,
                                            effective_path,
                                            effective_query,
                                            attempt,
                                            bucket_retries,
                                            total_retries,
                                        );
                                        let failure = AttemptFailureInput {
                                            stage: "sse_probe".into(),
                                            status: Some(status),
                                            headers: resp_headers.clone(),
                                            body_text: Some(frame.data.clone()),
                                            sse_event: Some(frame.clone()),
                                            connect_error_code: None,
                                            is_pre_connect: false,
                                            consecutive_connect_retries,
                                            output_committed: false,
                                            has_response_output: false,
                                        };
                                        let decision = job
                                            .state
                                            .dispatcher
                                            .classify_attempt(&ctx, &failure)
                                            .await;
                                        record_plugin_executions(
                                            &job.request_id,
                                            decision.executions,
                                            plugin_exec_rows,
                                        );
                                        if matches!(decision.value, AttemptDecision::Retry { .. }) {
                                            // Discard buffered probe frames so failed attempt never leaks!
                                            probe_frames.clear();
                                            return SseAttemptOutcome::RetryRequested {
                                                decision: decision.value,
                                                last_event,
                                                last_event_age_ms: age_ms,
                                                error_code: extract_sse_error_code(&frame)
                                                    .or_else(|| Some("sse_error".into())),
                                            };
                                        }
                                    }

                                    // Not retrying -> commit buffered probe frames + this error frame.
                                    *output_committed = true;
                                    ensure_sse_open(
                                        &mut job.response_tx,
                                        sse_tx,
                                        status,
                                        resp_headers,
                                        &job.cancel,
                                    );
                                    for buffered in probe_frames.drain(..) {
                                        if !emit_sse_frame(
                                            job,
                                            protocol,
                                            effective_path,
                                            effective_query,
                                            attempt,
                                            bucket_retries,
                                            total_retries,
                                            &buffered,
                                            *heartbeat_opened,
                                            sse_tx,
                                            plugin_exec_rows,
                                        )
                                        .await
                                        {
                                            return SseAttemptOutcome::Cancelled {
                                                last_event,
                                                last_event_age_ms: age_ms,
                                            };
                                        }
                                    }
                                    stream_error_code = extract_sse_error_code(&frame)
                                        .or_else(|| Some("sse_error".into()));
                                    stream_error_type = extract_sse_error_type(&frame);
                                    if !emit_sse_frame(
                                        job,
                                        protocol,
                                        effective_path,
                                        effective_query,
                                        attempt,
                                        bucket_retries,
                                        total_retries,
                                        &frame,
                                        *heartbeat_opened,
                                        sse_tx,
                                        plugin_exec_rows,
                                    )
                                    .await
                                    {
                                        return SseAttemptOutcome::Cancelled {
                                            last_event,
                                            last_event_age_ms: age_ms,
                                        };
                                    }
                                    continue;
                                }

                                let frame_size = frame.raw.len().max(frame.data.len());
                                probe_bytes = probe_bytes.saturating_add(frame_size);
                                let commits = frame.has_committed_output();
                                probe_frames.push(frame);

                                if commits || probe_bytes >= SSE_PROBE_LIMIT {
                                    *output_committed = true;
                                    ensure_sse_open(
                                        &mut job.response_tx,
                                        sse_tx,
                                        status,
                                        resp_headers,
                                        &job.cancel,
                                    );
                                    if heartbeat_ms > 0 {
                                        next_hb_deadline = Some(
                                            tokio::time::Instant::now()
                                                + Duration::from_millis(heartbeat_ms),
                                        );
                                    }
                                    for buffered in probe_frames.drain(..) {
                                        if !emit_sse_frame(
                                            job,
                                            protocol,
                                            effective_path,
                                            effective_query,
                                            attempt,
                                            bucket_retries,
                                            total_retries,
                                            &buffered,
                                            *heartbeat_opened,
                                            sse_tx,
                                            plugin_exec_rows,
                                        )
                                        .await
                                        {
                                            return SseAttemptOutcome::Cancelled {
                                                last_event,
                                                last_event_age_ms: Some(
                                                    elapsed_ms(last_progress_instant) as i64,
                                                ),
                                            };
                                        }
                                    }
                                }
                            } else {
                                // Already committed: never replay, stream directly through `on_sse_event`.
                                if frame.is_error_frame() {
                                    stream_error_code = extract_sse_error_code(&frame)
                                        .or_else(|| Some("sse_error".into()));
                                    stream_error_type = extract_sse_error_type(&frame);
                                }
                                if !emit_sse_frame(
                                    job,
                                    protocol,
                                    effective_path,
                                    effective_query,
                                    attempt,
                                    bucket_retries,
                                    total_retries,
                                    &frame,
                                    *heartbeat_opened,
                                    sse_tx,
                                    plugin_exec_rows,
                                )
                                .await
                                {
                                    return SseAttemptOutcome::Cancelled {
                                        last_event,
                                        last_event_age_ms: Some(
                                            elapsed_ms(last_progress_instant) as i64,
                                        ),
                                    };
                                }
                                if heartbeat_ms > 0 {
                                    next_hb_deadline = Some(
                                        tokio::time::Instant::now()
                                            + Duration::from_millis(heartbeat_ms),
                                    );
                                }
                            }
                        }
                    }
                    Some(Err(io_err)) => {
                        let age_ms = Some(elapsed_ms(last_progress_instant) as i64);
                        if !*output_committed && job.retry_allowed {
                            let ctx = make_hook_ctx(
                                job,
                                protocol,
                                effective_path,
                                effective_query,
                                attempt,
                                bucket_retries,
                                total_retries,
                            );
                            let failure = AttemptFailureInput {
                                stage: "sse_probe".into(),
                                status: Some(status),
                                headers: resp_headers.clone(),
                                body_text: Some(io_err.to_string()),
                                sse_event: None,
                                connect_error_code: Some("upstream_stream_error".into()),
                                is_pre_connect: false,
                                consecutive_connect_retries,
                                output_committed: false,
                                has_response_output: false,
                            };
                            let decision = job.state.dispatcher.classify_attempt(&ctx, &failure).await;
                            record_plugin_executions(
                                &job.request_id,
                                decision.executions,
                                plugin_exec_rows,
                            );
                            if matches!(decision.value, AttemptDecision::Retry { .. }) {
                                probe_frames.clear();
                                return SseAttemptOutcome::RetryRequested {
                                    decision: decision.value,
                                    last_event,
                                    last_event_age_ms: age_ms,
                                    error_code: Some("upstream_stream_error".into()),
                                };
                            }
                        }

                        if *output_committed || *heartbeat_opened {
                            if let Some(tx) = sse_tx.as_ref() {
                                let frame = terminal_sse_error_frame(
                                    protocol,
                                    effective_path,
                                    "upstream_stream_error",
                                    &format!("Upstream SSE stream read error: {io_err}"),
                                );
                                let _ = tx.send(Ok(frame)).await;
                            }
                            return SseAttemptOutcome::Finished {
                                last_event,
                                last_event_age_ms: age_ms,
                                error_code: Some("upstream_stream_error".into()),
                                error_type: Some("stream_error".into()),
                            };
                        }

                        // Pre-commit read error without retry -> open SSE and emit error frame.
                        ensure_sse_open(
                            &mut job.response_tx,
                            sse_tx,
                            status,
                            resp_headers,
                            &job.cancel,
                        );
                        if let Some(tx) = sse_tx.as_ref() {
                            let frame = terminal_sse_error_frame(
                                protocol,
                                effective_path,
                                "upstream_stream_error",
                                &format!("Upstream SSE stream read error: {io_err}"),
                            );
                            let _ = tx.send(Ok(frame)).await;
                        }
                        return SseAttemptOutcome::Finished {
                            last_event,
                            last_event_age_ms: age_ms,
                            error_code: Some("upstream_stream_error".into()),
                            error_type: Some("stream_error".into()),
                        };
                    }
                    None => {
                        // Upstream EOF: flush trailing parser buffer and any uncommitted probe frames.
                        let trailing = parser.finish();
                        let age_ms = Some(elapsed_ms(last_progress_instant) as i64);

                        if !*output_committed {
                            for frame in trailing {
                                if frame.is_error_frame() && !frame.has_committed_output() && job.retry_allowed {
                                    let ctx = make_hook_ctx(
                                        job,
                                        protocol,
                                        effective_path,
                                        effective_query,
                                        attempt,
                                        bucket_retries,
                                        total_retries,
                                    );
                                    let failure = AttemptFailureInput {
                                        stage: "sse_probe".into(),
                                        status: Some(status),
                                        headers: resp_headers.clone(),
                                        body_text: Some(frame.data.clone()),
                                        sse_event: Some(frame.clone()),
                                        connect_error_code: None,
                                        is_pre_connect: false,
                                        consecutive_connect_retries,
                                        output_committed: false,
                                        has_response_output: false,
                                    };
                                    let decision = job
                                        .state
                                        .dispatcher
                                        .classify_attempt(&ctx, &failure)
                                        .await;
                                    record_plugin_executions(
                                        &job.request_id,
                                        decision.executions,
                                        plugin_exec_rows,
                                    );
                                    if matches!(decision.value, AttemptDecision::Retry { .. }) {
                                        probe_frames.clear();
                                        return SseAttemptOutcome::RetryRequested {
                                            decision: decision.value,
                                            last_event,
                                            last_event_age_ms: age_ms,
                                            error_code: extract_sse_error_code(&frame)
                                                .or_else(|| Some("sse_error".into())),
                                        };
                                    }
                                }
                                probe_frames.push(frame);
                            }

                            ensure_sse_open(
                                &mut job.response_tx,
                                sse_tx,
                                status,
                                resp_headers,
                                &job.cancel,
                            );
                            for buffered in probe_frames.drain(..) {
                                if buffered.is_error_frame() {
                                    stream_error_code = extract_sse_error_code(&buffered)
                                        .or_else(|| Some("sse_error".into()));
                                    stream_error_type = extract_sse_error_type(&buffered);
                                }
                                let _ = emit_sse_frame(
                                    job,
                                    protocol,
                                    effective_path,
                                    effective_query,
                                    attempt,
                                    bucket_retries,
                                    total_retries,
                                    &buffered,
                                    *heartbeat_opened,
                                    sse_tx,
                                    plugin_exec_rows,
                                )
                                .await;
                            }
                        } else {
                            for frame in trailing {
                                if frame.is_error_frame() {
                                    stream_error_code = extract_sse_error_code(&frame)
                                        .or_else(|| Some("sse_error".into()));
                                    stream_error_type = extract_sse_error_type(&frame);
                                }
                                let _ = emit_sse_frame(
                                    job,
                                    protocol,
                                    effective_path,
                                    effective_query,
                                    attempt,
                                    bucket_retries,
                                    total_retries,
                                    &frame,
                                    *heartbeat_opened,
                                    sse_tx,
                                    plugin_exec_rows,
                                )
                                .await;
                            }
                        }

                        return SseAttemptOutcome::Finished {
                            last_event,
                            last_event_age_ms: age_ms,
                            error_code: stream_error_code,
                            error_type: stream_error_type,
                        };
                    }
                }
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn emit_sse_frame(
    job: &mut ProxyJob,
    protocol: Protocol,
    effective_path: &str,
    effective_query: &Option<String>,
    attempt: u32,
    bucket_retries: &HashMap<String, u32>,
    total_retries: u32,
    frame: &SseFrame,
    heartbeat_opened: bool,
    sse_tx: &Option<mpsc::Sender<Result<Bytes, std::io::Error>>>,
    plugin_exec_rows: &mut Vec<PluginExecutionRow>,
) -> bool {
    let Some(tx) = sse_tx.as_ref() else {
        return false;
    };

    let ctx = make_hook_ctx(
        job,
        protocol,
        effective_path,
        effective_query,
        attempt,
        bucket_retries,
        total_retries,
    );
    let hook_res = job
        .state
        .dispatcher
        .on_sse_event(&ctx, frame, heartbeat_opened)
        .await;
    record_plugin_executions(&job.request_id, hook_res.executions, plugin_exec_rows);

    match hook_res.value {
        SseEventAction::Pass => {
            let wire = frame.to_wire_bytes();
            if wire.is_empty() {
                return true;
            }
            tx.send(Ok(wire)).await.is_ok()
        }
        SseEventAction::Replace(chunks) => {
            for chunk in chunks {
                if !chunk.is_empty() && tx.send(Ok(chunk)).await.is_err() {
                    return false;
                }
            }
            true
        }
        SseEventAction::Drop => true,
    }
}

// ============================================================================
// Retry Budget & Backoff Wait (with SSE Heartbeats)
// ============================================================================

struct RetryPlan {
    delay_ms: u64,
    reason: String,
    rate_limit_kind: Option<String>,
    message: Option<String>,
}

fn try_consume_retry_budget(
    decision: AttemptDecision,
    bucket_retries: &mut HashMap<String, u32>,
    total_retries: &mut u32,
    heartbeat_ms: &mut u64,
    idle_timeout_ms: &mut u64,
) -> Option<RetryPlan> {
    let AttemptDecision::Retry {
        bucket,
        delay_ms,
        max_bucket_retries,
        max_total_retries,
        reason,
        rate_limit_kind,
        message,
        heartbeat_interval_ms,
        upstream_idle_timeout_ms,
    } = decision
    else {
        return None;
    };

    let used_in_bucket = bucket_retries.get(&bucket).copied().unwrap_or(0);
    if let Some(max_b) = max_bucket_retries
        && used_in_bucket >= max_b
    {
        return None;
    }
    if let Some(max_t) = max_total_retries
        && *total_retries >= max_t
    {
        return None;
    }

    *bucket_retries.entry(bucket).or_insert(0) += 1;
    *total_retries += 1;
    if let Some(hb) = heartbeat_interval_ms {
        *heartbeat_ms = hb;
    }
    if let Some(idle) = upstream_idle_timeout_ms {
        *idle_timeout_ms = idle;
    }

    Some(RetryPlan {
        delay_ms,
        reason,
        rate_limit_kind,
        message,
    })
}

enum WaitOutcome {
    Ready,
    Cancelled,
}

#[allow(clippy::too_many_arguments)]
async fn wait_before_retry(
    job: &mut ProxyJob,
    plan: &RetryPlan,
    total_retries: u32,
    wants_sse: bool,
    heartbeat_ms: u64,
    protocol: Protocol,
    effective_path: &str,
    heartbeat_opened: &mut bool,
    sse_tx: &mut Option<mpsc::Sender<Result<Bytes, std::io::Error>>>,
) -> WaitOutcome {
    job.state.live.update(
        &job.request_id,
        LivePatch {
            phase: Some("retrying".into()),
            retries: Some(total_retries),
            retry_in_ms: Some(plan.delay_ms),
            reason: Some(plan.reason.clone()),
            rate_limit_kind: plan.rate_limit_kind.clone(),
            message: plan.message.clone(),
            ..Default::default()
        },
    );

    if plan.delay_ms == 0 {
        return if job.cancel.is_cancelled() {
            WaitOutcome::Cancelled
        } else {
            WaitOutcome::Ready
        };
    }

    let sleep_deadline = tokio::time::Instant::now() + Duration::from_millis(plan.delay_ms);
    let mut next_hb = (wants_sse && heartbeat_ms > 0)
        .then(|| tokio::time::Instant::now() + Duration::from_millis(heartbeat_ms));

    loop {
        let hb_fut = async {
            match next_hb {
                Some(dl) => tokio::time::sleep_until(dl).await,
                None => std::future::pending::<()>().await,
            }
        };

        tokio::select! {
            biased;
            _ = job.cancel.cancelled() => return WaitOutcome::Cancelled,
            _ = job.retry_notify.notified() => return WaitOutcome::Ready,
            _ = tokio::time::sleep_until(sleep_deadline) => return WaitOutcome::Ready,
            _ = hb_fut => {
                if !*heartbeat_opened {
                    ensure_sse_open(
                        &mut job.response_tx,
                        sse_tx,
                        StatusCode::OK.as_u16(),
                        &HashMap::new(),
                        &job.cancel,
                    );
                    *heartbeat_opened = true;
                }
                if let Some(tx) = sse_tx.as_ref() {
                    let hb = Bytes::from_static(heartbeat_frame(protocol, effective_path));
                    if tx.send(Ok(hb)).await.is_err() {
                        return WaitOutcome::Cancelled;
                    }
                }
                if heartbeat_ms > 0 {
                    next_hb = Some(tokio::time::Instant::now() + Duration::from_millis(heartbeat_ms));
                }
            }
        }
    }
}

// ============================================================================
// Upstream Send & Buffered Body Read Helpers
// ============================================================================

enum SendOutcome {
    Ok(reqwest::Response),
    Err(reqwest::Error),
    IdleTimeout,
    Cancelled,
}

#[allow(clippy::too_many_arguments)]
async fn send_with_reliability<F>(
    fut: F,
    cancel: &CancellationToken,
    idle_timeout_ms: u64,
    heartbeat_ms: u64,
    heartbeat_opened: bool,
    sse_tx: &Option<mpsc::Sender<Result<Bytes, std::io::Error>>>,
    protocol: Protocol,
    effective_path: &str,
) -> SendOutcome
where
    F: std::future::Future<Output = std::result::Result<reqwest::Response, reqwest::Error>>,
{
    tokio::pin!(fut);

    let idle_deadline = (idle_timeout_ms > 0)
        .then(|| tokio::time::Instant::now() + Duration::from_millis(idle_timeout_ms));
    let mut next_hb = (heartbeat_opened && heartbeat_ms > 0)
        .then(|| tokio::time::Instant::now() + Duration::from_millis(heartbeat_ms));

    loop {
        let idle_fut = async {
            match idle_deadline {
                Some(dl) => tokio::time::sleep_until(dl).await,
                None => std::future::pending::<()>().await,
            }
        };
        let hb_fut = async {
            match next_hb {
                Some(dl) => tokio::time::sleep_until(dl).await,
                None => std::future::pending::<()>().await,
            }
        };

        tokio::select! {
            biased;
            _ = cancel.cancelled() => return SendOutcome::Cancelled,
            _ = idle_fut => return SendOutcome::IdleTimeout,
            _ = hb_fut => {
                if let Some(tx) = sse_tx.as_ref() {
                    let hb = Bytes::from_static(heartbeat_frame(protocol, effective_path));
                    if tx.send(Ok(hb)).await.is_err() {
                        return SendOutcome::Cancelled;
                    }
                }
                if heartbeat_ms > 0 {
                    next_hb = Some(tokio::time::Instant::now() + Duration::from_millis(heartbeat_ms));
                }
            }
            res = &mut fut => {
                return match res {
                    Ok(resp) => SendOutcome::Ok(resp),
                    Err(err) => SendOutcome::Err(err),
                };
            }
        }
    }
}

enum BodyReadOutcome {
    Ok(Bytes),
    IdleTimeout,
    Cancelled,
    IoError(std::io::Error),
}

#[allow(clippy::too_many_arguments)]
async fn read_buffered_response_body(
    stream: &mut BoxStream<'static, Result<Bytes, std::io::Error>>,
    cancel: &CancellationToken,
    idle_timeout_ms: u64,
    heartbeat_ms: u64,
    heartbeat_opened: bool,
    sse_tx: &Option<mpsc::Sender<Result<Bytes, std::io::Error>>>,
    protocol: Protocol,
    effective_path: &str,
    max_bytes: usize,
) -> BodyReadOutcome {
    let mut buf = BytesMut::new();
    let mut idle_deadline = (idle_timeout_ms > 0)
        .then(|| tokio::time::Instant::now() + Duration::from_millis(idle_timeout_ms));
    let mut next_hb = (heartbeat_opened && heartbeat_ms > 0)
        .then(|| tokio::time::Instant::now() + Duration::from_millis(heartbeat_ms));

    loop {
        let idle_fut = async {
            match idle_deadline {
                Some(dl) => tokio::time::sleep_until(dl).await,
                None => std::future::pending::<()>().await,
            }
        };
        let hb_fut = async {
            match next_hb {
                Some(dl) => tokio::time::sleep_until(dl).await,
                None => std::future::pending::<()>().await,
            }
        };

        tokio::select! {
            biased;
            _ = cancel.cancelled() => return BodyReadOutcome::Cancelled,
            _ = idle_fut => return BodyReadOutcome::IdleTimeout,
            _ = hb_fut => {
                if let Some(tx) = sse_tx.as_ref() {
                    let hb = Bytes::from_static(heartbeat_frame(protocol, effective_path));
                    if tx.send(Ok(hb)).await.is_err() {
                        return BodyReadOutcome::Cancelled;
                    }
                }
                if heartbeat_ms > 0 {
                    next_hb = Some(tokio::time::Instant::now() + Duration::from_millis(heartbeat_ms));
                }
            }
            next = stream.next() => {
                match next {
                    Some(Ok(chunk)) => {
                        if idle_timeout_ms > 0 {
                            idle_deadline = Some(
                                tokio::time::Instant::now() + Duration::from_millis(idle_timeout_ms),
                            );
                        }
                        let remaining = max_bytes.saturating_sub(buf.len());
                        if remaining > 0 {
                            let take = remaining.min(chunk.len());
                            buf.extend_from_slice(&chunk[..take]);
                        }
                    }
                    Some(Err(err)) => return BodyReadOutcome::IoError(err),
                    None => return BodyReadOutcome::Ok(buf.freeze()),
                }
            }
        }
    }
}

// ============================================================================
// Transparent Upstream Decompression
// ============================================================================

fn decompress_response_stream(
    resp: reqwest::Response,
    content_encoding: Option<&str>,
) -> (BoxStream<'static, Result<Bytes, std::io::Error>>, bool) {
    let io_stream = resp.bytes_stream().map_err(std::io::Error::other);

    match content_encoding {
        Some("gzip" | "x-gzip") => {
            let reader = StreamReader::new(io_stream);
            let mut decoder = GzipDecoder::new(reader);
            decoder.multiple_members(true);
            (Box::pin(ReaderStream::new(decoder)), true)
        }
        Some("deflate") => {
            let reader = StreamReader::new(io_stream);
            let decoder = DeflateDecoder::new(reader);
            (Box::pin(ReaderStream::new(decoder)), true)
        }
        Some("br") => {
            let reader = StreamReader::new(io_stream);
            let decoder = BrotliDecoder::new(reader);
            (Box::pin(ReaderStream::new(decoder)), true)
        }
        _ => (Box::pin(io_stream), false),
    }
}

// ============================================================================
// Diagnostics & SQLite Persistence
// ============================================================================

#[allow(clippy::too_many_arguments)]
async fn finalize_and_persist(
    job: &mut ProxyJob,
    protocol: Protocol,
    effective_path: &str,
    effective_query: &Option<String>,
    effective_headers: &HashMap<String, String>,
    meta: FinalizeMeta,
    attempts_log: &[AttemptLogRow],
    plugin_exec_rows: &mut Vec<PluginExecutionRow>,
) {
    let duration_ms = elapsed_ms(job.started_instant) as i64;
    let diag_ctx = make_hook_ctx(
        job,
        protocol,
        effective_path,
        effective_query,
        meta.attempts,
        &HashMap::new(),
        meta.retries,
    );
    let diag_input = DiagnosticsInput {
        request_headers: sanitize_headers_for_log(effective_headers),
        request_body: match &job.body_source {
            RequestBodySource::Buffered(b) if !b.is_empty() => Some(b.clone()),
            _ => None,
        },
        status: meta.status,
        response_status: meta.response_status.clone(),
        attempts: meta.attempts,
        retries: meta.retries,
        error_code: meta.error_code.clone(),
        error_type: meta.error_type.clone(),
    };

    let diag_res = job
        .state
        .dispatcher
        .on_enrich_diagnostics(&diag_ctx, &diag_input)
        .await;
    record_plugin_executions(&job.request_id, diag_res.executions, plugin_exec_rows);

    let DiagnosticsEnrichment {
        session_id,
        session_title,
        extra,
    } = diag_res.value;

    let diagnostics_json = if extra.is_empty() {
        None
    } else {
        serde_json::to_string(&Value::Object(extra)).ok()
    };

    let sanitized_headers = sanitize_headers_for_log(effective_headers);
    let replay_payload = json!({
        "method": job.method.as_str(),
        "path": effective_path,
        "query": effective_query,
        "protocol": protocol.as_str(),
        "content_type": sanitized_headers.get("content-type"),
        "body_bytes": job.req_body_len,
        "headers": sanitized_headers,
    });
    let replay_payload_json = serde_json::to_string(&replay_payload).ok();

    let req_row = RequestLogRow {
        id: job.request_id.clone(),
        created_at: job.started_at.clone(),
        site_id: job.site.id.clone(),
        protocol: protocol.as_str().to_string(),
        method: job.method.as_str().to_string(),
        path: effective_path.to_string(),
        status: meta.status,
        response_status: meta.response_status,
        duration_ms,
        attempts: meta.attempts,
        retries: meta.retries,
        rate_limit_kind: meta.rate_limit_kind,
        session_id,
        session_title,
        error_code: meta.error_code,
        error_type: meta.error_type,
        diagnostics_json,
        replay_payload_json,
    };

    if let Err(err) = job.state.db.insert_request_log(&req_row) {
        tracing::warn!(request_id = %job.request_id, error = %err, "failed to insert request_log");
    } else {
        for attempt_row in attempts_log {
            if let Err(err) = job.state.db.insert_attempt_log(attempt_row) {
                tracing::warn!(request_id = %job.request_id, error = %err, "failed to insert attempt_log");
            }
        }
        for exec_row in plugin_exec_rows.iter() {
            if let Err(err) = job.state.db.insert_plugin_execution(exec_row) {
                tracing::warn!(request_id = %job.request_id, error = %err, "failed to insert plugin_execution");
            }
        }
    }

    job.guard.mark_finished(meta.status);
}

// ============================================================================
// Pure Utility Helpers
// ============================================================================

fn elapsed_ms(started: Instant) -> u64 {
    u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX)
}

fn make_hook_ctx(
    job: &ProxyJob,
    protocol: Protocol,
    effective_path: &str,
    effective_query: &Option<String>,
    attempt: u32,
    bucket_retries: &HashMap<String, u32>,
    total_retries: u32,
) -> HookContextInfo {
    HookContextInfo {
        request_id: job.request_id.clone(),
        site: job.site.clone(),
        protocol,
        method: job.method.as_str().to_string(),
        path: effective_path.to_string(),
        query: effective_query.clone(),
        attempt,
        bucket_retries: bucket_retries.clone(),
        total_retries,
        elapsed_ms: elapsed_ms(job.started_instant),
        cancel: job.cancel.clone(),
    }
}

fn record_plugin_executions(
    request_id: &str,
    records: Vec<PluginExecutionRecord>,
    out: &mut Vec<PluginExecutionRow>,
) {
    let now = now_utc_timestamp();
    for rec in records {
        out.push(PluginExecutionRow {
            id: None,
            request_id: request_id.to_string(),
            plugin_id: rec.plugin_id,
            hook: rec.hook,
            duration_ms: i64::try_from(rec.duration_ms).unwrap_or(i64::MAX),
            action: rec.action,
            error: rec.error,
            created_at: now.clone(),
        });
    }
}

fn build_upstream_url(base_url: &str, effective_path: &str, query: Option<&str>) -> String {
    let base = base_url.trim_end_matches('/');
    let trimmed = effective_path.trim_start_matches('/');
    match query.filter(|q| !q.is_empty()) {
        Some(q) => format!("{base}/{trimmed}?{q}"),
        None => format!("{base}/{trimmed}"),
    }
}

fn header_map_to_lowercase_map(headers: &HeaderMap) -> HashMap<String, String> {
    let mut map = HashMap::new();
    for (name, val) in headers {
        if let Ok(s) = val.to_str() {
            let key = name.as_str().to_ascii_lowercase();
            map.entry(key)
                .and_modify(|existing: &mut String| {
                    existing.push_str(", ");
                    existing.push_str(s);
                })
                .or_insert_with(|| s.to_string());
        }
    }
    map
}

fn collect_connection_nominated_headers(connection_val: Option<&str>) -> HashSet<String> {
    let mut set = HashSet::new();
    if let Some(val) = connection_val {
        for token in val.split(',') {
            let trimmed = token.trim().to_ascii_lowercase();
            if !trimmed.is_empty() {
                set.insert(trimmed);
            }
        }
    }
    set
}

fn prepare_upstream_headers(
    headers: &HashMap<String, String>,
    site: &SiteConfig,
    protocol: Protocol,
) -> HashMap<String, String> {
    let conn_nominated =
        collect_connection_nominated_headers(headers.get("connection").map(String::as_str));

    let mut out = HashMap::new();
    for (k, v) in headers {
        let lower = k.to_ascii_lowercase();
        if lower == "host"
            || HOP_BY_HOP_HEADERS.contains(&lower.as_str())
            || conn_nominated.contains(&lower)
        {
            continue;
        }
        out.insert(lower, v.clone());
    }

    if site.auth_mode == AuthMode::UseSiteKey
        && let Some(key) = site
            .api_key
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
    {
        out.remove("authorization");
        out.remove("x-api-key");
        out.remove("x-goog-api-key");

        match protocol {
            Protocol::Anthropic => {
                out.insert("x-api-key".into(), key.to_string());
                out.insert("authorization".into(), format!("Bearer {key}"));
            }
            Protocol::Gemini => {
                out.insert("x-goog-api-key".into(), key.to_string());
                out.insert("authorization".into(), format!("Bearer {key}"));
            }
            Protocol::OpenAi | Protocol::Unknown => {
                out.insert("authorization".into(), format!("Bearer {key}"));
            }
        }
    }

    out
}

fn clean_response_headers(headers: &HeaderMap, was_decompressed: bool) -> HashMap<String, String> {
    let conn_val = headers
        .get(http::header::CONNECTION)
        .and_then(|v| v.to_str().ok());
    let conn_nominated = collect_connection_nominated_headers(conn_val);

    let mut out = HashMap::new();
    for (k, v) in headers {
        let lower = k.as_str().to_ascii_lowercase();
        if HOP_BY_HOP_HEADERS.contains(&lower.as_str()) || conn_nominated.contains(&lower) {
            continue;
        }
        if was_decompressed && (lower == "content-encoding" || lower == "content-length") {
            continue;
        }
        if let Ok(s) = v.to_str() {
            out.insert(lower, s.to_string());
        }
    }
    out
}

fn sanitize_headers_for_log(headers: &HashMap<String, String>) -> HashMap<String, String> {
    headers
        .iter()
        .filter(|(k, _)| !SENSITIVE_LOG_HEADERS.contains(&k.to_ascii_lowercase().as_str()))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect()
}

fn detect_wants_sse(
    headers: &HashMap<String, String>,
    effective_path: &str,
    body: Option<&Bytes>,
    body_is_compressed: bool,
) -> bool {
    if headers
        .get("accept")
        .is_some_and(|v| v.to_ascii_lowercase().contains("text/event-stream"))
    {
        return true;
    }

    if effective_path.contains(":streamGenerateContent") {
        return true;
    }

    if !body_is_compressed
        && let Some(bytes) = body
        && let Ok(val) = serde_json::from_slice::<Value>(bytes)
        && val.get("stream").and_then(Value::as_bool) == Some(true)
    {
        return true;
    }

    false
}

fn ensure_sse_open(
    response_tx: &mut Option<oneshot::Sender<Response>>,
    sse_tx: &mut Option<mpsc::Sender<Result<Bytes, std::io::Error>>>,
    status: u16,
    upstream_headers: &HashMap<String, String>,
    cancel: &CancellationToken,
) {
    if sse_tx.is_some() {
        return;
    }
    let (tx, rx) = mpsc::channel::<Result<Bytes, std::io::Error>>(SSE_CHANNEL_CAPACITY);
    let stream = CancelOnDropStream::new(rx, cancel.clone());
    let st = StatusCode::from_u16(status).unwrap_or(StatusCode::OK);
    let mut builder = Response::builder().status(st);

    for (k, v) in upstream_headers {
        let lower = k.to_ascii_lowercase();
        if matches!(
            lower.as_str(),
            "content-type" | "content-length" | "content-encoding" | "cache-control" | "x-accel-buffering"
        ) || HOP_BY_HOP_HEADERS.contains(&lower.as_str())
        {
            continue;
        }
        if let (Ok(name), Ok(val)) = (
            HeaderName::from_bytes(lower.as_bytes()),
            HeaderValue::from_str(v),
        ) {
            builder = builder.header(name, val);
        }
    }

    builder = builder
        .header("content-type", "text/event-stream; charset=utf-8")
        .header("cache-control", "no-cache")
        .header("x-accel-buffering", "no");

    let resp = builder
        .body(Body::from_stream(stream))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response());

    if let Some(rtx) = response_tx.take() {
        let _ = rtx.send(resp);
    }
    *sse_tx = Some(tx);
}

fn build_buffered_response(
    status: u16,
    headers: &HashMap<String, String>,
    body: Bytes,
) -> Response {
    let st = StatusCode::from_u16(status).unwrap_or(StatusCode::OK);
    let mut builder = Response::builder().status(st);
    for (k, v) in headers {
        let lower = k.to_ascii_lowercase();
        if lower == "content-length" || HOP_BY_HOP_HEADERS.contains(&lower.as_str()) {
            continue;
        }
        if let (Ok(name), Ok(val)) = (
            HeaderName::from_bytes(lower.as_bytes()),
            HeaderValue::from_str(v),
        ) {
            builder = builder.header(name, val);
        }
    }
    builder = builder.header("content-length", body.len().to_string());
    builder
        .body(Body::from(body))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

fn build_short_circuit_response(
    status: u16,
    headers: HashMap<String, String>,
    body: Option<Bytes>,
    sse_events: Option<Vec<SynthesizedSseEvent>>,
) -> Response {
    let st = StatusCode::from_u16(status).unwrap_or(StatusCode::OK);
    let mut builder = Response::builder().status(st);

    if let Some(events) = sse_events {
        let mut has_ct = false;
        for (k, v) in headers {
            let lower = k.to_ascii_lowercase();
            if lower == "content-type" {
                has_ct = true;
            }
            if lower == "content-length" || HOP_BY_HOP_HEADERS.contains(&lower.as_str()) {
                continue;
            }
            if let (Ok(name), Ok(val)) = (
                HeaderName::from_bytes(lower.as_bytes()),
                HeaderValue::from_str(&v),
            ) {
                builder = builder.header(name, val);
            }
        }
        if !has_ct {
            builder = builder.header("content-type", "text/event-stream; charset=utf-8");
        }
        builder = builder
            .header("cache-control", "no-cache")
            .header("x-accel-buffering", "no");

        let chunks: Vec<Result<Bytes, std::io::Error>> = events
            .into_iter()
            .map(|ev| ev.to_wire_bytes())
            .filter(|b| !b.is_empty())
            .map(Ok)
            .collect();
        return builder
            .body(Body::from_stream(stream::iter(chunks)))
            .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response());
    }

    let bytes = body.unwrap_or_default();
    for (k, v) in headers {
        let lower = k.to_ascii_lowercase();
        if lower == "content-length" || HOP_BY_HOP_HEADERS.contains(&lower.as_str()) {
            continue;
        }
        if let (Ok(name), Ok(val)) = (
            HeaderName::from_bytes(lower.as_bytes()),
            HeaderValue::from_str(&v),
        ) {
            builder = builder.header(name, val);
        }
    }
    builder = builder.header("content-length", bytes.len().to_string());
    builder
        .body(Body::from(bytes))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

fn json_error_response(status: StatusCode, code: &str, message: &str) -> Response {
    (
        status,
        axum::Json(json!({
            "error": {
                "code": code,
                "message": message,
            }
        })),
    )
        .into_response()
}

fn terminal_sse_error_frame(
    protocol: Protocol,
    upstream_path: &str,
    code: &str,
    message: &str,
) -> Bytes {
    if protocol == Protocol::OpenAi && is_openai_responses_path(upstream_path) {
        let payload = json!({
            "type": "response.failed",
            "response": {
                "status": "failed",
                "error": {
                    "code": code,
                    "message": message,
                }
            }
        });
        SynthesizedSseEvent {
            event: Some("response.failed".into()),
            data: payload.to_string(),
        }
        .to_wire_bytes()
    } else {
        let mut err_obj = Map::new();
        err_obj.insert("type".into(), json!(code));
        err_obj.insert("code".into(), json!(code));
        err_obj.insert("message".into(), json!(message));
        let payload = json!({
            "type": "error",
            "error": Value::Object(err_obj),
        });
        SynthesizedSseEvent {
            event: Some("error".into()),
            data: payload.to_string(),
        }
        .to_wire_bytes()
    }
}

fn classify_reqwest_error(err: &reqwest::Error) -> String {
    if err.is_timeout() {
        "upstream_connect_timeout".into()
    } else if err.is_connect() {
        "upstream_connect_error".into()
    } else if err.is_body() || err.is_decode() {
        "upstream_body_error".into()
    } else {
        "upstream_request_error".into()
    }
}

fn extract_sse_error_code(frame: &SseFrame) -> Option<String> {
    let json = frame.json.as_ref()?;
    if let Some(code) = json
        .get("error")
        .and_then(|e| e.get("code").or_else(|| e.get("type")))
        .and_then(Value::as_str)
    {
        return Some(code.to_string());
    }
    if let Some(code) = json
        .get("response")
        .and_then(|r| r.get("error"))
        .and_then(|e| e.get("code").or_else(|| e.get("type")))
        .and_then(Value::as_str)
    {
        return Some(code.to_string());
    }
    None
}

fn extract_sse_error_type(frame: &SseFrame) -> Option<String> {
    let json = frame.json.as_ref()?;
    json.get("error")
        .and_then(|e| e.get("type"))
        .and_then(Value::as_str)
        .map(str::to_string)
}
