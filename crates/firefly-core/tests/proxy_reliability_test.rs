use std::collections::HashMap;
use std::io::Write;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use axum::Router;
use axum::body::Body;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::routing::{any, post};
use bytes::Bytes;
use firefly_core::client_source::{HeaderOnlyClientSourceResolver, TERMINAL_HEADER_NAME};
use firefly_core::config::{AppConfig, AuthMode, SiteConfig};
use firefly_core::db::{Database, LogQueryFilter};
use firefly_core::hooks::{
    AttemptDecision, AttemptFailureInput, DiagnosticsEnrichment, DiagnosticsInput, HookContextInfo,
    HookResult, NoopDispatcher, PluginDispatcher, PluginExecutionRecord, RequestHookAction,
    RequestHookInput, ResponseBodyAction, ResponseHeadersAction, SseEventAction,
    SynthesizedSseEvent,
};
use firefly_core::live::{LiveEvent, LiveStateManager};
use firefly_core::proxy::{ProxyState, SiteClientPool, router as proxy_router};
use flate2::Compression;
use flate2::write::{GzEncoder, ZlibEncoder};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::net::TcpListener;
use tokio::sync::mpsc;
use tokio_stream::wrappers::ReceiverStream;

/// Spawns an Axum router on an ephemeral loopback port and returns its base URL.
async fn spawn_server(app: Router) -> (String, SocketAddr) {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind ephemeral port");
    let addr = listener.local_addr().expect("local addr");
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (format!("http://{addr}"), addr)
}

fn raw_test_client() -> reqwest::Client {
    reqwest::Client::builder()
        .no_proxy()
        .no_gzip()
        .no_brotli()
        .no_deflate()
        .build()
        .expect("build test client")
}

fn make_site(id: &str, base_url: &str, auth_mode: AuthMode, api_key: Option<&str>) -> SiteConfig {
    SiteConfig {
        id: id.to_string(),
        name: format!("Site {id}"),
        base_url: base_url.to_string(),
        protocols: vec!["anthropic".into(), "openai".into(), "gemini".into()],
        auth_mode,
        api_key: api_key.map(str::to_string),
        proxy_url: None,
        plugins: Vec::new(),
    }
}

async fn spawn_proxy(
    cfg: AppConfig,
    dispatcher: Arc<dyn PluginDispatcher>,
) -> (String, ProxyState, TempDir) {
    let dir = TempDir::new().expect("tempdir");
    let db = Database::open(&dir.path().join("firefly.db")).expect("open db");
    let live = LiveStateManager::new(None);
    let state = ProxyState {
        config: Arc::new(RwLock::new(cfg)),
        clients: Arc::new(SiteClientPool::new()),
        db,
        live,
        dispatcher,
        proxy_local_addr: None,
        client_resolver: Arc::new(HeaderOnlyClientSourceResolver),
    };
    let (url, _) = spawn_server(proxy_router(state.clone())).await;
    (url, state, dir)
}

fn gzip_compress(input: &[u8]) -> Vec<u8> {
    let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
    encoder.write_all(input).expect("gzip write");
    encoder.finish().expect("gzip finish")
}

fn zlib_deflate_compress(input: &[u8]) -> Vec<u8> {
    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
    encoder.write_all(input).expect("zlib write");
    encoder.finish().expect("zlib finish")
}

fn brotli_compress(input: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    {
        let mut encoder = brotli::CompressorWriter::new(&mut out, 4096, 4, 22);
        encoder.write_all(input).expect("brotli write");
    }
    out
}

// ============================================================================
// 1. Explicit /s/<site-id>/..., default active site, and UseSiteKey vs Passthrough
// ============================================================================

#[tokio::test]
async fn routing_and_auth_modes_work_for_explicit_default_and_health() {
    let echo_app = Router::new().fallback(any(
        |uri: Uri, headers: HeaderMap, body: Bytes| async move {
            let mut hdr_map = serde_json::Map::new();
            for (k, v) in &headers {
                if let Ok(s) = v.to_str() {
                    hdr_map.insert(k.as_str().to_string(), json!(s));
                }
            }
            let payload = json!({
                "path": uri.path(),
                "query": uri.query(),
                "headers": hdr_map,
                "body": String::from_utf8_lossy(&body),
            });
            (StatusCode::OK, axum::Json(payload))
        },
    ));
    let (upstream_a, _) = spawn_server(echo_app.clone()).await;
    let (upstream_b, _) = spawn_server(echo_app).await;

    let mut cfg = AppConfig::default();
    cfg.sites.push(make_site(
        "site-a",
        &upstream_a,
        AuthMode::UseSiteKey,
        Some("sk-site-a-secret"),
    ));
    cfg.sites.push(make_site(
        "site-b",
        &upstream_b,
        AuthMode::Passthrough,
        Some("sk-unused-b"),
    ));
    // Initially no active_site_id with 2 sites -> default route returns 503.
    cfg.active_site_id = None;

    let (proxy_url, state, _dir) = spawn_proxy(cfg, Arc::new(NoopDispatcher)).await;
    let client = raw_test_client();

    // Health probe
    let health_resp = client
        .get(format!("{proxy_url}/__firefly/health"))
        .send()
        .await
        .expect("health request");
    assert_eq!(health_resp.status(), StatusCode::OK);
    let health_json: Value = health_resp.json().await.expect("health json");
    assert_eq!(health_json["ok"], json!(true));
    assert_eq!(health_json["service"], json!("firefly"));

    // Unknown explicit site -> 404
    let missing_resp = client
        .post(format!("{proxy_url}/s/does-not-exist/v1/messages"))
        .body("{}")
        .send()
        .await
        .expect("missing site request");
    assert_eq!(missing_resp.status(), StatusCode::NOT_FOUND);
    let missing_json: Value = missing_resp.json().await.expect("404 json");
    assert_eq!(missing_json["error"]["code"], json!("site_not_found"));

    // No active site with multiple sites -> 503
    let no_active_resp = client
        .post(format!("{proxy_url}/v1/messages"))
        .body("{}")
        .send()
        .await
        .expect("no active site request");
    assert_eq!(no_active_resp.status(), StatusCode::SERVICE_UNAVAILABLE);
    let no_active_json: Value = no_active_resp.json().await.expect("503 json");
    assert_eq!(no_active_json["error"]["code"], json!("no_active_site"));

    // Explicit /s/site-a/v1/messages with UseSiteKey (Anthropic sets x-api-key + authorization)
    let resp_a = client
        .post(format!("{proxy_url}/s/site-a/v1/messages?beta=true"))
        .header("x-api-key", "client-dummy-key")
        .header("authorization", "Bearer client-dummy-bearer")
        .header("content-type", "application/json")
        .body(r#"{"model":"claude-sonnet"}"#)
        .send()
        .await
        .expect("site-a request");
    assert_eq!(resp_a.status(), StatusCode::OK);
    let json_a: Value = resp_a.json().await.expect("site-a json");
    assert_eq!(json_a["path"], json!("/v1/messages"));
    assert_eq!(json_a["query"], json!("beta=true"));
    assert_eq!(json_a["headers"]["x-api-key"], json!("sk-site-a-secret"));
    assert_eq!(
        json_a["headers"]["authorization"],
        json!("Bearer sk-site-a-secret")
    );

    // Explicit /s/site-a/v1beta/models/gemini-2.5-pro:generateContent with UseSiteKey (Gemini)
    let resp_gem = client
        .post(format!(
            "{proxy_url}/s/site-a/v1beta/models/gemini-2.5-pro:generateContent"
        ))
        .header("x-goog-api-key", "client-gem")
        .body("{}")
        .send()
        .await
        .expect("gemini request");
    assert_eq!(resp_gem.status(), StatusCode::OK);
    let json_gem: Value = resp_gem.json().await.expect("gemini json");
    assert_eq!(
        json_gem["headers"]["x-goog-api-key"],
        json!("sk-site-a-secret")
    );
    assert_eq!(
        json_gem["headers"]["authorization"],
        json!("Bearer sk-site-a-secret")
    );
    assert!(json_gem["headers"].get("x-api-key").is_none());

    // Explicit /s/site-b/v1/chat/completions with Passthrough -> client auth preserved
    let resp_b = client
        .post(format!("{proxy_url}/s/site-b/v1/chat/completions"))
        .header("authorization", "Bearer client-passthrough-token")
        .body(r#"{"model":"gpt-4o"}"#)
        .send()
        .await
        .expect("site-b request");
    assert_eq!(resp_b.status(), StatusCode::OK);
    let json_b: Value = resp_b.json().await.expect("site-b json");
    assert_eq!(json_b["path"], json!("/v1/chat/completions"));
    assert_eq!(
        json_b["headers"]["authorization"],
        json!("Bearer client-passthrough-token")
    );

    // Now set active_site_id = site-a and call default route /v1/messages
    {
        let mut cfg_guard = state.config.write().expect("write config");
        cfg_guard.active_site_id = Some("site-a".to_string());
    }
    let resp_default = client
        .post(format!("{proxy_url}/v1/messages"))
        .header("content-type", "application/json")
        .body(r#"{"hello":"world"}"#)
        .send()
        .await
        .expect("default site request");
    assert_eq!(resp_default.status(), StatusCode::OK);
    let json_default: Value = resp_default.json().await.expect("default json");
    assert_eq!(json_default["path"], json!("/v1/messages"));
    assert_eq!(
        json_default["headers"]["x-api-key"],
        json!("sk-site-a-secret")
    );

    // Verify SiteClientPool invalidation does not break subsequent requests
    state.clients.invalidate_all();
    let resp_after_inv = client
        .post(format!("{proxy_url}/v1/messages"))
        .body("{}")
        .send()
        .await
        .expect("request after invalidate_all");
    assert_eq!(resp_after_inv.status(), StatusCode::OK);
}

// ============================================================================
// 2. Transparent gzip upstream decompression for both JSON and streaming SSE
// ============================================================================

#[tokio::test]
async fn transparent_gzip_decompression_strips_encoding_for_json_and_sse() {
    let upstream_app = Router::new()
        .route(
            "/v1/chat/completions",
            post(|| async {
                let raw = br#"{"id":"chatcmpl-1","choices":[{"message":{"content":"hello gzip"}}]}"#;
                let gz = gzip_compress(raw);
                Response::builder()
                    .status(StatusCode::OK)
                    .header("content-type", "application/json")
                    .header("content-encoding", "gzip")
                    .header("content-length", gz.len().to_string())
                    .body(Body::from(gz))
                    .unwrap()
            }),
        )
        .route(
            "/v1/messages",
            post(|| async {
                let sse_payload = concat!(
                    "event: message_start\n",
                    "data: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_gz\",\"content\":[]}}\n\n",
                    "event: content_block_delta\n",
                    "data: {\"type\":\"content_block_delta\",\"delta\":{\"type\":\"text_delta\",\"text\":\"streamed gzip\"}}\n\n",
                    "event: message_stop\n",
                    "data: {\"type\":\"message_stop\"}\n\n"
                );
                let gz = gzip_compress(sse_payload.as_bytes());
                // Split compressed bytes into tiny chunks to verify streaming decompression.
                let (tx, rx) = mpsc::channel::<Result<Bytes, std::io::Error>>(16);
                tokio::spawn(async move {
                    for chunk in gz.chunks(12) {
                        let _ = tx.send(Ok(Bytes::copy_from_slice(chunk))).await;
                        tokio::time::sleep(Duration::from_millis(2)).await;
                    }
                });
                Response::builder()
                    .status(StatusCode::OK)
                    .header("content-type", "text/event-stream")
                    .header("content-encoding", "gzip")
                    .body(Body::from_stream(ReceiverStream::new(rx)))
                    .unwrap()
            }),
        );

    let (upstream_url, _) = spawn_server(upstream_app).await;
    let mut cfg = AppConfig::default();
    cfg.sites.push(make_site(
        "gz-site",
        &upstream_url,
        AuthMode::Passthrough,
        None,
    ));
    cfg.active_site_id = Some("gz-site".into());

    let (proxy_url, _state, _dir) = spawn_proxy(cfg, Arc::new(NoopDispatcher)).await;
    let client = raw_test_client();

    // Non-SSE gzipped JSON
    let json_resp = client
        .post(format!("{proxy_url}/v1/chat/completions"))
        .header("accept-encoding", "gzip")
        .body(r#"{"stream":false}"#)
        .send()
        .await
        .expect("json request");
    assert_eq!(json_resp.status(), StatusCode::OK);
    assert!(
        json_resp.headers().get("content-encoding").is_none(),
        "proxy must strip content-encoding after decompressing JSON"
    );
    let parsed: Value = json_resp.json().await.expect("decompressed JSON");
    assert_eq!(
        parsed["choices"][0]["message"]["content"],
        json!("hello gzip")
    );

    // Streaming SSE gzipped response
    let sse_resp = client
        .post(format!("{proxy_url}/v1/messages"))
        .header("accept-encoding", "gzip")
        .body(r#"{"stream":true}"#)
        .send()
        .await
        .expect("sse request");
    assert_eq!(sse_resp.status(), StatusCode::OK);
    assert!(
        sse_resp.headers().get("content-encoding").is_none(),
        "proxy must strip content-encoding after decompressing SSE"
    );
    let sse_text = sse_resp.text().await.expect("sse body");
    assert!(sse_text.contains("msg_gz"));
    assert!(sse_text.contains("streamed gzip"));
    assert!(sse_text.contains("message_stop"));
}

// ============================================================================
// 3. 64 KiB pre-output SSE probe window: retries pre-output, refuses post-output
// ============================================================================

struct RetryOnSseErrorDispatcher {
    delay_ms: u64,
    heartbeat_ms: u64,
    idle_timeout_ms: u64,
    max_retries: u32,
}

#[async_trait]
impl PluginDispatcher for RetryOnSseErrorDispatcher {
    async fn on_request(
        &self,
        _ctx: &HookContextInfo,
        _input: &RequestHookInput,
    ) -> HookResult<RequestHookAction> {
        HookResult::default()
    }

    async fn classify_attempt(
        &self,
        _ctx: &HookContextInfo,
        input: &AttemptFailureInput,
    ) -> HookResult<AttemptDecision> {
        let should_retry = input.status == Some(429)
            || input.stage == "sse_probe"
            || input.stage == "connect";
        if should_retry {
            let mut res = HookResult::new(AttemptDecision::Retry {
                bucket: "default".into(),
                delay_ms: self.delay_ms,
                max_bucket_retries: Some(self.max_retries),
                max_total_retries: Some(self.max_retries),
                reason: format!("retry_{}", input.stage),
                rate_limit_kind: (input.status == Some(429)).then(|| "rpm".into()),
                message: Some("retrying transient failure".into()),
                heartbeat_interval_ms: Some(self.heartbeat_ms),
                upstream_idle_timeout_ms: Some(self.idle_timeout_ms),
            });
            res.executions.push(PluginExecutionRecord {
                plugin_id: "test-retry".into(),
                hook: "classify_attempt".into(),
                duration_ms: 1,
                action: "retry".into(),
                error: None,
            });
            return res;
        }
        HookResult::default()
    }

    async fn on_response_headers(
        &self,
        _ctx: &HookContextInfo,
        _status: u16,
        _headers: &HashMap<String, String>,
    ) -> HookResult<ResponseHeadersAction> {
        HookResult::default()
    }

    async fn on_sse_event(
        &self,
        _ctx: &HookContextInfo,
        _frame: &firefly_core::sse::SseFrame,
        _heartbeat_opened: bool,
    ) -> HookResult<SseEventAction> {
        HookResult::default()
    }

    async fn on_response_body(
        &self,
        _ctx: &HookContextInfo,
        _status: u16,
        _content_type: &str,
        _body: &Bytes,
        _heartbeat_opened: bool,
    ) -> HookResult<ResponseBodyAction> {
        HookResult::default()
    }

    async fn on_enrich_diagnostics(
        &self,
        _ctx: &HookContextInfo,
        _input: &DiagnosticsInput,
    ) -> HookResult<DiagnosticsEnrichment> {
        HookResult::default()
    }

    fn site_timeouts(&self, _site: &SiteConfig) -> (u64, u64) {
        (self.heartbeat_ms, self.idle_timeout_ms)
    }
}

#[tokio::test]
async fn sse_probe_retries_pre_output_error_and_refuses_post_output_replay() {
    let pre_hits = Arc::new(AtomicUsize::new(0));
    let post_hits = Arc::new(AtomicUsize::new(0));

    let upstream_app = Router::new()
        .route(
            "/v1/messages",
            post({
                let pre_hits = pre_hits.clone();
                let post_hits = post_hits.clone();
                move |headers: HeaderMap| {
                    let pre_hits = pre_hits.clone();
                    let post_hits = post_hits.clone();
                    async move {
                        let mode = headers
                            .get("x-test-mode")
                            .and_then(|v| v.to_str().ok())
                            .unwrap_or("pre");

                        if mode == "pre" {
                            let n = pre_hits.fetch_add(1, Ordering::SeqCst) + 1;
                            let payload = if n == 1 {
                                concat!(
                                    "event: message_start\n",
                                    "data: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_attempt_1\",\"content\":[]}}\n\n",
                                    "event: error\n",
                                    "data: {\"type\":\"error\",\"error\":{\"type\":\"overloaded_error\",\"message\":\"Overloaded\"}}\n\n"
                                )
                            } else {
                                concat!(
                                    "event: message_start\n",
                                    "data: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_attempt_2\",\"content\":[]}}\n\n",
                                    "event: content_block_delta\n",
                                    "data: {\"type\":\"content_block_delta\",\"delta\":{\"type\":\"text_delta\",\"text\":\"Recovered answer\"}}\n\n",
                                    "event: message_stop\n",
                                    "data: {\"type\":\"message_stop\"}\n\n"
                                )
                            };
                            Response::builder()
                                .status(StatusCode::OK)
                                .header("content-type", "text/event-stream")
                                .body(Body::from(payload))
                                .unwrap()
                        } else {
                            let _ = post_hits.fetch_add(1, Ordering::SeqCst) + 1;
                            let payload = concat!(
                                "event: message_start\n",
                                "data: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_committed\",\"content\":[]}}\n\n",
                                "event: content_block_delta\n",
                                "data: {\"type\":\"content_block_delta\",\"delta\":{\"type\":\"text_delta\",\"text\":\"Partial committed text\"}}\n\n",
                                "event: error\n",
                                "data: {\"type\":\"error\",\"error\":{\"type\":\"overloaded_error\",\"message\":\"Mid-stream fail\"}}\n\n"
                            );
                            Response::builder()
                                .status(StatusCode::OK)
                                .header("content-type", "text/event-stream")
                                .body(Body::from(payload))
                                .unwrap()
                        }
                    }
                }
            }),
        );

    let (upstream_url, _) = spawn_server(upstream_app).await;
    let mut cfg = AppConfig::default();
    cfg.sites.push(make_site(
        "sse-site",
        &upstream_url,
        AuthMode::Passthrough,
        None,
    ));
    cfg.active_site_id = Some("sse-site".into());

    let dispatcher = Arc::new(RetryOnSseErrorDispatcher {
        delay_ms: 15,
        heartbeat_ms: 5_000,
        idle_timeout_ms: 5_000,
        max_retries: 3,
    });
    let (proxy_url, state, _dir) = spawn_proxy(cfg, dispatcher).await;
    let client = raw_test_client();

    // Case A: Pre-output error -> cleanly retried, attempt 1 frames NEVER leak!
    let resp_pre = client
        .post(format!("{proxy_url}/v1/messages"))
        .header("x-test-mode", "pre")
        .header("content-type", "application/json")
        .body(r#"{"stream":true}"#)
        .send()
        .await
        .expect("pre-output request");
    assert_eq!(resp_pre.status(), StatusCode::OK);
    let body_pre = resp_pre.text().await.expect("pre-output body");
    assert_eq!(pre_hits.load(Ordering::SeqCst), 2);
    assert!(
        !body_pre.contains("msg_attempt_1"),
        "failed attempt prelude must not leak: {body_pre}"
    );
    assert!(
        !body_pre.contains("overloaded_error"),
        "failed attempt error must not leak: {body_pre}"
    );
    assert!(body_pre.contains("msg_attempt_2"));
    assert!(body_pre.contains("Recovered answer"));

    // Verify SQLite recorded 2 attempts and 1 retry for the recovered request.
    let logs = state
        .db
        .query_logs(&LogQueryFilter {
            retried_only: true,
            ..Default::default()
        })
        .expect("query retried logs");
    assert_eq!(logs.len(), 1);
    assert_eq!(logs[0].attempts, 2);
    assert_eq!(logs[0].retries, 1);
    let trace = state
        .db
        .get_request_trace(&logs[0].id)
        .expect("get trace")
        .expect("trace exists");
    assert_eq!(trace.attempts.len(), 2);

    // Case B: Post-output error -> MUST NOT replay!
    let resp_post = client
        .post(format!("{proxy_url}/v1/messages"))
        .header("x-test-mode", "post")
        .header("content-type", "application/json")
        .body(r#"{"stream":true}"#)
        .send()
        .await
        .expect("post-output request");
    assert_eq!(resp_post.status(), StatusCode::OK);
    let body_post = resp_post.text().await.expect("post-output body");
    assert_eq!(
        post_hits.load(Ordering::SeqCst),
        1,
        "proxy must never replay after committed output delta"
    );
    assert!(body_post.contains("Partial committed text"));
    assert!(body_post.contains("Mid-stream fail"));
}

// ============================================================================
// 4. SSE ping heartbeat emitted during retry wait, then real stream succeeds
// ============================================================================

#[tokio::test]
async fn sse_heartbeat_ping_emitted_during_retry_wait_then_succeeds() {
    let hits = Arc::new(AtomicUsize::new(0));
    let upstream_app = Router::new().route(
        "/v1/messages",
        post({
            let hits = hits.clone();
            move || {
                let hits = hits.clone();
                async move {
                    let n = hits.fetch_add(1, Ordering::SeqCst) + 1;
                    if n == 1 {
                        (
                            StatusCode::TOO_MANY_REQUESTS,
                            axum::Json(json!({"error": {"type": "rate_limit_error", "message": "slow down"}})),
                        )
                            .into_response()
                    } else {
                        let sse = concat!(
                            "event: message_start\n",
                            "data: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_after_hb\",\"content\":[]}}\n\n",
                            "event: content_block_delta\n",
                            "data: {\"type\":\"content_block_delta\",\"delta\":{\"type\":\"text_delta\",\"text\":\"Hello after heartbeat\"}}\n\n",
                            "event: message_stop\n",
                            "data: {\"type\":\"message_stop\"}\n\n"
                        );
                        Response::builder()
                            .status(StatusCode::OK)
                            .header("content-type", "text/event-stream")
                            .body(Body::from(sse))
                            .unwrap()
                    }
                }
            }
        }),
    );

    let (upstream_url, _) = spawn_server(upstream_app).await;
    let mut cfg = AppConfig::default();
    cfg.sites.push(make_site(
        "hb-site",
        &upstream_url,
        AuthMode::Passthrough,
        None,
    ));
    cfg.active_site_id = Some("hb-site".into());

    let dispatcher = Arc::new(RetryOnSseErrorDispatcher {
        delay_ms: 180,
        heartbeat_ms: 50,
        idle_timeout_ms: 5_000,
        max_retries: 2,
    });
    let (proxy_url, _state, _dir) = spawn_proxy(cfg, dispatcher).await;
    let client = raw_test_client();

    let resp = client
        .post(format!("{proxy_url}/v1/messages"))
        .header("content-type", "application/json")
        .body(r#"{"stream":true}"#)
        .send()
        .await
        .expect("heartbeat retry request");
    assert_eq!(resp.status(), StatusCode::OK);
    let ct = resp
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    assert!(
        ct.contains("text/event-stream"),
        "expected SSE content-type, got {ct}"
    );
    let body = resp.text().await.expect("sse text");
    assert_eq!(hits.load(Ordering::SeqCst), 2);
    let ping_frame = "event: ping\ndata: {\"type\":\"ping\"}\n\n";
    let ping_pos = body
        .find(ping_frame)
        .unwrap_or_else(|| panic!("expected heartbeat ping frame in body: {body}"));
    let msg_pos = body
        .find("msg_after_hb")
        .unwrap_or_else(|| panic!("expected real upstream stream after ping: {body}"));
    assert!(
        ping_pos < msg_pos,
        "heartbeat ping must arrive before real upstream events"
    );
    assert!(body.contains("Hello after heartbeat"));
}

// ============================================================================
// 5. Upstream idle timeout fires despite local heartbeat (pre-SSE 504 & post-SSE error)
// ============================================================================

struct TimeoutOnlyDispatcher {
    heartbeat_ms: u64,
    idle_timeout_ms: u64,
}

#[async_trait]
impl PluginDispatcher for TimeoutOnlyDispatcher {
    async fn on_request(
        &self,
        _ctx: &HookContextInfo,
        _input: &RequestHookInput,
    ) -> HookResult<RequestHookAction> {
        HookResult::default()
    }
    async fn classify_attempt(
        &self,
        _ctx: &HookContextInfo,
        _input: &AttemptFailureInput,
    ) -> HookResult<AttemptDecision> {
        HookResult::default()
    }
    async fn on_response_headers(
        &self,
        _ctx: &HookContextInfo,
        _status: u16,
        _headers: &HashMap<String, String>,
    ) -> HookResult<ResponseHeadersAction> {
        HookResult::default()
    }
    async fn on_sse_event(
        &self,
        _ctx: &HookContextInfo,
        _frame: &firefly_core::sse::SseFrame,
        _heartbeat_opened: bool,
    ) -> HookResult<SseEventAction> {
        HookResult::default()
    }
    async fn on_response_body(
        &self,
        _ctx: &HookContextInfo,
        _status: u16,
        _content_type: &str,
        _body: &Bytes,
        _heartbeat_opened: bool,
    ) -> HookResult<ResponseBodyAction> {
        HookResult::default()
    }
    async fn on_enrich_diagnostics(
        &self,
        _ctx: &HookContextInfo,
        _input: &DiagnosticsInput,
    ) -> HookResult<DiagnosticsEnrichment> {
        HookResult::default()
    }
    fn site_timeouts(&self, _site: &SiteConfig) -> (u64, u64) {
        (self.heartbeat_ms, self.idle_timeout_ms)
    }
}

#[tokio::test]
async fn upstream_idle_timeout_fires_even_while_local_heartbeats_run() {
    let upstream_app = Router::new()
        .route(
            "/v1/chat/completions",
            post(|| async {
                // Stall before sending response headers.
                tokio::time::sleep(Duration::from_secs(3)).await;
                (StatusCode::OK, axum::Json(json!({"ok": true})))
            }),
        )
        .route(
            "/v1/messages",
            post(|| async {
                let (tx, rx) = mpsc::channel::<Result<Bytes, std::io::Error>>(16);
                tokio::spawn(async move {
                    let _ = tx
                        .send(Ok(Bytes::from_static(
                            b"event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"content\":[]}}\n\n",
                        )))
                        .await;
                    let _ = tx
                        .send(Ok(Bytes::from_static(
                            b"event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"delta\":{\"type\":\"text_delta\",\"text\":\"start\"}}\n\n",
                        )))
                        .await;
                    // Send upstream ping frames every 30ms — pings must NOT reset the idle timer!
                    for _ in 0..30 {
                        tokio::time::sleep(Duration::from_millis(30)).await;
                        if tx
                            .send(Ok(Bytes::from_static(
                                b"event: ping\ndata: {\"type\":\"ping\"}\n\n",
                            )))
                            .await
                            .is_err()
                        {
                            break;
                        }
                    }
                });
                Response::builder()
                    .status(StatusCode::OK)
                    .header("content-type", "text/event-stream")
                    .body(Body::from_stream(ReceiverStream::new(rx)))
                    .unwrap()
            }),
        );

    let (upstream_url, _) = spawn_server(upstream_app).await;
    let mut cfg = AppConfig::default();
    cfg.sites.push(make_site(
        "timeout-site",
        &upstream_url,
        AuthMode::Passthrough,
        None,
    ));
    cfg.active_site_id = Some("timeout-site".into());

    let dispatcher = Arc::new(TimeoutOnlyDispatcher {
        heartbeat_ms: 40,
        idle_timeout_ms: 150,
    });
    let (proxy_url, _state, _dir) = spawn_proxy(cfg, dispatcher).await;
    let client = raw_test_client();

    // Case A: Pre-SSE non-streaming request -> HTTP 504 Gateway Timeout
    let t0 = Instant::now();
    let resp_504 = client
        .post(format!("{proxy_url}/v1/chat/completions"))
        .header("content-type", "application/json")
        .body(r#"{"stream":false}"#)
        .send()
        .await
        .expect("pre-SSE timeout request");
    let elapsed_504 = t0.elapsed();
    assert_eq!(resp_504.status(), StatusCode::GATEWAY_TIMEOUT);
    assert!(
        elapsed_504 < Duration::from_secs(1),
        "idle timeout should fire promptly around 150ms, took {elapsed_504:?}"
    );
    let body_504: Value = resp_504.json().await.expect("504 json");
    assert_eq!(body_504["error"]["code"], json!("upstream_idle_timeout"));

    // Case B: Post-SSE streaming request -> local heartbeats + upstream pings do NOT reset idle timer
    let t1 = Instant::now();
    let resp_sse = client
        .post(format!("{proxy_url}/v1/messages"))
        .header("content-type", "application/json")
        .body(r#"{"stream":true}"#)
        .send()
        .await
        .expect("post-SSE timeout request");
    assert_eq!(resp_sse.status(), StatusCode::OK);
    let sse_text = resp_sse.text().await.expect("post-SSE text");
    let elapsed_sse = t1.elapsed();
    assert!(
        elapsed_sse < Duration::from_secs(1),
        "post-SSE idle timeout must fire promptly around 150ms despite heartbeats/pings, took {elapsed_sse:?}"
    );
    assert!(sse_text.contains("\"text\":\"start\""));
    assert!(
        sse_text.contains("event: error") && sse_text.contains("upstream_idle_timeout"),
        "expected terminal SSE error frame on idle timeout, got: {sse_text}"
    );
}

// ============================================================================
// 6. Client disconnect mid-retry immediately cancels retry loop
// ============================================================================

#[tokio::test]
async fn client_disconnect_mid_retry_immediately_cancels_retry_loop() {
    let hits = Arc::new(AtomicUsize::new(0));
    let upstream_app = Router::new().route(
        "/v1/messages",
        post({
            let hits = hits.clone();
            move || {
                let hits = hits.clone();
                async move {
                    hits.fetch_add(1, Ordering::SeqCst);
                    (
                        StatusCode::TOO_MANY_REQUESTS,
                        axum::Json(json!({"error": {"message": "rate limited"}})),
                    )
                }
            }
        }),
    );

    let (upstream_url, _) = spawn_server(upstream_app).await;
    let mut cfg = AppConfig::default();
    cfg.sites.push(make_site(
        "cancel-site",
        &upstream_url,
        AuthMode::Passthrough,
        None,
    ));
    cfg.active_site_id = Some("cancel-site".into());

    let dispatcher = Arc::new(RetryOnSseErrorDispatcher {
        delay_ms: 250,
        heartbeat_ms: 10_000,
        idle_timeout_ms: 5_000,
        max_retries: 10,
    });
    let (proxy_url, state, _dir) = spawn_proxy(cfg, dispatcher).await;
    let client = raw_test_client();

    // Start request and drop the client future after 90ms (during the 250ms retry backoff).
    let req_fut = client
        .post(format!("{proxy_url}/v1/messages"))
        .header("content-type", "application/json")
        .body(r#"{"stream":false}"#)
        .send();

    let timed_out = tokio::time::timeout(Duration::from_millis(90), req_fut).await;
    assert!(
        timed_out.is_err(),
        "client request should still be in retry backoff when aborted"
    );

    // Wait well past the 250ms retry delay to prove attempt #2 NEVER runs.
    tokio::time::sleep(Duration::from_millis(450)).await;
    assert_eq!(
        hits.load(Ordering::SeqCst),
        1,
        "client disconnect must cancel retry loop before attempt 2"
    );
    assert!(
        state.live.snapshot().is_empty(),
        "live request entry must be cleaned up after client disconnect"
    );
}

// ============================================================================
// 7. on_request Respond (JSON + SSE) & Rewrite + SQLite trace persistence
// ============================================================================

struct RewriteAndRespondDispatcher;

#[async_trait]
impl PluginDispatcher for RewriteAndRespondDispatcher {
    async fn on_request(
        &self,
        _ctx: &HookContextInfo,
        input: &RequestHookInput,
    ) -> HookResult<RequestHookAction> {
        let mode = input
            .headers
            .get("x-hook-mode")
            .map(String::as_str)
            .unwrap_or("pass");

        match mode {
            "respond_json" => {
                let mut headers = HashMap::new();
                headers.insert("content-type".into(), "application/json".into());
                headers.insert("x-plugin-handled".into(), "json".into());
                let mut res = HookResult::new(RequestHookAction::Respond {
                    status: 201,
                    headers,
                    body: Some(Bytes::from_static(br#"{"cached":true}"#)),
                    sse_events: None,
                });
                res.executions.push(PluginExecutionRecord {
                    plugin_id: "short-circuit".into(),
                    hook: "on_request".into(),
                    duration_ms: 2,
                    action: "respond".into(),
                    error: None,
                });
                res
            }
            "respond_sse" => {
                let mut headers = HashMap::new();
                headers.insert("x-plugin-handled".into(), "sse".into());
                let mut res = HookResult::new(RequestHookAction::Respond {
                    status: 200,
                    headers,
                    body: None,
                    sse_events: Some(vec![
                        SynthesizedSseEvent {
                            event: Some("message_start".into()),
                            data: r#"{"type":"message_start"}"#.into(),
                        },
                        SynthesizedSseEvent {
                            event: Some("content_block_delta".into()),
                            data: r#"{"type":"content_block_delta","delta":{"type":"text_delta","text":"synthetic"}}"#.into(),
                        },
                    ]),
                });
                res.executions.push(PluginExecutionRecord {
                    plugin_id: "short-circuit".into(),
                    hook: "on_request".into(),
                    duration_ms: 3,
                    action: "respond_sse".into(),
                    error: None,
                });
                res
            }
            "rewrite" => {
                let mut headers = HashMap::new();
                headers.insert("x-rewritten".into(), "yes".into());
                let mut res = HookResult::new(RequestHookAction::Rewrite {
                    path: Some("/v1/rewritten".into()),
                    query: Some("rewritten=1".into()),
                    headers: Some(headers),
                    body: Some(Bytes::from_static(br#"{"rewritten":true}"#)),
                });
                res.executions.push(PluginExecutionRecord {
                    plugin_id: "rewriter".into(),
                    hook: "on_request".into(),
                    duration_ms: 4,
                    action: "rewrite".into(),
                    error: None,
                });
                res
            }
            _ => HookResult::default(),
        }
    }

    async fn classify_attempt(
        &self,
        _ctx: &HookContextInfo,
        _input: &AttemptFailureInput,
    ) -> HookResult<AttemptDecision> {
        HookResult::default()
    }

    async fn on_response_headers(
        &self,
        _ctx: &HookContextInfo,
        _status: u16,
        _headers: &HashMap<String, String>,
    ) -> HookResult<ResponseHeadersAction> {
        HookResult::default()
    }

    async fn on_sse_event(
        &self,
        _ctx: &HookContextInfo,
        _frame: &firefly_core::sse::SseFrame,
        _heartbeat_opened: bool,
    ) -> HookResult<SseEventAction> {
        HookResult::default()
    }

    async fn on_response_body(
        &self,
        _ctx: &HookContextInfo,
        _status: u16,
        _content_type: &str,
        _body: &Bytes,
        _heartbeat_opened: bool,
    ) -> HookResult<ResponseBodyAction> {
        HookResult::default()
    }

    async fn on_enrich_diagnostics(
        &self,
        _ctx: &HookContextInfo,
        _input: &DiagnosticsInput,
    ) -> HookResult<DiagnosticsEnrichment> {
        let mut extra = serde_json::Map::new();
        extra.insert("tag".into(), json!("enriched"));
        let mut res = HookResult::new(DiagnosticsEnrichment {
            session_id: Some("sess-42".into()),
            session_title: Some("Debug Firefly".into()),
            extra,
        });
        res.executions.push(PluginExecutionRecord {
            plugin_id: "diag-plugin".into(),
            hook: "on_enrich_diagnostics".into(),
            duration_ms: 1,
            action: "enrich".into(),
            error: None,
        });
        res
    }
}

#[tokio::test]
async fn on_request_respond_and_rewrite_persist_full_sqlite_traces() {
    let upstream_hits = Arc::new(AtomicUsize::new(0));
    let upstream_app = Router::new()
        .fallback(any(
            |State(hits): State<Arc<AtomicUsize>>,
             uri: Uri,
             headers: HeaderMap,
             body: Bytes| async move {
                hits.fetch_add(1, Ordering::SeqCst);
                let rewritten_hdr = headers
                    .get("x-rewritten")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("");
                (
                    StatusCode::OK,
                    axum::Json(json!({
                        "path": uri.path(),
                        "query": uri.query(),
                        "x_rewritten": rewritten_hdr,
                        "body": String::from_utf8_lossy(&body),
                    })),
                )
            },
        ))
        .with_state(upstream_hits.clone());

    let (upstream_url, _) = spawn_server(upstream_app).await;
    let mut cfg = AppConfig::default();
    cfg.sites.push(make_site(
        "hook-site",
        &upstream_url,
        AuthMode::UseSiteKey,
        Some("sk-top-secret-never-store"),
    ));
    cfg.active_site_id = Some("hook-site".into());

    let (proxy_url, state, _dir) =
        spawn_proxy(cfg, Arc::new(RewriteAndRespondDispatcher)).await;
    let client = raw_test_client();

    // A: Respond JSON short-circuit
    let resp_json = client
        .post(format!("{proxy_url}/v1/messages"))
        .header("x-hook-mode", "respond_json")
        .header("x-api-key", "sk-client-secret-never-store")
        .body(r#"{"prompt":"secret prompt"}"#)
        .send()
        .await
        .expect("respond json");
    assert_eq!(resp_json.status(), StatusCode::CREATED);
    assert_eq!(
        resp_json
            .headers()
            .get("x-plugin-handled")
            .and_then(|v| v.to_str().ok()),
        Some("json")
    );
    let body_json: Value = resp_json.json().await.expect("parse respond json");
    assert_eq!(body_json, json!({"cached": true}));
    assert_eq!(upstream_hits.load(Ordering::SeqCst), 0);

    // B: Respond synthesized SSE short-circuit
    let resp_sse = client
        .post(format!("{proxy_url}/v1/messages"))
        .header("x-hook-mode", "respond_sse")
        .body(r#"{"stream":true}"#)
        .send()
        .await
        .expect("respond sse");
    assert_eq!(resp_sse.status(), StatusCode::OK);
    assert!(
        resp_sse
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .contains("text/event-stream")
    );
    let sse_text = resp_sse.text().await.expect("respond sse text");
    assert!(sse_text.contains("event: message_start\ndata: {\"type\":\"message_start\"}\n\n"));
    assert!(sse_text.contains("synthetic"));
    assert_eq!(upstream_hits.load(Ordering::SeqCst), 0);

    // C: Rewrite path, query, header, and body
    let resp_rw = client
        .post(format!("{proxy_url}/v1/messages?orig=1"))
        .header("x-hook-mode", "rewrite")
        .header("content-type", "application/json")
        .body(r#"{"orig":true}"#)
        .send()
        .await
        .expect("rewrite request");
    assert_eq!(resp_rw.status(), StatusCode::OK);
    let rw_json: Value = resp_rw.json().await.expect("rewrite json");
    assert_eq!(rw_json["path"], json!("/v1/rewritten"));
    assert_eq!(rw_json["query"], json!("rewritten=1"));
    assert_eq!(rw_json["x_rewritten"], json!("yes"));
    assert_eq!(rw_json["body"], json!(r#"{"rewritten":true}"#));
    assert_eq!(upstream_hits.load(Ordering::SeqCst), 1);

    // Verify SQLite request_logs, attempt_logs, and plugin_executions persistence
    let logs = state
        .db
        .query_logs(&LogQueryFilter::default())
        .expect("query all logs");
    assert_eq!(logs.len(), 3);

    // Newest log is the rewritten request
    let rw_log = &logs[0];
    assert_eq!(rw_log.path, "/v1/rewritten");
    assert_eq!(rw_log.status, Some(200));
    assert_eq!(rw_log.attempts, 1);
    assert_eq!(rw_log.session_id.as_deref(), Some("sess-42"));
    assert_eq!(rw_log.session_title.as_deref(), Some("Debug Firefly"));
    assert!(
        rw_log
            .diagnostics_json
            .as_deref()
            .unwrap_or("")
            .contains("enriched")
    );

    // Ensure no API keys or raw prompts leaked into SQLite replay_payload_json
    for log in &logs {
        let replay = log.replay_payload_json.as_deref().unwrap_or("");
        assert!(!replay.contains("sk-top-secret-never-store"));
        assert!(!replay.contains("sk-client-secret-never-store"));
        assert!(!replay.contains("secret prompt"));
    }

    let trace = state
        .db
        .get_request_trace(&rw_log.id)
        .expect("get rw trace")
        .expect("rw trace exists");
    assert_eq!(trace.attempts.len(), 1);
    assert_eq!(trace.attempts[0].upstream_status, Some(200));
    assert!(trace.attempts[0].upstream_response_received);
    assert!(
        trace
            .plugin_executions
            .iter()
            .any(|e| e.plugin_id == "rewriter" && e.hook == "on_request")
    );
    assert!(
        trace
            .plugin_executions
            .iter()
            .any(|e| e.plugin_id == "diag-plugin" && e.hook == "on_enrich_diagnostics")
    );
}

// ============================================================================
// 8. Large body streaming passthrough disables retry & pre-connect retry counts
// ============================================================================

#[tokio::test]
async fn large_body_streams_passthrough_without_retry_and_connect_errors_retry() {
    let large_hits = Arc::new(AtomicUsize::new(0));
    let upstream_app = Router::new().route(
        "/v1/messages",
        post({
            let large_hits = large_hits.clone();
            move |body: Bytes| {
                let large_hits = large_hits.clone();
                async move {
                    large_hits.fetch_add(1, Ordering::SeqCst);
                    (
                        StatusCode::TOO_MANY_REQUESTS,
                        axum::Json(json!({ "received_bytes": body.len() })),
                    )
                }
            }
        }),
    );

    let (upstream_url, _) = spawn_server(upstream_app).await;

    let mut cfg = AppConfig {
        max_request_body_bytes: 64,
        ..Default::default()
    };
    cfg.sites.push(make_site(
        "large-site",
        &upstream_url,
        AuthMode::Passthrough,
        None,
    ));
    // Port 0 fails immediately with a pre-connect error across Windows/Linux/macOS.
    cfg.sites.push(make_site(
        "dead-site",
        "http://127.0.0.1:0",
        AuthMode::Passthrough,
        None,
    ));

    let dispatcher = Arc::new(RetryOnSseErrorDispatcher {
        delay_ms: 10,
        heartbeat_ms: 5_000,
        idle_timeout_ms: 5_000,
        max_retries: 2,
    });
    let (proxy_url, state, _dir) = spawn_proxy(cfg, dispatcher).await;
    let client = raw_test_client();

    // Body > 64 bytes -> streams directly to upstream, receives exact 429, MUST NOT retry!
    let large_payload = "x".repeat(256);
    let resp_large = client
        .post(format!("{proxy_url}/s/large-site/v1/messages"))
        .body(large_payload)
        .send()
        .await
        .expect("large body request");
    assert_eq!(resp_large.status(), StatusCode::TOO_MANY_REQUESTS);
    let body_large: Value = resp_large.json().await.expect("large json");
    assert_eq!(body_large["received_bytes"], json!(256));
    assert_eq!(
        large_hits.load(Ordering::SeqCst),
        1,
        "oversized streaming passthrough must disable internal retries"
    );

    // Pre-connect error on dead-site -> retries max_retries (2) times => 3 total attempts, returns 502.
    let resp_dead = client
        .post(format!("{proxy_url}/s/dead-site/v1/messages"))
        .body("{}")
        .send()
        .await
        .expect("dead site request");
    assert_eq!(resp_dead.status(), StatusCode::BAD_GATEWAY);

    let dead_logs = state
        .db
        .query_logs(&LogQueryFilter {
            site_id: Some("dead-site".into()),
            ..Default::default()
        })
        .expect("query dead logs");
    assert_eq!(dead_logs.len(), 1);
    assert_eq!(dead_logs[0].attempts, 3);
    assert_eq!(dead_logs[0].retries, 2);
}

// ============================================================================
// 9. RFC 1950 `deflate` (zlib) and `br` (Brotli) transparent decompression
// ============================================================================

#[tokio::test]
async fn transparent_deflate_zlib_and_brotli_decompression() {
    let upstream_app = Router::new()
        .route(
            "/v1/chat/completions",
            post(|| async {
                let raw = br#"{"id":"chatcmpl-deflate","choices":[{"message":{"content":"hello rfc1950 deflate"}}]}"#;
                let compressed = zlib_deflate_compress(raw);
                Response::builder()
                    .status(StatusCode::OK)
                    .header("content-type", "application/json")
                    .header("content-encoding", "deflate")
                    .header("content-length", compressed.len().to_string())
                    .body(Body::from(compressed))
                    .unwrap()
            }),
        )
        .route(
            "/v1/messages",
            post(|| async {
                let sse_payload = concat!(
                    "event: message_start\n",
                    "data: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_br\",\"content\":[]}}\n\n",
                    "event: content_block_delta\n",
                    "data: {\"type\":\"content_block_delta\",\"delta\":{\"type\":\"text_delta\",\"text\":\"streamed brotli\"}}\n\n",
                    "event: message_stop\n",
                    "data: {\"type\":\"message_stop\"}\n\n"
                );
                let compressed = brotli_compress(sse_payload.as_bytes());
                let (tx, rx) = mpsc::channel::<Result<Bytes, std::io::Error>>(16);
                tokio::spawn(async move {
                    for chunk in compressed.chunks(16) {
                        let _ = tx.send(Ok(Bytes::copy_from_slice(chunk))).await;
                        tokio::time::sleep(Duration::from_millis(2)).await;
                    }
                });
                Response::builder()
                    .status(StatusCode::OK)
                    .header("content-type", "text/event-stream")
                    .header("content-encoding", "br")
                    .body(Body::from_stream(ReceiverStream::new(rx)))
                    .unwrap()
            }),
        );

    let (upstream_url, _) = spawn_server(upstream_app).await;
    let mut cfg = AppConfig::default();
    cfg.sites.push(make_site(
        "codec-site",
        &upstream_url,
        AuthMode::Passthrough,
        None,
    ));
    cfg.active_site_id = Some("codec-site".into());

    let (proxy_url, _state, _dir) = spawn_proxy(cfg, Arc::new(NoopDispatcher)).await;
    let client = raw_test_client();

    // RFC 1950 zlib-wrapped deflate JSON
    let deflate_resp = client
        .post(format!("{proxy_url}/v1/chat/completions"))
        .header("accept-encoding", "deflate")
        .body(r#"{"stream":false}"#)
        .send()
        .await
        .expect("deflate request");
    assert_eq!(deflate_resp.status(), StatusCode::OK);
    assert!(
        deflate_resp.headers().get("content-encoding").is_none(),
        "proxy must strip content-encoding after deflate decompression"
    );
    let deflate_json: Value = deflate_resp.json().await.expect("parse deflate json");
    assert_eq!(
        deflate_json["choices"][0]["message"]["content"],
        json!("hello rfc1950 deflate")
    );

    // Brotli streaming SSE
    let br_resp = client
        .post(format!("{proxy_url}/v1/messages"))
        .header("accept-encoding", "br")
        .body(r#"{"stream":true}"#)
        .send()
        .await
        .expect("brotli request");
    assert_eq!(br_resp.status(), StatusCode::OK);
    assert!(
        br_resp.headers().get("content-encoding").is_none(),
        "proxy must strip content-encoding after brotli decompression"
    );
    let br_text = br_resp.text().await.expect("brotli sse text");
    assert!(br_text.contains("msg_br"));
    assert!(br_text.contains("streamed brotli"));
    assert!(br_text.contains("message_stop"));
}

// ============================================================================
// 10. Persistent heartbeat fires across repeated short retries
// ============================================================================

#[tokio::test]
async fn persistent_heartbeat_fires_across_multiple_short_retries() {
    let hits = Arc::new(AtomicUsize::new(0));
    let upstream_app = Router::new().route(
        "/v1/messages",
        post({
            let hits = hits.clone();
            move || {
                let hits = hits.clone();
                async move {
                    let n = hits.fetch_add(1, Ordering::SeqCst) + 1;
                    if n <= 4 {
                        (
                            StatusCode::TOO_MANY_REQUESTS,
                            axum::Json(json!({"error": {"type": "rate_limit_error", "message": "short retry"}})),
                        )
                            .into_response()
                    } else {
                        let sse = concat!(
                            "event: message_start\n",
                            "data: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_short_retry\",\"content\":[]}}\n\n",
                            "event: content_block_delta\n",
                            "data: {\"type\":\"content_block_delta\",\"delta\":{\"type\":\"text_delta\",\"text\":\"done after 4 retries\"}}\n\n",
                            "event: message_stop\n",
                            "data: {\"type\":\"message_stop\"}\n\n"
                        );
                        Response::builder()
                            .status(StatusCode::OK)
                            .header("content-type", "text/event-stream")
                            .body(Body::from(sse))
                            .unwrap()
                    }
                }
            }
        }),
    );

    let (upstream_url, _) = spawn_server(upstream_app).await;
    let mut cfg = AppConfig::default();
    cfg.sites.push(make_site(
        "short-retry-site",
        &upstream_url,
        AuthMode::Passthrough,
        None,
    ));
    cfg.active_site_id = Some("short-retry-site".into());

    // Each retry sleeps 40ms (< 90ms heartbeat), but 4 retries × 40ms = 160ms > 90ms!
    let dispatcher = Arc::new(RetryOnSseErrorDispatcher {
        delay_ms: 40,
        heartbeat_ms: 90,
        idle_timeout_ms: 5_000,
        max_retries: 5,
    });
    let (proxy_url, _state, _dir) = spawn_proxy(cfg, dispatcher).await;
    let client = raw_test_client();

    let resp = client
        .post(format!("{proxy_url}/v1/messages"))
        .header("content-type", "application/json")
        .body(r#"{"stream":true}"#)
        .send()
        .await
        .expect("short retries request");
    assert_eq!(resp.status(), StatusCode::OK);
    let body = resp.text().await.expect("short retries body");
    assert_eq!(hits.load(Ordering::SeqCst), 5);
    assert!(
        body.contains("event: ping\ndata: {\"type\":\"ping\"}\n\n"),
        "persistent heartbeat deadline must fire across 4x40ms retries with 90ms interval: {body}"
    );
    assert!(body.contains("done after 4 retries"));
}

// ============================================================================
// 11. Oversized non-SSE 200 response (> 2 MiB) streams intact without truncation
// ============================================================================

#[tokio::test]
async fn oversized_non_sse_200_response_streams_intact_without_truncation() {
    let payload_size = 2 * 1024 * 1024 + 256 * 1024; // 2.25 MiB (> 2 MiB buffer limit)
    let expected: Vec<u8> = (0..payload_size).map(|i| (i % 251) as u8).collect();
    let expected_chunked = Arc::new(expected.clone());
    let expected_sized = Arc::new(expected.clone());

    let upstream_app = Router::new()
        .route(
            "/v1/large-chunked",
            post({
                let data = expected_chunked.clone();
                move || {
                    let data = data.clone();
                    async move {
                        let (tx, rx) = mpsc::channel::<Result<Bytes, std::io::Error>>(16);
                        tokio::spawn(async move {
                            for chunk in data.chunks(64 * 1024) {
                                if tx.send(Ok(Bytes::copy_from_slice(chunk))).await.is_err() {
                                    break;
                                }
                            }
                        });
                        Response::builder()
                            .status(StatusCode::OK)
                            .header("content-type", "application/octet-stream")
                            .body(Body::from_stream(ReceiverStream::new(rx)))
                            .unwrap()
                    }
                }
            }),
        )
        .route(
            "/v1/large-sized",
            post({
                let data = expected_sized.clone();
                move || {
                    let data = data.clone();
                    async move {
                        Response::builder()
                            .status(StatusCode::OK)
                            .header("content-type", "application/octet-stream")
                            .header("content-length", data.len().to_string())
                            .body(Body::from(Bytes::from((*data).clone())))
                            .unwrap()
                    }
                }
            }),
        );

    let (upstream_url, _) = spawn_server(upstream_app).await;
    let mut cfg = AppConfig::default();
    cfg.sites.push(make_site(
        "oversized-resp-site",
        &upstream_url,
        AuthMode::Passthrough,
        None,
    ));
    cfg.active_site_id = Some("oversized-resp-site".into());

    let (proxy_url, _state, _dir) = spawn_proxy(cfg, Arc::new(NoopDispatcher)).await;
    let client = raw_test_client();

    // Chunked response exceeding 2 MiB while reading -> downgrades seamlessly to streaming passthrough
    let resp_chunked = client
        .post(format!("{proxy_url}/v1/large-chunked"))
        .body("{}")
        .send()
        .await
        .expect("large chunked request");
    assert_eq!(resp_chunked.status(), StatusCode::OK);
    let got_chunked = resp_chunked.bytes().await.expect("read large chunked body");
    assert_eq!(got_chunked.len(), expected.len());
    assert_eq!(got_chunked.as_ref(), expected.as_slice());

    // Declared Content-Length > 2 MiB -> immediately streams passthrough intact
    let resp_sized = client
        .post(format!("{proxy_url}/v1/large-sized"))
        .body("{}")
        .send()
        .await
        .expect("large sized request");
    assert_eq!(resp_sized.status(), StatusCode::OK);
    let got_sized = resp_sized.bytes().await.expect("read large sized body");
    assert_eq!(got_sized.len(), expected.len());
    assert_eq!(got_sized.as_ref(), expected.as_slice());
}

// ============================================================================
// 12. Query-string secret redaction in SQLite replay_payload_json
// ============================================================================

#[tokio::test]
async fn query_string_secrets_and_api_key_header_are_redacted_in_sqlite_logs() {
    let upstream_app = Router::new().fallback(any(|uri: Uri| async move {
        (
            StatusCode::OK,
            axum::Json(json!({ "received_query": uri.query() })),
        )
    }));

    let (upstream_url, _) = spawn_server(upstream_app).await;
    let mut cfg = AppConfig::default();
    cfg.sites.push(make_site(
        "redact-site",
        &upstream_url,
        AuthMode::Passthrough,
        None,
    ));
    cfg.active_site_id = Some("redact-site".into());

    let (proxy_url, state, _dir) = spawn_proxy(cfg, Arc::new(NoopDispatcher)).await;
    let client = raw_test_client();

    let resp = client
        .post(format!(
            "{proxy_url}/v1beta/models/gemini-2.5-pro:generateContent?alt=sse&key=secret123&API_KEY=topsecret&access_token=tok999&safe=ok"
        ))
        .header("api-key", "azure-secret-header-value")
        .body("{}")
        .send()
        .await
        .expect("redact request");
    assert_eq!(resp.status(), StatusCode::OK);
    let body: Value = resp.json().await.expect("redact json");
    // Upstream still receives the real query parameter!
    assert_eq!(
        body["received_query"],
        json!("alt=sse&key=secret123&API_KEY=topsecret&access_token=tok999&safe=ok")
    );

    let logs = state
        .db
        .query_logs(&LogQueryFilter {
            site_id: Some("redact-site".into()),
            ..Default::default()
        })
        .expect("query redact logs");
    assert_eq!(logs.len(), 1);
    let replay_raw = logs[0]
        .replay_payload_json
        .as_deref()
        .expect("replay_payload_json present");
    assert!(!replay_raw.contains("secret123"));
    assert!(!replay_raw.contains("topsecret"));
    assert!(!replay_raw.contains("tok999"));
    assert!(!replay_raw.contains("azure-secret-header-value"));

    let replay: Value = serde_json::from_str(replay_raw).expect("parse replay json");
    assert_eq!(
        replay["query"],
        json!("alt=sse&key=[REDACTED]&API_KEY=[REDACTED]&access_token=[REDACTED]&safe=ok")
    );
    assert!(replay["headers"].get("api-key").is_none());
}

// ============================================================================
// 13. on_response_body returning ResponseBodyAction::SseEvents after heartbeat_opened
// ============================================================================

struct HeartbeatBodyToSseDispatcher;

#[async_trait]
impl PluginDispatcher for HeartbeatBodyToSseDispatcher {
    async fn on_request(
        &self,
        _ctx: &HookContextInfo,
        _input: &RequestHookInput,
    ) -> HookResult<RequestHookAction> {
        HookResult::default()
    }

    async fn classify_attempt(
        &self,
        _ctx: &HookContextInfo,
        input: &AttemptFailureInput,
    ) -> HookResult<AttemptDecision> {
        if input.status == Some(429) {
            return HookResult::new(AttemptDecision::Retry {
                bucket: "rate".into(),
                delay_ms: 120,
                max_bucket_retries: Some(1),
                max_total_retries: Some(1),
                reason: "rate_limited".into(),
                rate_limit_kind: Some("rpm".into()),
                message: None,
                heartbeat_interval_ms: Some(40),
                upstream_idle_timeout_ms: Some(5_000),
            });
        }
        HookResult::default()
    }

    async fn on_response_headers(
        &self,
        _ctx: &HookContextInfo,
        _status: u16,
        _headers: &HashMap<String, String>,
    ) -> HookResult<ResponseHeadersAction> {
        HookResult::default()
    }

    async fn on_sse_event(
        &self,
        _ctx: &HookContextInfo,
        _frame: &firefly_core::sse::SseFrame,
        _heartbeat_opened: bool,
    ) -> HookResult<SseEventAction> {
        HookResult::default()
    }

    async fn on_response_body(
        &self,
        _ctx: &HookContextInfo,
        status: u16,
        _content_type: &str,
        body: &Bytes,
        heartbeat_opened: bool,
    ) -> HookResult<ResponseBodyAction> {
        if heartbeat_opened && status == 200 {
            let parsed: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
            let text = parsed["text"].as_str().unwrap_or("fallback");
            return HookResult::new(ResponseBodyAction::SseEvents(vec![
                SynthesizedSseEvent {
                    event: Some("content_block_delta".into()),
                    data: json!({"type": "content_block_delta", "delta": {"type": "text_delta", "text": text}}).to_string(),
                },
                SynthesizedSseEvent {
                    event: Some("message_stop".into()),
                    data: json!({"type": "message_stop"}).to_string(),
                },
            ]));
        }
        HookResult::default()
    }

    async fn on_enrich_diagnostics(
        &self,
        _ctx: &HookContextInfo,
        _input: &DiagnosticsInput,
    ) -> HookResult<DiagnosticsEnrichment> {
        HookResult::default()
    }

    fn site_timeouts(&self, _site: &SiteConfig) -> (u64, u64) {
        (40, 5_000)
    }
}

#[tokio::test]
async fn on_response_body_sse_events_after_heartbeat_opened_emits_clean_sse() {
    let hits = Arc::new(AtomicUsize::new(0));
    let upstream_app = Router::new().route(
        "/v1/messages",
        post({
            let hits = hits.clone();
            move || {
                let hits = hits.clone();
                async move {
                    let n = hits.fetch_add(1, Ordering::SeqCst) + 1;
                    if n == 1 {
                        (
                            StatusCode::TOO_MANY_REQUESTS,
                            axum::Json(json!({"error": {"message": "retry me"}})),
                        )
                            .into_response()
                    } else {
                        // Upstream returns non-SSE JSON after heartbeat SSE was already opened!
                        (StatusCode::OK, axum::Json(json!({"text": "clean converted sse"})))
                            .into_response()
                    }
                }
            }
        }),
    );

    let (upstream_url, _) = spawn_server(upstream_app).await;
    let mut cfg = AppConfig::default();
    cfg.sites.push(make_site(
        "hb-body-site",
        &upstream_url,
        AuthMode::Passthrough,
        None,
    ));
    cfg.active_site_id = Some("hb-body-site".into());

    let (proxy_url, state, _dir) =
        spawn_proxy(cfg, Arc::new(HeartbeatBodyToSseDispatcher)).await;
    let client = raw_test_client();

    let resp = client
        .post(format!("{proxy_url}/v1/messages"))
        .header("content-type", "application/json")
        .body(r#"{"stream":true}"#)
        .send()
        .await
        .expect("heartbeat body sse request");
    assert_eq!(resp.status(), StatusCode::OK);
    let body = resp.text().await.expect("heartbeat body sse text");
    assert_eq!(hits.load(Ordering::SeqCst), 2);
    assert!(
        body.contains("event: ping\ndata: {\"type\":\"ping\"}\n\n"),
        "expected heartbeat ping before converted events: {body}"
    );
    assert!(
        body.contains("event: content_block_delta\ndata: "),
        "expected clean event: content_block_delta frame without double wrapping: {body}"
    );
    assert!(body.contains("clean converted sse"));
    assert!(body.contains("event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n"));
    assert!(
        !body.contains("data: event:"),
        "must not double-wrap SSE wire frames: {body}"
    );

    let logs = state
        .db
        .query_logs(&LogQueryFilter {
            site_id: Some("hb-body-site".into()),
            ..Default::default()
        })
        .expect("query logs");
    assert_eq!(logs.len(), 1);
    assert_eq!(logs[0].status, Some(200));
}

// ============================================================================
// 14. SSE probe retry budget exhaustion forwards real upstream error frame
// ============================================================================

#[tokio::test]
async fn sse_probe_retry_budget_exhaustion_forwards_real_upstream_error_frame() {
    let hits = Arc::new(AtomicUsize::new(0));
    let upstream_app = Router::new().route(
        "/v1/messages",
        post({
            let hits = hits.clone();
            move || {
                let hits = hits.clone();
                async move {
                    let n = hits.fetch_add(1, Ordering::SeqCst) + 1;
                    let payload = format!(
                        "event: message_start\ndata: {{\"type\":\"message_start\",\"message\":{{\"id\":\"msg_try_{n}\",\"content\":[]}}}}\n\nevent: error\ndata: {{\"type\":\"error\",\"error\":{{\"type\":\"overloaded_error\",\"message\":\"Real upstream error attempt {n}\"}}}}\n\n"
                    );
                    Response::builder()
                        .status(StatusCode::OK)
                        .header("content-type", "text/event-stream")
                        .body(Body::from(payload))
                        .unwrap()
                }
            }
        }),
    );

    let (upstream_url, _) = spawn_server(upstream_app).await;
    let mut cfg = AppConfig::default();
    cfg.sites.push(make_site(
        "probe-exhaust-site",
        &upstream_url,
        AuthMode::Passthrough,
        None,
    ));
    cfg.active_site_id = Some("probe-exhaust-site".into());

    let dispatcher = Arc::new(RetryOnSseErrorDispatcher {
        delay_ms: 10,
        heartbeat_ms: 5_000,
        idle_timeout_ms: 5_000,
        max_retries: 1,
    });
    let (proxy_url, state, _dir) = spawn_proxy(cfg, dispatcher).await;
    let client = raw_test_client();

    let resp = client
        .post(format!("{proxy_url}/v1/messages"))
        .header("content-type", "application/json")
        .body(r#"{"stream":true}"#)
        .send()
        .await
        .expect("probe exhaustion request");
    // Real upstream SSE stream is opened with HTTP 200 and forwards the actual error frame from attempt 2
    assert_eq!(resp.status(), StatusCode::OK);
    let body = resp.text().await.expect("probe exhaustion body");
    assert_eq!(hits.load(Ordering::SeqCst), 2);
    assert!(
        !body.contains("msg_try_1"),
        "discarded attempt 1 prelude must not leak: {body}"
    );
    assert!(
        body.contains("Real upstream error attempt 2"),
        "real upstream SSE error frame must be forwarded on budget exhaustion: {body}"
    );
    assert!(
        !body.contains("retry budget exhausted"),
        "must forward real upstream error instead of generic proxy message: {body}"
    );

    let logs = state
        .db
        .query_logs(&LogQueryFilter {
            site_id: Some("probe-exhaust-site".into()),
            ..Default::default()
        })
        .expect("query probe exhaustion logs");
    assert_eq!(logs.len(), 1);
    assert_eq!(logs[0].attempts, 2);
    assert_eq!(logs[0].retries, 1);
    assert_eq!(logs[0].status, Some(200));
    assert_eq!(logs[0].error_code.as_deref(), Some("overloaded_error"));
}

// ============================================================================
// 15. Explicit X-Firefly-Terminal attribution & upstream header stripping
// ============================================================================

#[tokio::test]
async fn proxy_records_explicit_terminal_header_and_strips_it_before_upstream() {
    let seen_headers: Arc<tokio::sync::Mutex<Vec<Vec<String>>>> =
        Arc::new(tokio::sync::Mutex::new(Vec::new()));
    let upstream_app = Router::new().route(
        "/v1/messages",
        post({
            let seen_headers = seen_headers.clone();
            move |headers: HeaderMap| {
                let seen_headers = seen_headers.clone();
                async move {
                    let names: Vec<String> = headers
                        .keys()
                        .map(|k| k.as_str().to_ascii_lowercase())
                        .collect();
                    seen_headers.lock().await.push(names);
                    (StatusCode::OK, axum::Json(json!({ "ok": true })))
                }
            }
        }),
    );

    let (upstream_url, _) = spawn_server(upstream_app).await;
    let mut cfg = AppConfig::default();
    cfg.sites.push(make_site(
        "term-site",
        &upstream_url,
        AuthMode::Passthrough,
        None,
    ));
    cfg.active_site_id = Some("term-site".into());

    let (proxy_url, state, _dir) = spawn_proxy(cfg, Arc::new(NoopDispatcher)).await;
    let mut live_rx = state.live.subscribe();
    let client = raw_test_client();

    let terminal_hdr_1 = reqwest::header::HeaderValue::from_bytes("◐ WSL2 Deploy Task".as_bytes())
        .expect("utf-8 header bytes");
    let terminal_hdr_2 = reqwest::header::HeaderValue::from_bytes("◑ WSL2 Deploy Task".as_bytes())
        .expect("utf-8 header bytes");

    let resp1 = client
        .post(format!("{proxy_url}/v1/messages"))
        .header("content-type", "application/json")
        .header("X-Firefly-Terminal", terminal_hdr_1)
        .header("x-firefly-terminal", "duplicate-value-must-also-strip")
        .body(r#"{"stream":false}"#)
        .send()
        .await
        .expect("first terminal-attributed request");
    assert_eq!(resp1.status(), StatusCode::OK);
    let body1: Value = resp1.json().await.expect("first response json");
    assert_eq!(body1, json!({ "ok": true }));

    let resp2 = client
        .post(format!("{proxy_url}/v1/messages"))
        .header("content-type", "application/json")
        .header("X-Firefly-Terminal", terminal_hdr_2)
        .body(r#"{"stream":false}"#)
        .send()
        .await
        .expect("second terminal-attributed request");
    assert_eq!(resp2.status(), StatusCode::OK);
    let body2: Value = resp2.json().await.expect("second response json");
    assert_eq!(body2, json!({ "ok": true }));

    // Upstream mock must never receive x-firefly-terminal in any casing.
    let captured = seen_headers.lock().await;
    assert_eq!(captured.len(), 2);
    for hdr_names in captured.iter() {
        assert!(
            !hdr_names
                .iter()
                .any(|name| name.eq_ignore_ascii_case(TERMINAL_HEADER_NAME)),
            "upstream must not receive {TERMINAL_HEADER_NAME}: {hdr_names:?}"
        );
    }
    drop(captured);

    // Verify live broadcast updates attached client source and preserved task_started_at across both requests.
    let mut attached_task_starts: HashMap<String, String> = HashMap::new();
    while let Ok(ev) = live_rx.try_recv() {
        if let LiveEvent::Updated { request } = ev
            && request.terminal_key.as_deref() == Some("header:WSL2 Deploy Task")
        {
            assert_eq!(request.client_title.as_deref(), Some("WSL2 Deploy Task"));
            assert!(request.client_title_is_explicit);
            assert_eq!(request.client_app.as_deref(), Some("Custom Header"));
            if let Some(task_started_at) = request.task_started_at {
                attached_task_starts.insert(request.request_id, task_started_at);
            }
        }
    }
    assert_eq!(
        attached_task_starts.len(),
        2,
        "expected both requests to emit live terminal attribution updates"
    );
    let unique_starts: std::collections::HashSet<&String> = attached_task_starts.values().collect();
    assert_eq!(
        unique_starts.len(),
        1,
        "consecutive requests from the same terminal header must share task_started_at: {attached_task_starts:?}"
    );

    // Verify SQLite persistence and replay_payload_json stripping.
    let logs = state
        .db
        .query_logs(&LogQueryFilter {
            site_id: Some("term-site".into()),
            ..Default::default()
        })
        .expect("query terminal logs");
    assert_eq!(logs.len(), 2);
    for row in &logs {
        assert_eq!(row.terminal_key.as_deref(), Some("header:WSL2 Deploy Task"));
        assert_eq!(row.client_title.as_deref(), Some("WSL2 Deploy Task"));
        assert!(row.client_title_is_explicit);
        assert_eq!(row.client_app.as_deref(), Some("Custom Header"));
        assert_eq!(row.client_cwd, None);
        assert_eq!(row.client_pid, None);

        let replay_raw = row
            .replay_payload_json
            .as_deref()
            .expect("replay_payload_json present");
        assert!(
            !replay_raw.to_ascii_lowercase().contains(TERMINAL_HEADER_NAME),
            "replay_payload_json must not contain {TERMINAL_HEADER_NAME}: {replay_raw}"
        );
    }
}


