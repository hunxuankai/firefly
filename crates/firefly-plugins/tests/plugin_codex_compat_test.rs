use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, RwLock};

use axum::Router;
use axum::body::Bytes;
use axum::extract::{OriginalUri, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use firefly_core::config::{AppConfig, AuthMode, SiteConfig, SitePluginBinding};
use firefly_core::db::{Database, LogQueryFilter};
use firefly_core::live::LiveStateManager;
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

    let manager = PluginManager::new(plugins_dir, config.clone(), deps)
        .await
        .expect("init PluginManager with embedded built-ins");

    let proxy_state = ProxyState {
        config,
        clients,
        db: db.clone(),
        live,
        dispatcher: Arc::new(manager.clone()),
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
