use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use axum::Router;
use axum::http::{HeaderMap, StatusCode};
use axum::routing::{get, head, post};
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
