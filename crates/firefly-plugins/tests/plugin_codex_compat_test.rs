use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, RwLock};

use axum::Router;
use axum::body::Bytes;
use axum::extract::{OriginalUri, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use firefly_core::client_source::HeaderOnlyClientSourceResolver;
use firefly_core::config::{AppConfig, AuthMode, SiteConfig, SitePluginBinding};
use firefly_core::db::{Database, LogQueryFilter};
use firefly_core::live::LiveStateManager;
use firefly_core::proxy::{ProxyState, SiteClientPool, router as proxy_router};
use firefly_plugins::PluginManager;
use firefly_plugins::bridge::BridgeDeps;
use firefly_plugins::manifest::PluginSource;
use firefly_plugins::runtime::QuickJsPool;
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::net::TcpListener;

struct ProxyHarness {
    _tmp: TempDir,
    proxy_base_url: String,
    db: Database,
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

async fn start_proxy_with_codex_and_auto_retry(
    upstream_base_url: String,
    codex_compat_config: Value,
    auto_retry_config: Value,
    fs_whitelist_roots: Option<Vec<PathBuf>>,
) -> ProxyHarness {
    start_proxy_with_pool_size(
        upstream_base_url,
        codex_compat_config,
        auto_retry_config,
        fs_whitelist_roots,
        None,
    )
    .await
}

async fn start_proxy_with_pool_size(
    upstream_base_url: String,
    codex_compat_config: Value,
    auto_retry_config: Value,
    fs_whitelist_roots: Option<Vec<PathBuf>>,
    pool_size: Option<usize>,
) -> ProxyHarness {
    let tmp = TempDir::new().expect("create temp dir");
    let db = Database::open(&tmp.path().join("firefly.db")).expect("open sqlite db");
    let live = LiveStateManager::new(None);
    let clients = Arc::new(SiteClientPool::new());

    // Bind `codex-compat` FIRST and `auto-retry` SECOND on the same site.
    let site = SiteConfig {
        id: "codex-relay".to_string(),
        name: "Codex Relay".to_string(),
        base_url: upstream_base_url,
        protocols: vec!["openai".into()],
        auth_mode: AuthMode::UseSiteKey,
        api_key: Some("sk-codex-test-key".to_string()),
        proxy_url: None,
        plugins: vec![
            SitePluginBinding {
                plugin_id: "codex-compat".to_string(),
                enabled: true,
                config: codex_compat_config,
            },
            SitePluginBinding {
                plugin_id: "auto-retry".to_string(),
                enabled: true,
                config: auto_retry_config,
            },
        ],
    };

    let app_cfg = AppConfig {
        active_site_id: Some("codex-relay".to_string()),
        sites: vec![site],
        ..AppConfig::default()
    };
    let config = Arc::new(RwLock::new(app_cfg));

    let mut deps = BridgeDeps::new(db.clone(), live.clone(), clients.clone(), None);
    if let Some(roots) = fs_whitelist_roots {
        deps = deps.with_fs_whitelist_roots(roots);
    }

    let plugins_dir = tmp.path().join("plugins");
    std::fs::create_dir_all(&plugins_dir).expect("create empty plugins dir");

    let manager = match pool_size {
        Some(size) => {
            let pool = Arc::new(QuickJsPool::new(size).await.expect("create QuickJsPool"));
            PluginManager::with_pool(plugins_dir, config.clone(), deps, pool)
                .await
                .expect("init PluginManager with custom pool size")
        }
        None => PluginManager::new(plugins_dir, config.clone(), deps)
            .await
            .expect("init PluginManager with embedded built-ins"),
    };

    let proxy_state = ProxyState {
        config,
        clients,
        db: db.clone(),
        live,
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
        manager,
        client,
    }
}

#[tokio::test]
async fn rewrites_responses_path_and_preserves_encrypted_body_byte_for_byte() {
    #[derive(Clone, Default)]
    struct CapturedRequest {
        uri: Arc<tokio::sync::Mutex<Option<String>>>,
        body: Arc<tokio::sync::Mutex<Option<Bytes>>>,
    }

    let captured = CapturedRequest::default();
    let upstream = Router::new()
        .route(
            "/v1/responses",
            post(
                |State(cap): State<CapturedRequest>, OriginalUri(uri): OriginalUri, body: Bytes| async move {
                    *cap.uri.lock().await = Some(uri.to_string());
                    *cap.body.lock().await = Some(body);
                    (
                        StatusCode::OK,
                        [("content-type", "application/json")],
                        r#"{"id":"resp_ok","object":"response","status":"completed","output":[]}"#,
                    )
                        .into_response()
                },
            ),
        )
        .with_state(captured.clone());

    let upstream_url = spawn_axum(upstream).await;
    let harness = start_proxy_with_codex_and_auto_retry(
        upstream_url,
        json!({}),
        json!({ "baseDelayMs": 10 }),
        None,
    )
    .await;

    // Verify embedded built-in metadata for codex-compat.
    let loaded = harness
        .manager
        .get_plugin("codex-compat")
        .expect("built-in codex-compat plugin should be embedded and loaded");
    assert_eq!(loaded.source, PluginSource::BuiltIn);
    assert_eq!(loaded.manifest.display_name, "Codex 协议兼容");
    assert!(loaded.readme.as_deref().is_some_and(|r| !r.is_empty()));

    // Non-canonical whitespace & key order so any accidental JSON re-serialization is caught.
    let raw_body = concat!(
        "{  \"previous_response_id\" : \"resp_prev_001\", ",
        "\"include\": [\"reasoning.encrypted_content\"], ",
        "\"model\": \"gpt-5\", ",
        "\"input\": [",
        "  {\"type\": \"item_reference\", \"id\": \"rs_ref_1\"}, ",
        "  {\"type\": \"reasoning\", \"id\": \"rs_1\", \"encrypted_content\": \"gAAAAAB_EXACT_BYTES_12345==\"}",
        "]  }"
    );

    let resp = harness
        .client
        .post(format!("{}/responses?trace=1", harness.proxy_base_url))
        .header("content-type", "application/json")
        .body(raw_body)
        .send()
        .await
        .expect("proxy /responses request should succeed");

    assert_eq!(resp.status(), StatusCode::OK);
    let received_uri = captured
        .uri
        .lock()
        .await
        .clone()
        .expect("upstream should have received request");
    let received_body = captured
        .body
        .lock()
        .await
        .clone()
        .expect("upstream should have received body");

    assert_eq!(received_uri, "/v1/responses?trace=1");
    assert_eq!(
        received_body.as_ref(),
        raw_body.as_bytes(),
        "request body MUST be delivered byte-for-byte identical without touching encrypted_content or structure"
    );
}

#[tokio::test]
async fn encrypted_content_429_retries_bounded_never_escalates_and_compact_not_retried() {
    let responses_hits = Arc::new(AtomicUsize::new(0));
    let compact_hits = Arc::new(AtomicUsize::new(0));

    let responses_counter = responses_hits.clone();
    let compact_counter = compact_hits.clone();

    let upstream = Router::new()
        .route(
            "/v1/responses",
            post(move || {
                let counter = responses_counter.clone();
                async move {
                    counter.fetch_add(1, Ordering::SeqCst);
                    let mut headers = HeaderMap::new();
                    headers.insert("content-type", HeaderValue::from_static("application/json"));
                    headers.insert(
                        "x-request-id",
                        HeaderValue::from_static("req_upstream_enc_12345"),
                    );
                    (
                        StatusCode::TOO_MANY_REQUESTS,
                        headers,
                        r#"{"error":{"code":"invalid_encrypted_content","message":"Rate limit exceeded: encrypted content could not be verified","param":"input[1].encrypted_content"}}"#,
                    )
                        .into_response()
                }
            }),
        )
        .route(
            "/v1/responses/compact",
            post(move || {
                let counter = compact_counter.clone();
                async move {
                    counter.fetch_add(1, Ordering::SeqCst);
                    (
                        StatusCode::TOO_MANY_REQUESTS,
                        [("content-type", "application/json")],
                        r#"{"error":{"code":"invalid_encrypted_content","message":"Rate limit exceeded: invalid encrypted content"}}"#,
                    )
                        .into_response()
                }
            }),
        );

    let upstream_url = spawn_axum(upstream).await;
    // `auto-retry` has `maxRetries: null` (infinite!) while `codex-compat` caps encrypted_content at 2.
    let harness = start_proxy_with_codex_and_auto_retry(
        upstream_url,
        json!({
            "maxEncryptedContentRetries": 2,
            "retryDelayMs": 15
        }),
        json!({
            "maxRetries": null,
            "baseDelayMs": 15
        }),
        None,
    )
    .await;

    // Part A: POST /v1/responses with HTTP 429 + invalid_encrypted_content retries ONLY 2 times (3 hits).
    let resp = harness
        .client
        .post(format!("{}/v1/responses", harness.proxy_base_url))
        .header("content-type", "application/json")
        .body(r#"{"model":"gpt-5","input":[{"type":"reasoning","encrypted_content":"enc_blob"}]}"#)
        .send()
        .await
        .expect("bounded encrypted-content request should complete");

    assert_eq!(resp.status(), StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(
        responses_hits.load(Ordering::SeqCst),
        3,
        "must hit upstream exactly 3 times (1 initial + 2 encrypted_content retries) and NEVER escalate into auto-retry"
    );

    let logs = harness
        .db
        .query_logs(&LogQueryFilter::default())
        .expect("query logs");
    assert_eq!(logs.len(), 1);
    assert_eq!(logs[0].attempts, 3);
    assert_eq!(logs[0].retries, 2);
    assert_eq!(
        logs[0].error_code.as_deref(),
        Some("invalid_encrypted_content")
    );

    let trace = harness
        .db
        .get_request_trace(&logs[0].id)
        .expect("get trace")
        .expect("trace exists");
    assert_eq!(trace.attempts.len(), 3);
    assert_eq!(
        trace.attempts[0].retry_reason.as_deref(),
        Some("encrypted_content")
    );
    assert_eq!(
        trace.attempts[1].retry_reason.as_deref(),
        Some("encrypted_content")
    );
    assert_eq!(trace.attempts[2].stop_reason.as_deref(), Some("retry_limit"));

    let diag: Value = serde_json::from_str(
        logs[0]
            .diagnostics_json
            .as_deref()
            .expect("diagnostics_json should be populated"),
    )
    .expect("parse diagnostics_json");
    assert_eq!(diag["upstreamRequestId"], json!("req_upstream_enc_12345"));
    assert_eq!(diag["errorParam"], json!("input[1].encrypted_content"));

    // Part B: POST /responses/compact is rewritten to /v1/responses/compact and NOT retried at all (1 hit).
    let compact_resp = harness
        .client
        .post(format!("{}/responses/compact", harness.proxy_base_url))
        .header("content-type", "application/json")
        .body(r#"{"model":"gpt-5","input":[{"type":"reasoning","encrypted_content":"enc_blob"}]}"#)
        .send()
        .await
        .expect("compact request should complete");

    assert_eq!(compact_resp.status(), StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(
        compact_hits.load(Ordering::SeqCst),
        1,
        "/responses/compact must NEVER be retried (neither by codex-compat nor by auto-retry)"
    );
}

#[tokio::test]
async fn rejects_html_on_200_and_normalizes_numeric_error_code() {
    let upstream = Router::new()
        .route(
            "/v1/responses",
            post(|headers: HeaderMap| async move {
                let mode = headers
                    .get("x-test-mode")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("html");
                if mode == "html" {
                    return (
                        StatusCode::OK,
                        [("content-type", "text/html; charset=utf-8")],
                        "<!doctype html><html><body>Cloudflare Challenge</body></html>",
                    )
                        .into_response();
                }
                (
                    StatusCode::BAD_REQUEST,
                    [("content-type", "application/json; charset=utf-8")],
                    r#"{"error":{"code":429,"message":"Numeric code from relay"}}"#,
                )
                    .into_response()
            }),
        );

    let upstream_url = spawn_axum(upstream).await;
    // Disable auto-retry retries here so HTTP 400 with numeric `code: 429` returns directly for normalization verification.
    let harness = start_proxy_with_codex_and_auto_retry(
        upstream_url,
        json!({
            "rejectHtmlOn200": true,
            "normalizeNumericErrorCode": true
        }),
        json!({
            "maxRetries": 0
        }),
        None,
    )
    .await;

    // Part A: HTTP 200 text/html -> 502 upstream_protocol_error
    let html_resp = harness
        .client
        .post(format!("{}/v1/responses", harness.proxy_base_url))
        .header("content-type", "application/json")
        .header("x-test-mode", "html")
        .body(r#"{"model":"gpt-5","input":"hi"}"#)
        .send()
        .await
        .expect("HTML rejection request should complete");

    assert_eq!(html_resp.status(), StatusCode::BAD_GATEWAY);
    let html_body: Value = html_resp.json().await.expect("parse protocol error json");
    assert_eq!(html_body["error"]["code"], json!("upstream_protocol_error"));

    // Part B: JSON error with numeric `error.code: 429` -> normalized to string `"429"`
    let num_resp = harness
        .client
        .post(format!("{}/v1/responses", harness.proxy_base_url))
        .header("content-type", "application/json")
        .header("x-test-mode", "numeric")
        .body(r#"{"model":"gpt-5","input":"hi"}"#)
        .send()
        .await
        .expect("numeric error code request should complete");

    assert_eq!(num_resp.status(), StatusCode::BAD_REQUEST);
    let num_body: Value = num_resp.json().await.expect("parse normalized error json");
    assert_eq!(
        num_body["error"]["code"],
        json!("429"),
        "numeric error.code 429 must be normalized to string \"429\""
    );
    assert!(num_body["error"]["code"].is_string());
}

#[tokio::test]
async fn converts_sse_error_to_response_failed_and_terminal_json_after_heartbeat_to_sse() {
    let hb_hits = Arc::new(AtomicUsize::new(0));
    let hb_counter = hb_hits.clone();

    let upstream = Router::new().route(
        "/v1/responses",
        post(move |headers: HeaderMap| {
            let counter = hb_counter.clone();
            async move {
                let mode = headers
                    .get("x-test-mode")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("sse_error");

                if mode == "sse_error" {
                    let sse_body = concat!(
                        "event: response.created\n",
                        "data: {\"type\":\"response.created\",\"response\":{\"id\":\"resp_sse_1\",\"status\":\"in_progress\"}}\n\n",
                        "event: error\n",
                        "data: {\"type\":\"error\",\"error\":{\"code\":400,\"message\":\"Malformed tool schema\"}}\n\n"
                    );
                    return Response::builder()
                        .status(StatusCode::OK)
                        .header("content-type", "text/event-stream")
                        .body(axum::body::Body::from(sse_body))
                        .unwrap();
                }

                // Heartbeat-retry -> non-SSE JSON terminal response conversion flow.
                let n = counter.fetch_add(1, Ordering::SeqCst) + 1;
                if n == 1 {
                    return (
                        StatusCode::TOO_MANY_REQUESTS,
                        [("content-type", "application/json")],
                        r#"{"error":{"code":"rate_limit_exceeded","message":"Rate limit exceeded"}}"#,
                    )
                        .into_response();
                }
                (
                    StatusCode::OK,
                    [("content-type", "application/json")],
                    r#"{"id":"resp_term_1","object":"response","status":"completed","output":[{"type":"message","role":"assistant","content":[{"type":"output_text","text":"Recovered terminal JSON"}]}]}"#,
                )
                    .into_response()
            }
        }),
    );

    let upstream_url = spawn_axum(upstream).await;
    let harness = start_proxy_with_codex_and_auto_retry(
        upstream_url,
        json!({
            "convertSseErrorsToResponseFailed": true,
            "heartbeatIntervalMs": 30
        }),
        json!({
            "baseDelayMs": 120,
            "heartbeatIntervalMs": 30,
            "respectRetryAfter": false
        }),
        None,
    )
    .await;

    // Part A: Upstream SSE `event: error` converts to `event: response.failed` with string code.
    let sse_resp = harness
        .client
        .post(format!("{}/v1/responses", harness.proxy_base_url))
        .header("content-type", "application/json")
        .header("accept", "text/event-stream")
        .header("x-test-mode", "sse_error")
        .body(r#"{"model":"gpt-5","stream":true,"input":"hi"}"#)
        .send()
        .await
        .expect("SSE error conversion request should succeed");

    assert_eq!(sse_resp.status(), StatusCode::OK);
    let sse_text = sse_resp.text().await.expect("read SSE response");
    assert!(
        sse_text.contains("event: response.failed"),
        "expected SSE error frame to be converted to event: response.failed, got: {sse_text}"
    );
    assert!(
        !sse_text.contains("event: error\n"),
        "raw event: error must not leak through, got: {sse_text}"
    );
    assert!(
        sse_text.contains(r#""code":"400""#) && sse_text.contains("Malformed tool schema"),
        "converted response.failed frame must preserve error message and stringify code, got: {sse_text}"
    );

    // Part B: After SSE heartbeat opens during 429 retry, non-SSE JSON terminal converts to `event: response.completed`.
    let hb_resp = harness
        .client
        .post(format!("{}/v1/responses", harness.proxy_base_url))
        .header("content-type", "application/json")
        .header("accept", "text/event-stream")
        .header("x-test-mode", "heartbeat_terminal_json")
        .body(r#"{"model":"gpt-5","stream":true,"input":"hi"}"#)
        .send()
        .await
        .expect("heartbeat + terminal JSON request should succeed");

    assert_eq!(hb_resp.status(), StatusCode::OK);
    let ct = hb_resp
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    assert!(
        ct.contains("text/event-stream"),
        "expected SSE content-type after heartbeat opened, got: {ct}"
    );
    let hb_text = hb_resp.text().await.expect("read heartbeat SSE stream");
    assert_eq!(hb_hits.load(Ordering::SeqCst), 2);
    assert!(
        hb_text.contains("event: ping"),
        "expected SSE ping heartbeat frame during 429 wait, got: {hb_text}"
    );
    assert!(
        hb_text.contains("event: response.completed")
            && hb_text.contains("resp_term_1")
            && hb_text.contains("Recovered terminal JSON"),
        "expected non-SSE JSON terminal response to convert into event: response.completed SSE frame, got: {hb_text}"
    );
}

#[tokio::test]
async fn enriches_diagnostics_with_session_title_sanitization_and_encrypted_counts_without_leaking_secrets() {
    let codex_tmp = TempDir::new().expect("create temp codex dir");
    let session_index_path = codex_tmp.path().join("session_index.jsonl");

    // UTF-8 BOM + initial title + final renamed title containing ANSI CSI, OSC, bidi override, and control chars.
    let session_uuid_upper = "A1B2C3D4-E5F6-4789-ABCD-0123456789EF";
    let session_uuid_lower = "a1b2c3d4-e5f6-4789-abcd-0123456789ef";
    let index_content = format!(
        "\u{FEFF}{{\"id\":\"{session_uuid_upper}\",\"thread_name\":\"Initial Title\"}}\n\
         {{\"id\":\"{session_uuid_lower}\",\"thread_name\":\"\\u001b[31mFix\\u001b[0m\\u001b]0;ignored\\u0007  Codex\\t\\u202e  Title\\nNow\"}}\n"
    );
    std::fs::write(&session_index_path, index_content).expect("write temp session_index.jsonl");

    let upstream = Router::new().route(
        "/v1/responses",
        post(|| async move {
            (
                StatusCode::OK,
                [
                    ("content-type", "application/json"),
                    ("x-request-id", "req_diag_99887766"),
                ],
                r#"{"id":"resp_diag_1","object":"response","status":"completed","output":[]}"#,
            )
                .into_response()
        }),
    );

    let upstream_url = spawn_axum(upstream).await;
    let harness = start_proxy_with_codex_and_auto_retry(
        upstream_url,
        json!({
            "resolveSessionTitles": true,
            "sessionIndexPath": session_index_path.to_string_lossy().to_string()
        }),
        json!({}),
        Some(vec![codex_tmp.path().to_path_buf()]),
    )
    .await;

    let secret_prompt = "SUPER_SECRET_USER_PROMPT_DO_NOT_LOG";
    let secret_cipher_1 = "SUPER_SECRET_CIPHERTEXT_BLOB_1";
    let secret_cipher_2 = "SUPER_SECRET_CIPHERTEXT_BLOB_2";
    let secret_cipher_other = "SUPER_SECRET_OTHER_CIPHERTEXT";

    let req_body = json!({
        "model": "gpt-5",
        "previous_response_id": "resp_prev_999",
        "input": [
            { "type": "message", "role": "user", "content": secret_prompt },
            { "type": "reasoning", "encrypted_content": secret_cipher_1 },
            { "type": "reasoning", "encrypted_content": secret_cipher_2 },
            { "type": "compaction", "summary": "compact" },
            { "type": "custom_item", "encrypted_content": secret_cipher_other }
        ]
    });

    let resp = harness
        .client
        .post(format!("{}/v1/responses", harness.proxy_base_url))
        .header("content-type", "application/json")
        .header("thread-id", session_uuid_upper)
        .json(&req_body)
        .send()
        .await
        .expect("diagnostics request should succeed");

    assert_eq!(resp.status(), StatusCode::OK);

    let logs = harness
        .db
        .query_logs(&LogQueryFilter::default())
        .expect("query logs");
    assert_eq!(logs.len(), 1);
    let row = &logs[0];

    assert_eq!(row.session_id.as_deref(), Some(session_uuid_lower));
    assert_eq!(row.session_title.as_deref(), Some("Fix Codex Title Now"));

    let diag_raw = row
        .diagnostics_json
        .as_deref()
        .expect("diagnostics_json must be persisted");
    let diag: Value = serde_json::from_str(diag_raw).expect("parse diagnostics_json");

    assert_eq!(diag["sessionIdSource"], json!("thread-id"));
    assert_eq!(diag["sessionTitleSource"], json!("session_index"));
    assert_eq!(diag["upstreamRequestId"], json!("req_diag_99887766"));
    assert_eq!(diag["requestContext"]["inputItems"], json!(5));
    assert_eq!(diag["requestContext"]["encryptedReasoningItems"], json!(2));
    assert_eq!(diag["requestContext"]["compactionItems"], json!(1));
    assert_eq!(diag["requestContext"]["otherEncryptedItems"], json!(1));
    assert_eq!(diag["requestContext"]["hasPreviousResponseId"], json!(true));

    // Privacy invariant: NEVER persist prompts or ciphertext anywhere in SQLite request logs.
    let serialized_row = serde_json::to_string(row).expect("serialize request log row");
    for secret in [
        secret_prompt,
        secret_cipher_1,
        secret_cipher_2,
        secret_cipher_other,
    ] {
        assert!(
            !serialized_row.contains(secret),
            "SQLite request log must NEVER contain prompt or ciphertext ({secret})"
        );
    }
}

#[tokio::test]
async fn chat_completions_sse_error_not_rewritten_and_buffered_sse_error_after_heartbeat_preserves_fields()
{
    let chat_hb_hits = Arc::new(AtomicUsize::new(0));
    let chat_hb_counter = chat_hb_hits.clone();
    let resp_hb_hits = Arc::new(AtomicUsize::new(0));
    let resp_hb_counter = resp_hb_hits.clone();

    let upstream = Router::new()
        .route(
            "/v1/chat/completions",
            post(move |headers: HeaderMap| {
                let counter = chat_hb_counter.clone();
                async move {
                    let mode = headers
                        .get("x-test-mode")
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("sse_error");
                    if mode == "sse_error" {
                        let sse_body = concat!(
                            "data: {\"id\":\"chatcmpl_1\",\"object\":\"chat.completion.chunk\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"hi\"}}]}\n\n",
                            "event: error\n",
                            "data: {\"error\":{\"code\":\"server_error\",\"message\":\"Chat completions stream error\"}}\n\n"
                        );
                        return Response::builder()
                            .status(StatusCode::OK)
                            .header("content-type", "text/event-stream")
                            .body(axum::body::Body::from(sse_body))
                            .unwrap();
                    }

                    let n = counter.fetch_add(1, Ordering::SeqCst) + 1;
                    if n == 1 {
                        return (
                            StatusCode::TOO_MANY_REQUESTS,
                            [("content-type", "application/json")],
                            r#"{"error":{"code":"rate_limit_exceeded","message":"Rate limit exceeded"}}"#,
                        )
                            .into_response();
                    }
                    (
                        StatusCode::OK,
                        [("content-type", "application/json")],
                        r#"{"id":"chatcmpl_hb","object":"chat.completion","status":"completed","choices":[]}"#,
                    )
                        .into_response()
                }
            }),
        )
        .route(
            "/v1/responses",
            post(move || {
                let counter = resp_hb_counter.clone();
                async move {
                    let n = counter.fetch_add(1, Ordering::SeqCst) + 1;
                    if n == 1 {
                        return (
                            StatusCode::TOO_MANY_REQUESTS,
                            [("content-type", "application/json")],
                            r#"{"error":{"code":"rate_limit_exceeded","message":"Rate limit exceeded"}}"#,
                        )
                            .into_response();
                    }
                    // Attempt 2 returns HTTP 400 with buffered SSE error wire frames after heartbeat opened.
                    let buffered_sse_err = concat!(
                        "event: error\n",
                        "data: {\"type\":\"error\",\"error\":{\"code\":400,\"message\":\"Buffered SSE error after heartbeat\"}}\n\n"
                    );
                    Response::builder()
                        .status(StatusCode::BAD_REQUEST)
                        .header("content-type", "text/event-stream; charset=utf-8")
                        .body(axum::body::Body::from(buffered_sse_err))
                        .unwrap()
                }
            }),
        );

    let upstream_url = spawn_axum(upstream).await;
    let harness = start_proxy_with_codex_and_auto_retry(
        upstream_url,
        json!({
            "convertSseErrorsToResponseFailed": true,
            "heartbeatIntervalMs": 30
        }),
        json!({
            "baseDelayMs": 120,
            "heartbeatIntervalMs": 30,
            "respectRetryAfter": false
        }),
        None,
    )
    .await;

    // Part A: /v1/chat/completions SSE `event: error` MUST NOT be rewritten to `response.failed`.
    let chat_sse_resp = harness
        .client
        .post(format!("{}/v1/chat/completions", harness.proxy_base_url))
        .header("content-type", "application/json")
        .header("accept", "text/event-stream")
        .header("x-test-mode", "sse_error")
        .body(r#"{"model":"gpt-4o","stream":true,"messages":[{"role":"user","content":"hi"}]}"#)
        .send()
        .await
        .expect("chat completions SSE request should succeed");

    assert_eq!(chat_sse_resp.status(), StatusCode::OK);
    let chat_sse_text = chat_sse_resp.text().await.expect("read chat SSE text");
    assert!(
        chat_sse_text.contains("event: error")
            && chat_sse_text.contains("Chat completions stream error"),
        "expected original /v1/chat/completions SSE error event to pass through untouched, got: {chat_sse_text}"
    );
    assert!(
        !chat_sse_text.contains("response.failed"),
        "/v1/chat/completions SSE stream must NEVER be rewritten to response.failed, got: {chat_sse_text}"
    );

    // Part B: /v1/chat/completions post-heartbeat JSON response MUST NOT be converted to Responses API events.
    let chat_hb_resp = harness
        .client
        .post(format!("{}/v1/chat/completions", harness.proxy_base_url))
        .header("content-type", "application/json")
        .header("accept", "text/event-stream")
        .header("x-test-mode", "heartbeat_json")
        .body(r#"{"model":"gpt-4o","stream":true,"messages":[{"role":"user","content":"hi"}]}"#)
        .send()
        .await
        .expect("chat completions heartbeat request should succeed");

    assert_eq!(chat_hb_resp.status(), StatusCode::OK);
    let chat_hb_text = chat_hb_resp.text().await.expect("read chat heartbeat SSE");
    assert_eq!(chat_hb_hits.load(Ordering::SeqCst), 2);
    assert!(
        !chat_hb_text.contains("response.completed") && !chat_hb_text.contains("response.failed"),
        "/v1/chat/completions post-heartbeat response must NOT emit Responses API events, got: {chat_hb_text}"
    );

    // Part C: /v1/responses post-heartbeat buffered SSE 4xx error frame converts cleanly via failedSseEvent.
    let resp_hb = harness
        .client
        .post(format!("{}/v1/responses", harness.proxy_base_url))
        .header("content-type", "application/json")
        .header("accept", "text/event-stream")
        .body(r#"{"model":"gpt-5","stream":true,"input":"hi"}"#)
        .send()
        .await
        .expect("responses buffered SSE error request should succeed");

    assert_eq!(resp_hb.status(), StatusCode::OK);
    let resp_hb_text = resp_hb.text().await.expect("read responses heartbeat SSE");
    assert_eq!(resp_hb_hits.load(Ordering::SeqCst), 2);
    assert!(
        resp_hb_text.contains("event: ping"),
        "expected SSE ping heartbeat before buffered error, got: {resp_hb_text}"
    );

    let failed_data_line = resp_hb_text
        .split("\n\n")
        .find(|frame| frame.contains("event: response.failed"))
        .and_then(|frame| {
            frame
                .lines()
                .find_map(|line| line.strip_prefix("data:").map(str::trim))
        })
        .unwrap_or_else(|| panic!("expected event: response.failed frame, got: {resp_hb_text}"));
    let failed_json: Value =
        serde_json::from_str(failed_data_line).expect("parse response.failed data JSON");
    assert_eq!(failed_json["type"], json!("response.failed"));
    assert_eq!(failed_json["response"]["error"]["code"], json!("400"));
    assert_eq!(
        failed_json["response"]["error"]["message"],
        json!("Buffered SSE error after heartbeat")
    );
    assert!(
        !failed_json["response"]["error"]["message"]
            .as_str()
            .unwrap_or("")
            .contains("event: error"),
        "error.message must NOT wrap raw SSE wire text, got: {failed_json}"
    );
}

#[tokio::test]
async fn ordinary_assistant_text_quoting_invalid_encrypted_content_does_not_trigger_retry() {
    let sse_hits = Arc::new(AtomicUsize::new(0));
    let sse_counter = sse_hits.clone();
    let json_hits = Arc::new(AtomicUsize::new(0));
    let json_counter = json_hits.clone();

    let upstream = Router::new().route(
        "/v1/responses",
        post(move |headers: HeaderMap| {
            let sse_c = sse_counter.clone();
            let json_c = json_counter.clone();
            async move {
                let mode = headers
                    .get("x-test-mode")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("sse_quote");
                if mode == "sse_quote" {
                    sse_c.fetch_add(1, Ordering::SeqCst);
                    let body = concat!(
                        "event: response.created\n",
                        "data: {\"type\":\"response.created\",\"response\":{\"id\":\"resp_quote_1\",\"status\":\"in_progress\"}}\n\n",
                        "event: response.output_text.delta\n",
                        "data: {\"type\":\"response.output_text.delta\",\"delta\":\"Error invalid_encrypted_content: encrypted content could not be verified\"}\n\n",
                        "event: response.completed\n",
                        "data: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp_quote_1\",\"status\":\"completed\",\"output\":[{\"type\":\"message\",\"role\":\"assistant\",\"content\":[{\"type\":\"output_text\",\"text\":\"Error invalid_encrypted_content: encrypted content could not be verified\"}]}]}}\n\n"
                    );
                    return Response::builder()
                        .status(StatusCode::OK)
                        .header("content-type", "text/event-stream")
                        .body(axum::body::Body::from(body))
                        .unwrap();
                }

                // HTTP 400 body quoting `invalid_encrypted_content` in assistant output text (NOT an error envelope).
                json_c.fetch_add(1, Ordering::SeqCst);
                (
                    StatusCode::BAD_REQUEST,
                    [("content-type", "application/json")],
                    r#"{"id":"resp_quote_400","status":"completed","output":[{"type":"message","role":"assistant","content":[{"type":"output_text","text":"invalid_encrypted_content: encrypted content could not be verified"}]}]}"#,
                )
                    .into_response()
            }
        }),
    );

    let upstream_url = spawn_axum(upstream).await;
    let harness = start_proxy_with_codex_and_auto_retry(
        upstream_url,
        json!({
            "maxEncryptedContentRetries": 2,
            "retryDelayMs": 10
        }),
        json!({
            "maxRetries": 2,
            "baseDelayMs": 10
        }),
        None,
    )
    .await;

    // Part A: SSE stream with assistant output quoting `invalid_encrypted_content` -> 1 hit, 0 retries.
    let sse_resp = harness
        .client
        .post(format!("{}/v1/responses", harness.proxy_base_url))
        .header("content-type", "application/json")
        .header("accept", "text/event-stream")
        .header("x-test-mode", "sse_quote")
        .body(r#"{"model":"gpt-5","stream":true,"input":"explain the error"}"#)
        .send()
        .await
        .expect("SSE quote request should succeed");

    assert_eq!(sse_resp.status(), StatusCode::OK);
    let sse_text = sse_resp.text().await.expect("read SSE quote response");
    assert!(sse_text.contains("invalid_encrypted_content"));
    assert_eq!(
        sse_hits.load(Ordering::SeqCst),
        1,
        "ordinary assistant SSE text quoting invalid_encrypted_content must NEVER trigger retry"
    );

    // Part B: Non-error envelope on HTTP 400 quoting `invalid_encrypted_content` -> classifyAttempt runs, 1 hit, 0 retries.
    let json_resp = harness
        .client
        .post(format!("{}/v1/responses", harness.proxy_base_url))
        .header("content-type", "application/json")
        .header("x-test-mode", "json_quote_400")
        .body(r#"{"model":"gpt-5","input":"explain the error"}"#)
        .send()
        .await
        .expect("JSON quote request should complete");

    assert_eq!(json_resp.status(), StatusCode::BAD_REQUEST);
    assert_eq!(
        json_hits.load(Ordering::SeqCst),
        1,
        "non-error payload quoting invalid_encrypted_content must NEVER trigger retry"
    );

    let logs = harness
        .db
        .query_logs(&LogQueryFilter::default())
        .expect("query logs");
    assert_eq!(logs.len(), 2);
    for row in &logs {
        assert_eq!(row.attempts, 1);
        assert_eq!(row.retries, 0);
    }
}

#[tokio::test]
async fn x_request_id_persisted_deterministically_across_multi_worker_quickjs_pool() {
    let upstream = Router::new().route(
        "/v1/responses",
        post(|headers: HeaderMap| async move {
            let req_tag = headers
                .get("x-test-req-id")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("req_default_0000")
                .to_string();
            let mode = headers
                .get("x-test-mode")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("json");

            let mut resp_headers = HeaderMap::new();
            resp_headers.insert(
                "x-request-id",
                HeaderValue::from_str(&req_tag).expect("valid x-request-id header"),
            );
            resp_headers.insert(
                "set-cookie",
                HeaderValue::from_static("session=SUPER_SECRET_COOKIE_VALUE"),
            );

            if mode == "sse" {
                resp_headers.insert(
                    "content-type",
                    HeaderValue::from_static("text/event-stream"),
                );
                let body = concat!(
                    "event: response.created\n",
                    "data: {\"type\":\"response.created\",\"response\":{\"id\":\"resp_pool_sse\",\"status\":\"in_progress\"}}\n\n",
                    "event: response.completed\n",
                    "data: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp_pool_sse\",\"status\":\"completed\",\"output\":[]}}\n\n"
                );
                return (StatusCode::OK, resp_headers, body).into_response();
            }

            resp_headers.insert("content-type", HeaderValue::from_static("application/json"));
            (
                StatusCode::OK,
                resp_headers,
                r#"{"id":"resp_pool_json","object":"response","status":"completed","output":[]}"#,
            )
                .into_response()
        }),
    );

    let upstream_url = spawn_axum(upstream).await;
    // Use a 4-worker QuickJS pool so onRequest / onResponseHeaders / onResponseBody / onEnrichDiagnostics
    // execute on DIFFERENT workers in round-robin order.
    let harness = start_proxy_with_pool_size(
        upstream_url,
        json!({}),
        json!({}),
        None,
        Some(4),
    )
    .await;

    let mut expected_ids = HashSet::new();
    for i in 0..6 {
        let req_tag = format!("req_multiworker_pool_{i:02}");
        expected_ids.insert(req_tag.clone());
        let mode = if i % 2 == 0 { "json" } else { "sse" };

        let resp = harness
            .client
            .post(format!("{}/v1/responses", harness.proxy_base_url))
            .header("content-type", "application/json")
            .header("x-test-req-id", &req_tag)
            .header("x-test-mode", mode)
            .body(r#"{"model":"gpt-5","input":"hi"}"#)
            .send()
            .await
            .expect("multi-worker request should succeed");
        assert_eq!(resp.status(), StatusCode::OK);
        let _ = resp.text().await.expect("consume response body");
    }

    let logs = harness
        .db
        .query_logs(&LogQueryFilter::default())
        .expect("query logs");
    assert_eq!(logs.len(), 6);

    let mut observed_ids = HashSet::new();
    for row in &logs {
        let diag_raw = row
            .diagnostics_json
            .as_deref()
            .expect("diagnostics_json must be populated for every request");
        assert!(
            !diag_raw.contains("SUPER_SECRET_COOKIE_VALUE"),
            "sensitive set-cookie response header must never leak into diagnostics_json"
        );
        let diag: Value = serde_json::from_str(diag_raw).expect("parse diagnostics_json");
        let id = diag["upstreamRequestId"]
            .as_str()
            .unwrap_or_else(|| panic!("missing upstreamRequestId in diagnostics_json: {diag}"))
            .to_string();
        observed_ids.insert(id);
    }

    assert_eq!(
        observed_ids, expected_ids,
        "every request must deterministically persist x-request-id in diagnostics_json.upstreamRequestId across a 4-worker QuickJS pool"
    );
}
