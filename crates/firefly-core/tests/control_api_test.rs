use std::collections::HashMap;
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use axum::Router;
use axum::extract::Query;
use axum::http::{HeaderMap, StatusCode};
use axum::routing::{get, head, post};
use firefly_core::client_source::ClientSource;
use firefly_core::config::{AppConfig, AuthMode, ConfigStore, RuntimeInfo, SiteConfig};
use firefly_core::control_api::{
    ControlState, NoopPluginAdmin, router as control_router, start_servers,
};
use firefly_core::db::{
    AttemptLogRow, Database, PluginExecutionRow, RequestLogRow, now_utc_timestamp,
};
use firefly_core::hooks::NoopDispatcher;
use firefly_core::live::{LivePatch, LiveStateManager};
use firefly_core::protocol::Protocol;
use firefly_core::proxy::SiteClientPool;
use futures::StreamExt;
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::net::TcpListener;

struct ControlHarness {
    _tmp: TempDir,
    base_url: String,
    token: String,
    state: ControlState,
    client: reqwest::Client,
}

async fn spawn_axum(app: Router) -> String {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind ephemeral port");
    let addr = listener.local_addr().expect("local addr");
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    format!("http://{addr}")
}

async fn spawn_control_api(initial_cfg: AppConfig) -> ControlHarness {
    let tmp = TempDir::new().expect("tempdir");
    let config_store = Arc::new(ConfigStore::new(tmp.path().to_path_buf()));
    config_store.save(&initial_cfg).expect("save initial config");
    let config = Arc::new(RwLock::new(initial_cfg));
    let clients = Arc::new(SiteClientPool::new());
    let db = Database::open(&tmp.path().join("data.db")).expect("open sqlite");
    let live = LiveStateManager::new(Some(tmp.path().join("live-status.json")));
    let token = "test-secret-token-0123456789abcdef".to_string();

    let state = ControlState {
        config_store,
        config,
        clients,
        db,
        live,
        dispatcher: Arc::new(NoopDispatcher),
        plugins: Arc::new(NoopPluginAdmin),
        auth_token: token.clone(),
        proxy_addr: "127.0.0.1:17890".to_string(),
        started_at: now_utc_timestamp(),
        started_instant: Instant::now(),
    };

    let base_url = spawn_axum(control_router(state.clone())).await;
    let client = reqwest::Client::builder()
        .no_proxy()
        .build()
        .expect("build reqwest client");

    ControlHarness {
        _tmp: tmp,
        base_url,
        token,
        state,
        client,
    }
}

#[tokio::test]
async fn bearer_auth_and_cors_enforcement() {
    let h = spawn_control_api(AppConfig::default()).await;

    // Missing Authorization header -> 401 with structured error envelope
    let resp = h
        .client
        .get(format!("{}/api/v1/system/info", h.base_url))
        .send()
        .await
        .expect("send request");
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    let body: Value = resp.json().await.expect("parse error json");
    assert_eq!(body["error"]["code"], "unauthorized");

    // Wrong bearer token -> 401
    let resp = h
        .client
        .get(format!("{}/api/v1/system/info", h.base_url))
        .bearer_auth("wrong-token")
        .send()
        .await
        .expect("send request");
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);

    // Query token MUST NOT work on non-SSE endpoints
    let resp = h
        .client
        .get(format!(
            "{}/api/v1/system/info?token={}",
            h.base_url, h.token
        ))
        .send()
        .await
        .expect("send request");
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);

    // Valid bearer token + Tauri origin -> 200 + CORS Allow-Origin echoed
    let resp = h
        .client
        .get(format!("{}/api/v1/system/info", h.base_url))
        .header("Origin", "http://tauri.localhost")
        .bearer_auth(&h.token)
        .send()
        .await
        .expect("send request");
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(
        resp.headers()
            .get("access-control-allow-origin")
            .and_then(|v| v.to_str().ok()),
        Some("http://tauri.localhost")
    );

    // Remote / spoofed origins must NOT get CORS allow-origin header
    for rejected_origin in [
        "https://evil.example.com",
        "http://localhost.evil.com",
        "http://evil.com@localhost",
        "http://user:pass@localhost:1420",
        "http://localhost/path",
        "http://localhost?foo=bar",
        "http://localhost#frag",
    ] {
        let resp = h
            .client
            .get(format!("{}/api/v1/system/info", h.base_url))
            .header("Origin", rejected_origin)
            .bearer_auth(&h.token)
            .send()
            .await
            .expect("send request");
        assert_eq!(resp.status(), StatusCode::OK);
        assert!(
            resp.headers().get("access-control-allow-origin").is_none(),
            "origin '{rejected_origin}' must not be allowed by CORS"
        );
    }
}

#[tokio::test]
async fn system_info_metrics_settings_and_reload() {
    let h = spawn_control_api(AppConfig::default()).await;

    // GET /api/v1/system/info
    let info: Value = h
        .client
        .get(format!("{}/api/v1/system/info", h.base_url))
        .bearer_auth(&h.token)
        .send()
        .await
        .expect("info")
        .json()
        .await
        .expect("json");
    assert_eq!(info["app"], "firefly");
    assert_eq!(info["displayName"], "萤火");
    assert_eq!(info["apiVersion"], "1.0");
    assert_eq!(info["proxyUrl"], "http://127.0.0.1:17890");
    let caps = info["capabilities"].as_array().expect("capabilities array");
    assert!(caps.iter().any(|c| c == "sdk.self_docs"));
    assert!(caps.iter().any(|c| c == "debug.replay"));

    // GET /api/v1/system/metrics
    let metrics: Value = h
        .client
        .get(format!("{}/api/v1/system/metrics", h.base_url))
        .bearer_auth(&h.token)
        .send()
        .await
        .expect("metrics")
        .json()
        .await
        .expect("json");
    assert!(metrics["rssBytes"].as_u64().unwrap_or(0) > 0);
    assert_eq!(metrics["activeRequests"], 0);
    assert_eq!(metrics["retryingRequests"], 0);
    assert!(metrics["today"].is_object());
    assert!(metrics["quickjs"].is_object());

    // PUT /api/v1/system/settings sets github_token & default_proxy_url
    let updated: Value = h
        .client
        .put(format!("{}/api/v1/system/settings", h.base_url))
        .bearer_auth(&h.token)
        .json(&json!({
            "proxy_port": 18890,
            "default_proxy_url": "http://127.0.0.1:7890",
            "lightweight_tray_mode": false,
            "github_token": "ghp_superSecretToken123456",
            "log_retention_days": 14,
            "log_max_rows": 5000
        }))
        .send()
        .await
        .expect("put settings")
        .json()
        .await
        .expect("json");
    assert_eq!(updated["proxy_port"], 18890);
    assert_eq!(updated["default_proxy_url"], "http://127.0.0.1:7890");
    assert_eq!(updated["lightweight_tray_mode"], false);
    assert_eq!(updated["has_github_token"], true);
    assert_eq!(updated["github_token_masked"], "ghp_****3456");
    assert!(updated.get("github_token").is_none());

    // Omitting github_token in subsequent PUT preserves existing secret
    let updated2: Value = h
        .client
        .put(format!("{}/api/v1/system/settings", h.base_url))
        .bearer_auth(&h.token)
        .json(&json!({
            "log_retention_days": 30,
            "default_proxy_url": null
        }))
        .send()
        .await
        .expect("put settings 2")
        .json()
        .await
        .expect("json");
    assert_eq!(updated2["log_retention_days"], 30);
    assert!(updated2["default_proxy_url"].is_null());
    assert_eq!(updated2["has_github_token"], true);
    assert_eq!(updated2["github_token_masked"], "ghp_****3456");

    // Explicit clear_github_token clears secret
    let updated3: Value = h
        .client
        .put(format!("{}/api/v1/system/settings", h.base_url))
        .bearer_auth(&h.token)
        .json(&json!({ "clear_github_token": true }))
        .send()
        .await
        .expect("clear token")
        .json()
        .await
        .expect("json");
    assert_eq!(updated3["has_github_token"], false);
    assert!(updated3["github_token_masked"].is_null());

    // Modify config.json on disk and call POST /api/v1/system/reload
    let mut disk_cfg = h.state.config_store.load_or_default().expect("load disk");
    disk_cfg.log_retention_days = 42;
    h.state.config_store.save(&disk_cfg).expect("save disk");

    let reload_res: Value = h
        .client
        .post(format!("{}/api/v1/system/reload", h.base_url))
        .bearer_auth(&h.token)
        .send()
        .await
        .expect("reload")
        .json()
        .await
        .expect("json");
    assert_eq!(reload_res["ok"], true);

    let after_reload: Value = h
        .client
        .get(format!("{}/api/v1/system/settings", h.base_url))
        .bearer_auth(&h.token)
        .send()
        .await
        .expect("get settings")
        .json()
        .await
        .expect("json");
    assert_eq!(after_reload["log_retention_days"], 42);
}

#[tokio::test]
async fn sites_crud_activate_and_probe() {
    // Local mock upstream that verifies UseSiteKey auth header on /v1/models
    let mock_upstream = Router::new()
        .route(
            "/v1/models",
            get(|headers: HeaderMap| async move {
                let auth = headers
                    .get("authorization")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("");
                if auth == "Bearer sk-upstream-secret-9999" {
                    (StatusCode::OK, axum::Json(json!({ "data": [] })))
                } else {
                    (
                        StatusCode::UNAUTHORIZED,
                        axum::Json(json!({ "error": "missing key" })),
                    )
                }
            }),
        )
        .route("/", head(|| async { StatusCode::OK }));
    let upstream_url = spawn_axum(mock_upstream).await;

    let h = spawn_control_api(AppConfig::default()).await;

    // Create site -> 201 Created, api_key masked & never leaked, accepts camelCase `pluginId`
    let create_resp = h
        .client
        .post(format!("{}/api/v1/sites", h.base_url))
        .bearer_auth(&h.token)
        .json(&json!({
            "id": "demo-site",
            "name": "Demo Upstream",
            "base_url": upstream_url,
            "protocols": ["openai", "anthropic"],
            "auth_mode": "use_site_key",
            "api_key": "sk-upstream-secret-9999",
            "plugins": [
                {
                    "pluginId": "auto-retry",
                    "enabled": true,
                    "config": { "maxTotalRetries": 5 }
                }
            ]
        }))
        .send()
        .await
        .expect("create site");
    assert_eq!(create_resp.status(), StatusCode::CREATED);
    let created: Value = create_resp.json().await.expect("json");
    assert_eq!(created["id"], "demo-site");
    assert_eq!(created["has_api_key"], true);
    assert_eq!(created["api_key_masked"], "sk-u****9999");
    assert!(created.get("api_key").is_none());
    assert_eq!(created["plugins"][0]["plugin_id"], "auto-retry");
    assert_eq!(created["plugins"][0]["enabled"], true);
    assert_eq!(created["plugins"][0]["config"]["maxTotalRetries"], 5);

    // Duplicate ID -> 409 Conflict
    let dup_resp = h
        .client
        .post(format!("{}/api/v1/sites", h.base_url))
        .bearer_auth(&h.token)
        .json(&json!({
            "id": "demo-site",
            "name": "Duplicate",
            "base_url": upstream_url
        }))
        .send()
        .await
        .expect("dup site");
    assert_eq!(dup_resp.status(), StatusCode::CONFLICT);

    // Invalid URL scheme -> 400 Bad Request
    let bad_url_resp = h
        .client
        .post(format!("{}/api/v1/sites", h.base_url))
        .bearer_auth(&h.token)
        .json(&json!({
            "id": "bad-site",
            "name": "Bad",
            "base_url": "ftp://example.com"
        }))
        .send()
        .await
        .expect("bad url");
    assert_eq!(bad_url_resp.status(), StatusCode::BAD_REQUEST);

    // Activate site
    let act_resp: Value = h
        .client
        .post(format!("{}/api/v1/sites/demo-site/activate", h.base_url))
        .bearer_auth(&h.token)
        .send()
        .await
        .expect("activate")
        .json()
        .await
        .expect("json");
    assert_eq!(act_resp["activeSiteId"], "demo-site");

    // Probe site -> 200 OK with ok: true
    let probe: Value = h
        .client
        .post(format!("{}/api/v1/sites/demo-site/probe", h.base_url))
        .bearer_auth(&h.token)
        .send()
        .await
        .expect("probe")
        .json()
        .await
        .expect("json");
    assert_eq!(probe["ok"], true);
    assert_eq!(probe["status"], 200);
    assert!(probe["error"].is_null());

    // Update site omitting api_key -> preserves existing secret
    let updated: Value = h
        .client
        .put(format!("{}/api/v1/sites/demo-site", h.base_url))
        .bearer_auth(&h.token)
        .json(&json!({ "name": "Renamed Site" }))
        .send()
        .await
        .expect("update")
        .json()
        .await
        .expect("json");
    assert_eq!(updated["name"], "Renamed Site");
    assert_eq!(updated["has_api_key"], true);
    assert_eq!(updated["api_key_masked"], "sk-u****9999");

    // Explicit clear_api_key clears key
    let cleared: Value = h
        .client
        .put(format!("{}/api/v1/sites/demo-site", h.base_url))
        .bearer_auth(&h.token)
        .json(&json!({ "clear_api_key": true }))
        .send()
        .await
        .expect("clear key")
        .json()
        .await
        .expect("json");
    assert_eq!(cleared["has_api_key"], false);
    assert!(cleared["api_key_masked"].is_null());

    // Delete active site clears activeSiteId
    let del_resp: Value = h
        .client
        .delete(format!("{}/api/v1/sites/demo-site", h.base_url))
        .bearer_auth(&h.token)
        .send()
        .await
        .expect("delete")
        .json()
        .await
        .expect("json");
    assert_eq!(del_resp["deleted"], true);

    let list_after: Value = h
        .client
        .get(format!("{}/api/v1/sites", h.base_url))
        .bearer_auth(&h.token)
        .send()
        .await
        .expect("list")
        .json()
        .await
        .expect("json");
    assert!(list_after["sites"].as_array().unwrap().is_empty());
    assert!(list_after["activeSiteId"].is_null());
}

#[tokio::test]
async fn live_snapshot_controls_and_sse_stream() {
    let h = spawn_control_api(AppConfig::default()).await;

    // Connect to /api/v1/live/stream using ?token= query parameter (for browser EventSource)
    let sse_resp = h
        .client
        .get(format!(
            "{}/api/v1/live/stream?token={}",
            h.base_url, h.token
        ))
        .send()
        .await
        .expect("connect sse");
    assert_eq!(sse_resp.status(), StatusCode::OK);
    let mut stream = sse_resp.bytes_stream();

    // First chunk should contain the initial `event: snapshot`
    let first_chunk = tokio::time::timeout(Duration::from_secs(3), stream.next())
        .await
        .expect("sse snapshot timeout")
        .expect("sse chunk")
        .expect("chunk bytes");
    let first_text = String::from_utf8_lossy(&first_chunk);
    assert!(
        first_text.contains("event: snapshot"),
        "expected snapshot event, got: {first_text}"
    );

    // Register an active request and put it in retrying phase
    let mut guard = h
        .state
        .live
        .register("req-live-1", "site-a", "Site A", Protocol::Anthropic, "/v1/messages");
    h.state.live.update(
        "req-live-1",
        LivePatch {
            phase: Some("retrying".to_string()),
            attempt: Some(2),
            retries: Some(1),
            retry_in_ms: Some(15_000),
            ..LivePatch::default()
        },
    );

    // GET /api/v1/live reflects the active retrying request
    let snap: Value = h
        .client
        .get(format!("{}/api/v1/live", h.base_url))
        .bearer_auth(&h.token)
        .send()
        .await
        .expect("get live")
        .json()
        .await
        .expect("json");
    assert_eq!(snap["active_count"], 1);
    assert_eq!(snap["retrying_count"], 1);
    assert_eq!(snap["requests"][0]["request_id"], "req-live-1");

    // POST /api/v1/live/req-live-1/retry-now wakes retry_notify
    let retry_notify = guard.retry_notify();
    let notified = retry_notify.notified();
    let retry_resp = h
        .client
        .post(format!("{}/api/v1/live/req-live-1/retry-now", h.base_url))
        .bearer_auth(&h.token)
        .send()
        .await
        .expect("retry-now");
    assert_eq!(retry_resp.status(), StatusCode::OK);
    tokio::time::timeout(Duration::from_secs(2), notified)
        .await
        .expect("retry_notify should be woken");

    // POST /api/v1/live/req-live-1/cancel triggers CancellationToken
    let cancel_token = guard.cancel_token();
    assert!(!cancel_token.is_cancelled());
    let cancel_resp = h
        .client
        .post(format!("{}/api/v1/live/req-live-1/cancel", h.base_url))
        .bearer_auth(&h.token)
        .send()
        .await
        .expect("cancel");
    assert_eq!(cancel_resp.status(), StatusCode::OK);
    assert!(cancel_token.is_cancelled());

    guard.mark_finished(Some(499));

    // Read subsequent SSE chunks and verify started/updated/finished events arrived
    let mut collected = String::new();
    for _ in 0..8 {
        match tokio::time::timeout(Duration::from_secs(2), stream.next()).await {
            Ok(Some(Ok(bytes))) => {
                collected.push_str(&String::from_utf8_lossy(&bytes));
                if collected.contains("event: started")
                    && collected.contains("event: updated")
                    && collected.contains("event: finished")
                {
                    break;
                }
            }
            _ => break,
        }
    }
    assert!(
        collected.contains("event: started"),
        "expected started event in: {collected}"
    );
    assert!(
        collected.contains("event: updated"),
        "expected updated event in: {collected}"
    );
    assert!(
        collected.contains("event: finished"),
        "expected finished event in: {collected}"
    );
}

#[tokio::test]
async fn logs_query_trace_delete_and_debug_replay() {
    // Spawn a mock upstream for live replay (`dryRun: false`)
    let mock_upstream = Router::new().route(
        "/v1/messages",
        post(|| async {
            (
                StatusCode::OK,
                axum::Json(json!({ "id": "msg_replayed", "ok": true })),
            )
        }),
    );
    let upstream_url = spawn_axum(mock_upstream).await;

    let initial_cfg = AppConfig {
        active_site_id: Some("alpha".to_string()),
        sites: vec![SiteConfig {
            id: "alpha".to_string(),
            name: "Alpha".to_string(),
            base_url: upstream_url,
            protocols: vec!["anthropic".to_string()],
            auth_mode: AuthMode::Passthrough,
            api_key: None,
            proxy_url: None,
            plugins: Vec::new(),
        }],
        ..AppConfig::default()
    };

    let h = spawn_control_api(initial_cfg).await;

    // Seed two request traces into SQLite
    let mut row1 = RequestLogRow::stub("req-100", "alpha", 200);
    row1.retries = 2;
    row1.attempts = 3;
    row1.session_id = Some("sess-xyz".to_string());
    row1.replay_payload_json = Some(
        json!({
            "method": "POST",
            "path": "/v1/messages",
            "query": null,
            "headers": { "content-type": "application/json" },
            "body": { "model": "claude-sonnet-4-5", "max_tokens": 16 }
        })
        .to_string(),
    );

    let attempt1 = AttemptLogRow {
        id: None,
        request_id: "req-100".to_string(),
        attempt: 1,
        started_at: now_utc_timestamp(),
        duration_ms: 45,
        connection_phase: Some("headers".to_string()),
        reused_socket: Some(false),
        upstream_response_received: true,
        upstream_status: Some(429),
        last_upstream_event: None,
        last_upstream_event_age_ms: None,
        retry_reason: Some("http_429".to_string()),
        retry_delay_ms: Some(1000),
        stop_reason: None,
        error_code: None,
    };
    let exec1 = PluginExecutionRow {
        id: None,
        request_id: "req-100".to_string(),
        plugin_id: "auto-retry".to_string(),
        hook: "classifyAttempt".to_string(),
        duration_ms: 2,
        action: "retry".to_string(),
        error: None,
        created_at: now_utc_timestamp(),
    };
    h.state
        .db
        .insert_request_trace_batch(&row1, &[attempt1], &[exec1])
        .expect("insert trace 1");

    let row2 = RequestLogRow::stub("req-200", "beta", 500);
    h.state
        .db
        .insert_request_log(&row2)
        .expect("insert trace 2");

    // Query filtered logs
    let filtered: Value = h
        .client
        .get(format!(
            "{}/api/v1/logs?site=alpha&retriedOnly=true&plugin=auto-retry&session=sess-xyz",
            h.base_url
        ))
        .bearer_auth(&h.token)
        .send()
        .await
        .expect("query logs")
        .json()
        .await
        .expect("json");
    let items = filtered["items"].as_array().expect("items array");
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["id"], "req-100");

    // Fetch full trace
    let trace: Value = h
        .client
        .get(format!("{}/api/v1/logs/req-100", h.base_url))
        .bearer_auth(&h.token)
        .send()
        .await
        .expect("get trace")
        .json()
        .await
        .expect("json");
    assert_eq!(trace["request"]["id"], "req-100");
    assert_eq!(trace["attempts"].as_array().unwrap().len(), 1);
    assert_eq!(trace["plugin_executions"].as_array().unwrap().len(), 1);

    // Missing trace -> 404
    let missing = h
        .client
        .get(format!("{}/api/v1/logs/does-not-exist", h.base_url))
        .bearer_auth(&h.token)
        .send()
        .await
        .expect("missing trace");
    assert_eq!(missing.status(), StatusCode::NOT_FOUND);

    // Replay req-100 in dryRun: false mode (dispatches through proxy::router via oneshot!)
    let replay: Value = h
        .client
        .post(format!("{}/api/v1/debug/replay", h.base_url))
        .bearer_auth(&h.token)
        .json(&json!({
            "requestId": "req-100",
            "dryRun": false
        }))
        .send()
        .await
        .expect("replay")
        .json()
        .await
        .expect("json");
    assert_eq!(replay["originalRequestId"], "req-100");
    assert_eq!(replay["original"]["status"], 200);
    assert_eq!(replay["replay"]["dryRun"], false);
    assert_eq!(replay["replay"]["upstreamResponse"]["status"], 200);
    assert_eq!(
        replay["replay"]["upstreamResponse"]["bodyJson"]["id"],
        "msg_replayed"
    );

    // DELETE /api/v1/logs clears all logs
    let cleared: Value = h
        .client
        .delete(format!("{}/api/v1/logs", h.base_url))
        .bearer_auth(&h.token)
        .send()
        .await
        .expect("delete logs")
        .json()
        .await
        .expect("json");
    assert!(cleared["deleted"].as_u64().unwrap_or(0) >= 2);
}

#[tokio::test]
async fn start_servers_writes_and_cleans_up_runtime_json() {
    let tmp = TempDir::new().expect("tempdir");
    let config_store = Arc::new(ConfigStore::new(tmp.path().to_path_buf()));
    let cfg = AppConfig {
        proxy_port: 0,
        control_port: 0,
        ..AppConfig::default()
    };
    let config = Arc::new(RwLock::new(cfg));
    let clients = Arc::new(SiteClientPool::new());
    let db = Database::open(&tmp.path().join("data.db")).expect("db");
    let live = LiveStateManager::new(Some(tmp.path().join("live-status.json")));

    let bundle = start_servers(
        config_store,
        config,
        clients,
        db,
        live,
        Arc::new(NoopDispatcher),
        Arc::new(NoopPluginAdmin),
    )
    .await
    .expect("start servers");

    let on_disk = RuntimeInfo::read_from_dir(tmp.path()).expect("read runtime.json");
    assert_eq!(on_disk.proxy_port, bundle.proxy_addr.port());
    assert_eq!(on_disk.control_port, bundle.control_addr.port());
    assert_eq!(on_disk.token, bundle.runtime_info.token);

    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let resp = client
        .get(format!("http://{}/api/v1/system/info", bundle.control_addr))
        .bearer_auth(&on_disk.token)
        .send()
        .await
        .expect("call started control api");
    assert_eq!(resp.status(), StatusCode::OK);

    bundle.shutdown().await;
    assert!(!RuntimeInfo::path_in_dir(tmp.path()).exists());
}

#[tokio::test]
async fn debug_test_pipeline_truncates_oversized_response_and_splits_embedded_query() {
    const TWO_MIB: usize = 2 * 1024 * 1024;
    let oversized_payload = "A".repeat(TWO_MIB + 4096);

    let mock_upstream = Router::new()
        .route(
            "/v1/large",
            post(move || {
                let body = oversized_payload.clone();
                async move { (StatusCode::OK, [("content-type", "text/plain")], body) }
            }),
        )
        .route(
            "/v1/messages",
            post(|uri: axum::http::Uri| async move {
                let query = uri.query().unwrap_or("").to_string();
                (
                    StatusCode::OK,
                    axum::Json(json!({ "query": query })),
                )
            }),
        );
    let upstream_url = spawn_axum(mock_upstream).await;

    let initial_cfg = AppConfig {
        active_site_id: Some("alpha".to_string()),
        sites: vec![SiteConfig {
            id: "alpha".to_string(),
            name: "Alpha".to_string(),
            base_url: upstream_url,
            protocols: vec!["anthropic".to_string()],
            auth_mode: AuthMode::Passthrough,
            api_key: None,
            proxy_url: None,
            plugins: Vec::new(),
        }],
        ..AppConfig::default()
    };

    let h = spawn_control_api(initial_cfg).await;

    // 1. Oversized (> 2 MiB) upstream response returns captured prefix + truncated: true
    let large_res: Value = h
        .client
        .post(format!("{}/api/v1/debug/test-pipeline", h.base_url))
        .bearer_auth(&h.token)
        .json(&json!({
            "siteId": "alpha",
            "method": "POST",
            "path": "/v1/large",
            "executeUpstream": true
        }))
        .send()
        .await
        .expect("large pipeline")
        .json()
        .await
        .expect("json");
    assert_eq!(large_res["upstreamResponse"]["status"], 200);
    assert_eq!(large_res["upstreamResponse"]["truncated"], true);
    let body_text = large_res["upstreamResponse"]["bodyText"]
        .as_str()
        .expect("bodyText string");
    assert_eq!(body_text.len(), TWO_MIB);
    assert!(body_text.bytes().all(|b| b == b'A'));
    assert!(large_res["upstreamResponse"]["bodyJson"].is_null());

    // 2. Embedded ?query in path combines cleanly with explicit query (no double '?')
    let query_res: Value = h
        .client
        .post(format!("{}/api/v1/debug/test-pipeline", h.base_url))
        .bearer_auth(&h.token)
        .json(&json!({
            "siteId": "alpha",
            "method": "POST",
            "path": "/v1/messages?a=1",
            "query": "b=2",
            "executeUpstream": true
        }))
        .send()
        .await
        .expect("query pipeline")
        .json()
        .await
        .expect("json");
    assert_eq!(query_res["protocol"], "anthropic");
    assert_eq!(query_res["upstreamResponse"]["status"], 200);
    assert_eq!(query_res["upstreamResponse"]["truncated"], false);
    assert_eq!(query_res["upstreamResponse"]["bodyJson"]["query"], "a=1&b=2");
}

#[tokio::test]
async fn real_loopback_proxy_request_populates_terminal_tasks_and_supports_log_filters() {
    let mock_upstream = Router::new()
        .route(
            "/v1/messages",
            post(|headers: HeaderMap| async move {
                assert!(
                    headers.get("x-firefly-terminal").is_none(),
                    "X-Firefly-Terminal must be stripped before forwarding upstream"
                );
                (
                    StatusCode::OK,
                    axum::Json(json!({
                        "id": "msg_fast",
                        "type": "message",
                        "content": [{ "type": "text", "text": "fast ok" }]
                    })),
                )
            }),
        )
        .route(
            "/v1/messages/slow",
            post(
                |headers: HeaderMap, Query(params): Query<HashMap<String, String>>| async move {
                    assert!(
                        headers.get("x-firefly-terminal").is_none(),
                        "X-Firefly-Terminal must be stripped before forwarding upstream"
                    );
                    let delay_ms = params
                        .get("delay_ms")
                        .and_then(|v| v.parse::<u64>().ok())
                        .unwrap_or(200);
                    tokio::time::sleep(Duration::from_millis(delay_ms)).await;
                    (
                        StatusCode::OK,
                        axum::Json(json!({
                            "id": "msg_slow",
                            "type": "message",
                            "content": [{ "type": "text", "text": "slow ok" }]
                        })),
                    )
                },
            ),
        );

    let upstream_listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind mock upstream");
    let upstream_addr = upstream_listener.local_addr().expect("upstream local addr");
    let upstream_task = tokio::spawn(async move {
        let _ = axum::serve(upstream_listener, mock_upstream).await;
    });

    let tmp = TempDir::new().expect("tempdir");
    let config_store = Arc::new(ConfigStore::new(tmp.path().to_path_buf()));
    let cfg = AppConfig {
        proxy_host: "127.0.0.1".to_string(),
        proxy_port: 0,
        control_port: 0,
        active_site_id: Some("alpha".to_string()),
        sites: vec![SiteConfig {
            id: "alpha".to_string(),
            name: "Alpha".to_string(),
            base_url: format!("http://{upstream_addr}"),
            protocols: vec!["anthropic".to_string()],
            auth_mode: AuthMode::Passthrough,
            api_key: None,
            proxy_url: None,
            plugins: Vec::new(),
        }],
        ..AppConfig::default()
    };
    config_store.save(&cfg).expect("save config");
    let config = Arc::new(RwLock::new(cfg));
    let clients = Arc::new(SiteClientPool::new());
    let db = Database::open(&tmp.path().join("data.db")).expect("open sqlite");
    let live = LiveStateManager::new(Some(tmp.path().join("live-status.json")));

    let bundle = start_servers(
        config_store,
        config,
        clients,
        db,
        live,
        Arc::new(NoopDispatcher),
        Arc::new(NoopPluginAdmin),
    )
    .await
    .expect("start servers");

    let client = reqwest::Client::builder()
        .no_proxy()
        .build()
        .expect("build reqwest client");
    let token = bundle.runtime_info.token.clone();
    let control_base = format!("http://{}", bundle.control_addr);
    let proxy_base = format!("http://{}", bundle.proxy_addr);

    // 1. Real loopback POST through proxy without custom header -> true OS TCP->PID resolution.
    let first_resp = client
        .post(format!("{proxy_base}/v1/messages"))
        .json(&json!({
            "model": "claude-3-5-sonnet",
            "max_tokens": 16,
            "messages": [{ "role": "user", "content": "ping" }]
        }))
        .send()
        .await
        .expect("send first proxy request");
    assert_eq!(first_resp.status(), StatusCode::OK);
    let first_body: Value = first_resp.json().await.expect("parse first proxy response");
    assert_eq!(first_body["id"], "msg_fast");

    // 2. Query /api/v1/terminals/tasks?window=24h&sort=span_desc and verify PID attribution
    // immediately on the very first request (no cold-start retry sleep).
    let tasks_resp: Value = client
        .get(format!(
            "{control_base}/api/v1/terminals/tasks?window=24h&sort=span_desc"
        ))
        .bearer_auth(&token)
        .send()
        .await
        .expect("get terminal tasks")
        .json()
        .await
        .expect("parse terminal tasks json");

    assert_eq!(tasks_resp["window"], "24h");
    assert_eq!(tasks_resp["sort"], "span_desc");
    assert_eq!(tasks_resp["idleGapMs"], 300_000);
    assert_eq!(tasks_resp["activeTerminals"], 0);
    let items = tasks_resp["items"].as_array().expect("items array");
    assert_eq!(items.len(), 1);

    let current_pid = std::process::id();
    assert_eq!(items[0]["client_pid"], current_pid);
    assert_eq!(items[0]["request_count"], 1);
    let pid_terminal_key = items[0]["terminal_key"]
        .as_str()
        .expect("terminal_key string")
        .to_string();
    assert!(
        pid_terminal_key.starts_with(&format!("pid:{current_pid}:")),
        "expected terminal_key starting with 'pid:{current_pid}:', got '{pid_terminal_key}'"
    );
    let first_title = items[0]["client_title"]
        .as_str()
        .expect("client_title string");
    assert!(!first_title.trim().is_empty(), "client_title must be non-empty");
    let first_duration_ms = items[0]["model_duration_ms"]
        .as_i64()
        .unwrap_or(0)
        .max(0) as u64;
    let slow_delay_ms = first_duration_ms.saturating_add(150).max(200);

    // 3. Send a second (deterministically slower) request with explicit X-Firefly-Terminal header.
    let second_resp = client
        .post(format!(
            "{proxy_base}/v1/messages/slow?delay_ms={slow_delay_ms}"
        ))
        .header("X-Firefly-Terminal", "Slow Custom Task")
        .json(&json!({
            "model": "claude-3-5-sonnet",
            "max_tokens": 16,
            "messages": [{ "role": "user", "content": "slow ping" }]
        }))
        .send()
        .await
        .expect("send second proxy request");
    assert_eq!(second_resp.status(), StatusCode::OK);
    let second_body: Value = second_resp
        .json()
        .await
        .expect("parse second proxy response");
    assert_eq!(second_body["id"], "msg_slow");

    // 4. Verify /api/v1/terminals/tasks now returns both terminals (using window=24h to avoid
    // midnight rollover flake) and supports model_desc, window=today, and since.
    let tasks_model_desc: Value = client
        .get(format!(
            "{control_base}/api/v1/terminals/tasks?window=24h&sort=model_desc"
        ))
        .bearer_auth(&token)
        .send()
        .await
        .expect("get terminal tasks model_desc")
        .json()
        .await
        .expect("parse json");
    assert_eq!(tasks_model_desc["window"], "24h");
    assert_eq!(tasks_model_desc["sort"], "model_desc");
    let model_items = tasks_model_desc["items"].as_array().expect("items array");
    assert_eq!(model_items.len(), 2);
    assert_eq!(model_items[0]["terminal_key"], "header:Slow Custom Task");
    assert_eq!(model_items[0]["client_title"], "Slow Custom Task");
    assert!(
        model_items[0]["model_duration_ms"].as_i64().unwrap_or(0)
            > model_items[1]["model_duration_ms"].as_i64().unwrap_or(0),
        "model_desc must order tasks by model_duration_ms descending"
    );

    // Verify window=today returns 200 OK with valid JSON envelope.
    let today_resp = client
        .get(format!("{control_base}/api/v1/terminals/tasks?window=today"))
        .bearer_auth(&token)
        .send()
        .await
        .expect("get terminal tasks today");
    assert_eq!(today_resp.status(), StatusCode::OK);
    let today_json: Value = today_resp.json().await.expect("parse today json");
    assert_eq!(today_json["window"], "today");
    assert_eq!(today_json["sort"], "span_desc");
    assert_eq!(today_json["idleGapMs"], 300_000);
    assert!(today_json["activeTerminals"].is_u64());
    assert!(today_json["items"].is_array());

    // Explicit future `since` filters out completed tasks.
    let future_tasks: Value = client
        .get(format!("{control_base}/api/v1/terminals/tasks"))
        .query(&[("since", "2099-01-01T00:00:00+08:00")])
        .bearer_auth(&token)
        .send()
        .await
        .expect("get future terminal tasks")
        .json()
        .await
        .expect("parse json");
    assert_eq!(
        future_tasks["items"].as_array().expect("items array").len(),
        0
    );

    // 5. Verify /api/v1/logs sorting (duration_desc) and filters (terminal_key, client, camelCase aliases).
    let sorted_logs: Value = client
        .get(format!("{control_base}/api/v1/logs?sort=duration_desc"))
        .bearer_auth(&token)
        .send()
        .await
        .expect("get sorted logs")
        .json()
        .await
        .expect("parse json");
    let sorted_items = sorted_logs["items"].as_array().expect("items array");
    assert_eq!(sorted_items.len(), 2);
    assert_eq!(sorted_items[0]["terminal_key"], "header:Slow Custom Task");
    assert!(
        sorted_items[0]["duration_ms"].as_i64().unwrap_or(0)
            >= sorted_items[1]["duration_ms"].as_i64().unwrap_or(0)
    );

    let filtered_by_terminal: Value = client
        .get(format!("{control_base}/api/v1/logs"))
        .query(&[
            ("terminal_key", pid_terminal_key.as_str()),
            ("sort", "duration_desc"),
        ])
        .bearer_auth(&token)
        .send()
        .await
        .expect("filter logs by terminal_key")
        .json()
        .await
        .expect("parse json");
    let terminal_items = filtered_by_terminal["items"]
        .as_array()
        .expect("items array");
    assert_eq!(terminal_items.len(), 1);
    assert_eq!(terminal_items[0]["terminal_key"], pid_terminal_key);

    let filtered_by_client: Value = client
        .get(format!("{control_base}/api/v1/logs"))
        .query(&[("client", "Slow Custom")])
        .bearer_auth(&token)
        .send()
        .await
        .expect("filter logs by client")
        .json()
        .await
        .expect("parse json");
    let client_items = filtered_by_client["items"].as_array().expect("items array");
    assert_eq!(client_items.len(), 1);
    assert_eq!(client_items[0]["terminal_key"], "header:Slow Custom Task");

    let filtered_by_camel_aliases: Value = client
        .get(format!("{control_base}/api/v1/logs"))
        .query(&[
            ("terminalKey", "header:Slow Custom Task"),
            ("clientQuery", "slow custom"),
            ("sort", "created_desc"),
        ])
        .bearer_auth(&token)
        .send()
        .await
        .expect("filter logs by camelCase aliases")
        .json()
        .await
        .expect("parse json");
    assert_eq!(
        filtered_by_camel_aliases["items"]
            .as_array()
            .expect("items array")
            .len(),
        1
    );

    // 6. Verify 400 validation errors on /api/v1/logs and /api/v1/terminals/tasks.
    let bad_log_sort = client
        .get(format!("{control_base}/api/v1/logs?sort=bogus"))
        .bearer_auth(&token)
        .send()
        .await
        .expect("bad log sort");
    assert_eq!(bad_log_sort.status(), StatusCode::BAD_REQUEST);
    let body: Value = bad_log_sort.json().await.expect("parse error json");
    assert_eq!(body["error"]["code"], "invalid_sort");

    let bad_window = client
        .get(format!(
            "{control_base}/api/v1/terminals/tasks?window=forever"
        ))
        .bearer_auth(&token)
        .send()
        .await
        .expect("bad window");
    assert_eq!(bad_window.status(), StatusCode::BAD_REQUEST);
    let body: Value = bad_window.json().await.expect("parse error json");
    assert_eq!(body["error"]["code"], "invalid_window");

    let bad_window_with_valid_since = client
        .get(format!(
            "{control_base}/api/v1/terminals/tasks?window=forever&since=2025-01-01T00:00:00Z"
        ))
        .bearer_auth(&token)
        .send()
        .await
        .expect("bad window with valid since");
    assert_eq!(bad_window_with_valid_since.status(), StatusCode::BAD_REQUEST);
    let body: Value = bad_window_with_valid_since
        .json()
        .await
        .expect("parse error json");
    assert_eq!(body["error"]["code"], "invalid_window");

    let bad_task_sort = client
        .get(format!("{control_base}/api/v1/terminals/tasks?sort=bogus"))
        .bearer_auth(&token)
        .send()
        .await
        .expect("bad task sort");
    assert_eq!(bad_task_sort.status(), StatusCode::BAD_REQUEST);
    let body: Value = bad_task_sort.json().await.expect("parse error json");
    assert_eq!(body["error"]["code"], "invalid_sort");

    let bad_since = client
        .get(format!(
            "{control_base}/api/v1/terminals/tasks?since=not-a-date"
        ))
        .bearer_auth(&token)
        .send()
        .await
        .expect("bad since");
    assert_eq!(bad_since.status(), StatusCode::BAD_REQUEST);
    let body: Value = bad_since.json().await.expect("parse error json");
    assert_eq!(body["error"]["code"], "invalid_since");

    bundle.shutdown().await;
    upstream_task.abort();
}

#[tokio::test]
async fn terminal_tasks_merges_live_active_requests_and_respects_window_and_limit() {
    let h = spawn_control_api(AppConfig::default()).await;

    // Insert a completed terminal request log.
    let mut completed = RequestLogRow::stub("req-completed-term", "alpha", 200);
    completed.duration_ms = 2_500;
    completed.terminal_key = Some("header:Completed Task".to_string());
    completed.client_title = Some("Completed Task".to_string());
    completed.client_title_is_explicit = true;
    h.state
        .db
        .insert_request_log(&completed)
        .expect("insert completed terminal log");

    // Register 2 active in-flight requests from 2 distinct terminals.
    let mut guard1 = h.state.live.register(
        "req-active-term-1",
        "alpha",
        "Alpha",
        Protocol::Anthropic,
        "/v1/messages",
    );
    let source1 = ClientSource {
        terminal_key: "pid:111:1".to_string(),
        client_title: "Active Terminal One".to_string(),
        client_title_is_explicit: true,
        client_app: Some("Windows Terminal".to_string()),
        client_cwd: None,
        client_pid: Some(111),
    };
    h.state
        .live
        .attach_client_source("req-active-term-1", &source1, None);

    let mut guard2 = h.state.live.register(
        "req-active-term-2",
        "alpha",
        "Alpha",
        Protocol::Anthropic,
        "/v1/messages",
    );
    let source2 = ClientSource {
        terminal_key: "pid:222:1".to_string(),
        client_title: "Active Terminal Two".to_string(),
        client_title_is_explicit: true,
        client_app: Some("Windows Terminal".to_string()),
        client_cwd: None,
        client_pid: Some(222),
    };
    h.state
        .live
        .attach_client_source("req-active-term-2", &source2, None);

    // limit=1 must truncate items to 1 while reporting pre-truncation activeTerminals=2.
    let limited: Value = h
        .client
        .get(format!(
            "{}/api/v1/terminals/tasks?window=7d&limit=1",
            h.base_url
        ))
        .bearer_auth(&h.token)
        .send()
        .await
        .expect("get limited terminal tasks")
        .json()
        .await
        .expect("parse json");

    assert_eq!(limited["window"], "7d");
    assert_eq!(limited["sort"], "span_desc");
    assert_eq!(limited["idleGapMs"], 300_000);
    assert_eq!(limited["activeTerminals"], 2);
    let items = limited["items"].as_array().expect("items array");
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["is_active"], true);
    assert!(matches!(
        items[0]["terminal_key"].as_str(),
        Some("pid:111:1" | "pid:222:1")
    ));

    // A second split active segment on the same terminal_key (`pid:111:1`) should produce
    // 3 active task entries total while keeping distinct `activeTerminals` equal to 2.
    let mut guard1b = h.state.live.register(
        "req-active-term-1b",
        "alpha",
        "Alpha",
        Protocol::Anthropic,
        "/v1/messages",
    );
    let source1b = ClientSource {
        terminal_key: "pid:111:1".to_string(),
        client_title: "Active Terminal One Followup".to_string(),
        client_title_is_explicit: true,
        client_app: Some("Windows Terminal".to_string()),
        client_cwd: None,
        client_pid: Some(111),
    };
    h.state
        .live
        .attach_client_source("req-active-term-1b", &source1b, None);

    let all: Value = h
        .client
        .get(format!(
            "{}/api/v1/terminals/tasks?window=7d&sort=recent",
            h.base_url
        ))
        .bearer_auth(&h.token)
        .send()
        .await
        .expect("get all terminal tasks")
        .json()
        .await
        .expect("parse json");
    assert_eq!(all["window"], "7d");
    assert_eq!(all["sort"], "recent");
    assert_eq!(all["activeTerminals"], 2);
    assert_eq!(all["items"].as_array().expect("items array").len(), 4);

    guard1b.mark_finished(Some(200));
    guard2.mark_finished(Some(200));
    guard1.mark_finished(Some(200));
}
