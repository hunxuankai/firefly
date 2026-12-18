use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, RwLock};

use axum::Router;
use axum::extract::State;
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use firefly_core::client_source::HeaderOnlyClientSourceResolver;
use firefly_core::config::{AppConfig, AuthMode, SiteConfig, SitePluginBinding};
use firefly_core::db::{Database, LogQueryFilter};
use firefly_core::live::{LiveEvent, LiveStateManager};
use firefly_core::proxy::{ProxyState, SiteClientPool, router as proxy_router};
use firefly_plugins::PluginManager;
use firefly_plugins::bridge::BridgeDeps;
use firefly_plugins::manifest::PluginSource;
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::net::TcpListener;

struct ProxyHarness {
    _tmp: TempDir,
    proxy_base_url: String,
    db: Database,
    live: LiveStateManager,
    manager: PluginManager,
    client: reqwest::Client,
}

async fn spawn_axum(router: Router) -> String {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind ephemeral localhost port");
    let addr = listener.local_addr().expect("local addr");
    tokio::spawn(async move {
        axum::serve(listener, router).await.expect("serve axum");
    });
    format!("http://{addr}")
}

async fn start_proxy_with_auto_retry(
    upstream_base_url: String,
    auto_retry_config: Value,
) -> ProxyHarness {
    let tmp = TempDir::new().expect("create temp dir");
    let db = Database::open(&tmp.path().join("firefly.db")).expect("open sqlite db");
    let live = LiveStateManager::new(None);
    let clients = Arc::new(SiteClientPool::new());

    let site = SiteConfig {
        id: "relay-1".to_string(),
        name: "Test Relay".to_string(),
        base_url: upstream_base_url,
        protocols: vec!["anthropic".into(), "openai".into(), "gemini".into()],
        auth_mode: AuthMode::UseSiteKey,
        api_key: Some("sk-test-relay-key".to_string()),
        proxy_url: None,
        plugins: vec![SitePluginBinding {
            plugin_id: "auto-retry".to_string(),
            enabled: true,
            config: auto_retry_config,
        }],
    };

    let app_cfg = AppConfig {
        active_site_id: Some("relay-1".to_string()),
        sites: vec![site],
        ..AppConfig::default()
    };
    let config = Arc::new(RwLock::new(app_cfg));

    let deps = BridgeDeps::new(db.clone(), live.clone(), clients.clone(), None);
    let plugins_dir = tmp.path().join("plugins");
    std::fs::create_dir_all(&plugins_dir).expect("create empty plugins dir");

    let manager = PluginManager::new(plugins_dir, config.clone(), deps)
        .await
        .expect("init PluginManager with embedded built-ins");

    let proxy_state = ProxyState {
        config,
        clients,
        db: db.clone(),
        live: live.clone(),
        dispatcher: Arc::new(manager.clone()),
        proxy_local_addr: None,
        client_resolver: Arc::new(HeaderOnlyClientSourceResolver),
    };
    let proxy_base_url = spawn_axum(proxy_router(proxy_state)).await;

    let client = reqwest::Client::builder()
        .no_proxy()
        .build()
        .expect("build test client");

    ProxyHarness {
        _tmp: tmp,
        proxy_base_url,
        db,
        live,
        manager,
        client,
    }
}

#[tokio::test]
async fn retries_429_concurrency_limit_and_reports_live_state_and_sqlite_trace() {
    let hits = Arc::new(AtomicUsize::new(0));
    let hits_upstream = hits.clone();

    let upstream = Router::new()
        .route(
            "/v1/messages",
            post(move |State(counter): State<Arc<AtomicUsize>>| async move {
                let n = counter.fetch_add(1, Ordering::SeqCst) + 1;
                if n <= 2 {
                    let mut headers = HeaderMap::new();
                    headers.insert("content-type", HeaderValue::from_static("application/json"));
                    headers.insert("retry-after", HeaderValue::from_static("0"));
                    return (
                        StatusCode::TOO_MANY_REQUESTS,
                        headers,
                        r#"{"error":{"code":"session_concurrency_limit","message":"Channel concurrent session limit reached"}}"#,
                    )
                        .into_response();
                }
                let mut headers = HeaderMap::new();
                headers.insert("content-type", HeaderValue::from_static("application/json"));
                (
                    StatusCode::OK,
                    headers,
                    r#"{"id":"msg_ok","type":"message","content":[{"type":"text","text":"recovered"}]}"#,
                )
                    .into_response()
            }),
        )
        .with_state(hits_upstream);

    let upstream_url = spawn_axum(upstream).await;
    let harness = start_proxy_with_auto_retry(
        upstream_url,
        json!({
            "baseDelayMs": 30,
            "respectRetryAfter": true
        }),
    )
    .await;

    // Verify embedded built-in plugin metadata.
    let loaded = harness
        .manager
        .get_plugin("auto-retry")
        .expect("built-in auto-retry plugin should be embedded and loaded");
    assert_eq!(loaded.source, PluginSource::BuiltIn);
    assert_eq!(loaded.manifest.display_name, "智能自动重试");
    assert!(loaded.readme.as_deref().is_some_and(|r| !r.is_empty()));

    // Subscribe to LiveStateManager events before firing the request.
    let mut live_rx = harness.live.subscribe();
    let captured_events = Arc::new(tokio::sync::Mutex::new(Vec::<LiveEvent>::new()));
    let captured_bg = captured_events.clone();
    let collector = tokio::spawn(async move {
        while let Ok(ev) = live_rx.recv().await {
            let done = matches!(ev, LiveEvent::Finished { .. });
            captured_bg.lock().await.push(ev);
            if done {
                break;
            }
        }
    });

    let resp = harness
        .client
        .post(format!("{}/v1/messages", harness.proxy_base_url))
        .header("content-type", "application/json")
        .body(r#"{"model":"claude-sonnet-4-20250514","messages":[{"role":"user","content":"hi"}]}"#)
        .send()
        .await
        .expect("proxy request should succeed");

    assert_eq!(resp.status(), StatusCode::OK);
    let body: Value = resp.json().await.expect("parse json response");
    assert_eq!(body["id"], json!("msg_ok"));
    assert_eq!(hits.load(Ordering::SeqCst), 3);

    tokio::time::timeout(std::time::Duration::from_secs(2), collector)
        .await
        .expect("live event collector should finish")
        .expect("collector task panicked");

    let events = captured_events.lock().await;
    let retrying_updates: Vec<_> = events
        .iter()
        .filter_map(|e| match e {
            LiveEvent::Updated { request } if request.phase == "retrying" => Some(request),
            _ => None,
        })
        .collect();
    assert!(
        !retrying_updates.is_empty(),
        "expected LiveStateManager to emit retrying phase updates, got {events:?}"
    );
    assert!(
        retrying_updates
            .iter()
            .any(|r| r.rate_limit_kind.as_deref() == Some("concurrency")
                && r.reason.as_deref() == Some("rate_limit")
                && r.message.as_deref().is_some_and(|m| m.contains("并发限制"))),
        "expected retrying event with rate_limit_kind=concurrency and Chinese message, got {retrying_updates:?}"
    );

    // Verify persisted SQLite trace records 3 attempts + 2 retries.
    let logs = harness
        .db
        .query_logs(&LogQueryFilter::default())
        .expect("query request logs");
    assert_eq!(logs.len(), 1);
    let req_row = &logs[0];
    assert_eq!(req_row.status, Some(200));
    assert_eq!(req_row.attempts, 3);
    assert_eq!(req_row.retries, 2);
    assert_eq!(req_row.rate_limit_kind.as_deref(), Some("concurrency"));

    let trace = harness
        .db
        .get_request_trace(&req_row.id)
        .expect("get request trace")
        .expect("trace should exist");
    assert_eq!(trace.attempts.len(), 3);
    assert_eq!(trace.attempts[0].upstream_status, Some(429));
    assert_eq!(trace.attempts[0].retry_reason.as_deref(), Some("rate_limit"));
    assert_eq!(trace.attempts[1].upstream_status, Some(429));
    assert_eq!(trace.attempts[1].retry_reason.as_deref(), Some("rate_limit"));
    assert_eq!(trace.attempts[2].upstream_status, Some(200));
    assert_eq!(trace.attempts[2].retry_reason, None);
    assert!(
        trace
            .plugin_executions
            .iter()
            .any(|e| e.plugin_id == "auto-retry"
                && e.hook == "classifyAttempt"
                && e.action == "retry")
    );
}

#[tokio::test]
async fn retries_sse_inline_rate_limit_before_output_without_leaking_failed_attempt() {
    let hits = Arc::new(AtomicUsize::new(0));
    let hits_upstream = hits.clone();

    let upstream = Router::new()
        .route(
            "/v1/messages",
            post(move |State(counter): State<Arc<AtomicUsize>>| async move {
                let n = counter.fetch_add(1, Ordering::SeqCst) + 1;
                let mut headers = HeaderMap::new();
                headers.insert("content-type", HeaderValue::from_static("text/event-stream"));
                let sse_body = if n == 1 {
                    concat!(
                        "event: message_start\n",
                        "data: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_attempt_1\",\"content\":[]}}\n\n",
                        "event: error\n",
                        "data: {\"type\":\"error\",\"error\":{\"type\":\"rate_limit_error\",\"code\":\"rate_limit_exceeded\",\"message\":\"Rate limit exceeded\"}}\n\n"
                    )
                } else {
                    concat!(
                        "event: message_start\n",
                        "data: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_attempt_2\",\"content\":[]}}\n\n",
                        "event: content_block_delta\n",
                        "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"clean output from attempt 2\"}}\n\n",
                        "event: message_stop\n",
                        "data: {\"type\":\"message_stop\"}\n\n"
                    )
                };
                Response::builder()
                    .status(StatusCode::OK)
                    .header("content-type", "text/event-stream")
                    .body(axum::body::Body::from(sse_body))
                    .unwrap()
            }),
        )
        .with_state(hits_upstream);

    let upstream_url = spawn_axum(upstream).await;
    let harness = start_proxy_with_auto_retry(
        upstream_url,
        json!({
            "baseDelayMs": 20,
            "heartbeatIntervalMs": 15000
        }),
    )
    .await;

    let resp = harness
        .client
        .post(format!("{}/v1/messages", harness.proxy_base_url))
        .header("content-type", "application/json")
        .header("accept", "text/event-stream")
        .body(r#"{"model":"claude-sonnet-4-20250514","stream":true,"messages":[{"role":"user","content":"hi"}]}"#)
        .send()
        .await
        .expect("SSE proxy request should succeed");

    assert_eq!(resp.status(), StatusCode::OK);
    let text = resp.text().await.expect("read SSE stream");

    assert_eq!(hits.load(Ordering::SeqCst), 2);
    assert!(
        text.contains("msg_attempt_2") && text.contains("clean output from attempt 2"),
        "expected attempt 2 clean SSE output, got: {text}"
    );
    assert!(
        !text.contains("msg_attempt_1") && !text.contains("rate_limit_exceeded"),
        "attempt 1 prelude/error must never leak into client stream, got: {text}"
    );

    let logs = harness
        .db
        .query_logs(&LogQueryFilter::default())
        .expect("query request logs");
    assert_eq!(logs.len(), 1);
    assert_eq!(logs[0].attempts, 2);
    assert_eq!(logs[0].retries, 1);
    assert_eq!(logs[0].status, Some(200));
}

#[tokio::test]
async fn exponential_backoff_max_delay_cap_and_max_retries_budget_exhaustion() {
    // Part A: Verify exponential backoff progression and maxDelayMs cap across 3 retries (20 -> 50 -> 50).
    let hits_a = Arc::new(AtomicUsize::new(0));
    let upstream_a = Router::new()
        .route(
            "/v1/chat/completions",
            post(move |State(counter): State<Arc<AtomicUsize>>| async move {
                let n = counter.fetch_add(1, Ordering::SeqCst) + 1;
                if n <= 3 {
                    return (
                        StatusCode::SERVICE_UNAVAILABLE,
                        [("content-type", "application/json")],
                        r#"{"error":{"code":"service_unavailable","message":"Temporarily unavailable"}}"#,
                    )
                        .into_response();
                }
                (
                    StatusCode::OK,
                    [("content-type", "application/json")],
                    r#"{"id":"chatcmpl_ok","choices":[]}"#,
                )
                    .into_response()
            }),
        )
        .with_state(hits_a.clone());

    let url_a = spawn_axum(upstream_a).await;
    let harness_a = start_proxy_with_auto_retry(
        url_a,
        json!({
            "backoffMode": "exponential",
            "baseDelayMs": 20,
            "backoffMultiplier": 3,
            "maxDelayMs": 50,
            "jitter": false,
            "maxRetries": 3
        }),
    )
    .await;

    let resp_a = harness_a
        .client
        .post(format!("{}/v1/chat/completions", harness_a.proxy_base_url))
        .header("content-type", "application/json")
        .body(r#"{"model":"gpt-4o","messages":[{"role":"user","content":"ping"}]}"#)
        .send()
        .await
        .expect("exponential backoff request should succeed");
    assert_eq!(resp_a.status(), StatusCode::OK);
    assert_eq!(hits_a.load(Ordering::SeqCst), 4);

    let logs_a = harness_a
        .db
        .query_logs(&LogQueryFilter::default())
        .expect("query logs A");
    assert_eq!(logs_a.len(), 1);
    let trace_a = harness_a
        .db
        .get_request_trace(&logs_a[0].id)
        .expect("get trace A")
        .expect("trace A exists");
    let recorded_delays: Vec<Option<i64>> = trace_a
        .attempts
        .iter()
        .map(|a| a.retry_delay_ms)
        .collect();
    assert_eq!(
        recorded_delays,
        vec![Some(20), Some(50), Some(50), None],
        "expected exponential delays 20 -> min(60, 50)=50 -> min(180, 50)=50"
    );

    // Part B: Verify maxRetries: 1 budget exhaustion stops after 1 retry (2 total upstream hits)
    // and returns the real upstream error response.
    let hits_b = Arc::new(AtomicUsize::new(0));
    let upstream_b = Router::new()
        .route(
            "/v1/chat/completions",
            post(move |State(counter): State<Arc<AtomicUsize>>| async move {
                counter.fetch_add(1, Ordering::SeqCst);
                (
                    StatusCode::SERVICE_UNAVAILABLE,
                    [("content-type", "application/json")],
                    r#"{"error":{"code":"service_unavailable","message":"Real upstream 503 failure"}}"#,
                )
                    .into_response()
            }),
        )
        .with_state(hits_b.clone());

    let url_b = spawn_axum(upstream_b).await;
    let harness_b = start_proxy_with_auto_retry(
        url_b,
        json!({
            "backoffMode": "exponential",
            "baseDelayMs": 60,
            "backoffMultiplier": 2,
            "maxDelayMs": 30,
            "jitter": false,
            "maxRetries": 1
        }),
    )
    .await;

    let resp_b = harness_b
        .client
        .post(format!("{}/v1/chat/completions", harness_b.proxy_base_url))
        .header("content-type", "application/json")
        .body(r#"{"model":"gpt-4o","messages":[{"role":"user","content":"ping"}]}"#)
        .send()
        .await
        .expect("budget-exhausted request should return upstream error");

    assert_eq!(resp_b.status(), StatusCode::SERVICE_UNAVAILABLE);
    let body_b: Value = resp_b.json().await.expect("parse upstream error json");
    assert_eq!(body_b["error"]["message"], json!("Real upstream 503 failure"));
    assert_eq!(hits_b.load(Ordering::SeqCst), 2);

    let logs_b = harness_b
        .db
        .query_logs(&LogQueryFilter::default())
        .expect("query logs B");
    assert_eq!(logs_b.len(), 1);
    assert_eq!(logs_b[0].attempts, 2);
    assert_eq!(logs_b[0].retries, 1);
    assert_eq!(logs_b[0].status, Some(503));

    let trace_b = harness_b
        .db
        .get_request_trace(&logs_b[0].id)
        .expect("get trace B")
        .expect("trace B exists");
    assert_eq!(trace_b.attempts.len(), 2);
    // baseDelayMs (60) capped by maxDelayMs (30) on retry 1.
    assert_eq!(trace_b.attempts[0].retry_delay_ms, Some(30));
    assert_eq!(
        trace_b.attempts[1].stop_reason.as_deref(),
        Some("max_retries_exceeded")
    );
}

#[tokio::test]
async fn max_retries_zero_disables_retries_completely() {
    let hits = Arc::new(AtomicUsize::new(0));
    let upstream = Router::new()
        .route(
            "/v1/messages",
            post(move |State(counter): State<Arc<AtomicUsize>>| async move {
                counter.fetch_add(1, Ordering::SeqCst);
                (
                    StatusCode::TOO_MANY_REQUESTS,
                    [("content-type", "application/json")],
                    r#"{"error":{"code":"rate_limit_exceeded","message":"Too many requests"}}"#,
                )
                    .into_response()
            }),
        )
        .with_state(hits.clone());

    let upstream_url = spawn_axum(upstream).await;
    let harness = start_proxy_with_auto_retry(
        upstream_url,
        json!({
            "maxRetries": 0,
            "baseDelayMs": 10
        }),
    )
    .await;

    let resp = harness
        .client
        .post(format!("{}/v1/messages", harness.proxy_base_url))
        .header("content-type", "application/json")
        .body(r#"{"model":"claude-sonnet-4-20250514","messages":[{"role":"user","content":"hi"}]}"#)
        .send()
        .await
        .expect("disabled retry request should return upstream 429");

    assert_eq!(resp.status(), StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(hits.load(Ordering::SeqCst), 1);

    let logs = harness
        .db
        .query_logs(&LogQueryFilter::default())
        .expect("query logs");
    assert_eq!(logs.len(), 1);
    assert_eq!(logs[0].attempts, 1);
    assert_eq!(logs[0].retries, 0);

    let trace = harness
        .db
        .get_request_trace(&logs[0].id)
        .expect("get trace")
        .expect("trace exists");
    assert_eq!(trace.attempts.len(), 1);
    assert_eq!(trace.attempts[0].stop_reason.as_deref(), Some("disabled"));
}

#[tokio::test]
async fn custom_error_patterns_retries_matching_500_and_ignores_invalid_regex() {
    let hits = Arc::new(AtomicUsize::new(0));
    let upstream = Router::new()
        .route(
            "/v1/chat/completions",
            post(move |State(counter): State<Arc<AtomicUsize>>| async move {
                let n = counter.fetch_add(1, Ordering::SeqCst) + 1;
                if n == 1 {
                    return (
                        StatusCode::INTERNAL_SERVER_ERROR,
                        [("content-type", "application/json")],
                        r#"{"error":{"message":"Upstream node returned custom_relay_busy, retry soon"}}"#,
                    )
                        .into_response();
                }
                (
                    StatusCode::OK,
                    [("content-type", "application/json")],
                    r#"{"id":"chatcmpl_custom_ok","choices":[]}"#,
                )
                    .into_response()
            }),
        )
        .with_state(hits.clone());

    let upstream_url = spawn_axum(upstream).await;
    let harness = start_proxy_with_auto_retry(
        upstream_url,
        json!({
            "customErrorPatterns": ["[unclosed-bad-regex", "custom_relay_busy"],
            "baseDelayMs": 15
        }),
    )
    .await;

    let resp = harness
        .client
        .post(format!("{}/v1/chat/completions", harness.proxy_base_url))
        .header("content-type", "application/json")
        .body(r#"{"model":"gpt-4o","messages":[{"role":"user","content":"hi"}]}"#)
        .send()
        .await
        .expect("custom pattern retry should succeed");

    assert_eq!(resp.status(), StatusCode::OK);
    let body: Value = resp.json().await.expect("parse json");
    assert_eq!(body["id"], json!("chatcmpl_custom_ok"));
    assert_eq!(hits.load(Ordering::SeqCst), 2);

    let logs = harness
        .db
        .query_logs(&LogQueryFilter::default())
        .expect("query logs");
    assert_eq!(logs.len(), 1);
    assert_eq!(logs[0].attempts, 2);
    assert_eq!(logs[0].retries, 1);

    let trace = harness
        .db
        .get_request_trace(&logs[0].id)
        .expect("get trace")
        .expect("trace exists");
    assert_eq!(trace.attempts.len(), 2);
    assert_eq!(trace.attempts[0].upstream_status, Some(500));
    assert_eq!(
        trace.attempts[0].retry_reason.as_deref(),
        Some("custom_error_pattern")
    );
}
