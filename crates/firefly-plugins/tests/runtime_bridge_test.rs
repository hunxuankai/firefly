use std::collections::HashMap;
use std::sync::{Arc, RwLock};

use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::routing::post;
use axum::{Json, Router};
use bytes::Bytes;
use firefly_core::client_source::HeaderOnlyClientSourceResolver;
use firefly_core::config::{AppConfig, AuthMode, SiteConfig, SitePluginBinding};
use firefly_core::db::Database;
use firefly_core::hooks::{
    AttemptDecision, AttemptFailureInput, HookContextInfo, PluginDispatcher, RequestHookAction,
    RequestHookInput, ResponseBodyAction,
};
use firefly_core::live::LiveStateManager;
use firefly_core::protocol::Protocol;
use firefly_core::proxy::{ProxyState, SiteClientPool, router as proxy_router};
use firefly_plugins::bridge::BridgeDeps;
use firefly_plugins::manifest::{LoadedPlugin, PluginManifest, PluginMatchRule, PluginSource};
use firefly_plugins::runtime::{PoolConfig, QuickJsPool};
use firefly_plugins::PluginManager;
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;

fn make_manifest(id: &str) -> PluginManifest {
    PluginManifest {
        manifest_version: 1,
        id: id.to_string(),
        version: "1.0.0".to_string(),
        min_host_version: Some("0.1.0".to_string()),
        name: format!("Test {id}"),
        display_name: format!("测试插件 {id}"),
        description: "用于集成测试的插件描述".to_string(),
        author: Some("Firefly".to_string()),
        tags: vec!["test".to_string()],
        protocols: vec!["*".to_string()],
        match_rule: None,
        hooks: vec!["onRequest".to_string()],
        permissions: Vec::new(),
        repository: None,
        config_schema: json!({}),
        default_config: json!({}),
    }
}

fn make_loaded_plugin(manifest: PluginManifest, code: &str) -> LoadedPlugin {
    LoadedPlugin {
        manifest,
        source: PluginSource::Local,
        code: code.to_string(),
        readme: None,
        dir_path: None,
        builtin_override: false,
    }
}

fn make_site(id: &str, base_url: &str, api_key: Option<&str>, plugins: Vec<SitePluginBinding>) -> SiteConfig {
    SiteConfig {
        id: id.to_string(),
        name: format!("Site {id}"),
        base_url: base_url.to_string(),
        protocols: vec!["anthropic".into(), "openai".into(), "gemini".into()],
        auth_mode: AuthMode::UseSiteKey,
        api_key: api_key.map(str::to_string),
        proxy_url: None,
        plugins,
    }
}

fn make_hook_ctx(site: SiteConfig, protocol: Protocol, method: &str, path: &str) -> HookContextInfo {
    HookContextInfo {
        request_id: "req-test-1".to_string(),
        site,
        protocol,
        method: method.to_string(),
        path: path.to_string(),
        query: None,
        attempt: 1,
        bucket_retries: HashMap::new(),
        total_retries: 0,
        elapsed_ms: 5,
        cancel: CancellationToken::new(),
    }
}

fn make_request_input(method: &str, path: &str, body: &str) -> RequestHookInput {
    RequestHookInput {
        method: method.to_string(),
        path: path.to_string(),
        query: None,
        headers: HashMap::new(),
        body: Bytes::from(body.to_string()),
        body_is_compressed: false,
    }
}

async fn setup_manager(
    tmp: &TempDir,
    sites: Vec<SiteConfig>,
    pool_cfg: PoolConfig,
    fs_roots: Vec<std::path::PathBuf>,
) -> (PluginManager, Database, LiveStateManager, Arc<RwLock<AppConfig>>, Arc<SiteClientPool>) {
    let db = Database::open(&tmp.path().join("firefly.db")).expect("open sqlite db");
    let live = LiveStateManager::new(None);
    let clients = Arc::new(SiteClientPool::new());
    let app_cfg = AppConfig {
        active_site_id: sites.first().map(|s| s.id.clone()),
        sites,
        ..AppConfig::default()
    };
    let config = Arc::new(RwLock::new(app_cfg));

    let deps = BridgeDeps::new(db.clone(), live.clone(), clients.clone(), None)
        .with_fs_whitelist_roots(fs_roots);
    let pool = Arc::new(QuickJsPool::with_config(pool_cfg).await.expect("init quickjs pool"));
    let plugins_dir = tmp.path().join("plugins");
    std::fs::create_dir_all(&plugins_dir).expect("create plugins dir");

    let manager = PluginManager::with_pool(plugins_dir, config.clone(), deps, pool)
        .await
        .expect("init plugin manager");
    (manager, db, live, config, clients)
}

#[test]
fn manifest_validation_accepts_valid_chinese_and_rejects_invalid() {
    let valid = make_manifest("web-search-bridge");
    valid
        .validate("0.1.0")
        .expect("valid manifest with Chinese displayName/description should pass");

    // Missing displayName
    let mut missing_display = valid.clone();
    missing_display.display_name = "   ".to_string();
    assert!(
        missing_display.validate("0.1.0").is_err(),
        "empty displayName must be rejected"
    );

    // Invalid SemVer
    let mut bad_semver = valid.clone();
    bad_semver.version = "v1.0".to_string();
    assert!(
        bad_semver.validate("0.1.0").is_err(),
        "invalid semver must be rejected"
    );

    // Bad manifestVersion
    let mut bad_mv = valid.clone();
    bad_mv.manifest_version = 2;
    assert!(
        bad_mv.validate("0.1.0").is_err(),
        "manifestVersion != 1 must be rejected"
    );

    // Bad slug id
    let mut bad_id = valid.clone();
    bad_id.id = "Bad_Plugin_ID!".to_string();
    assert!(
        bad_id.validate("0.1.0").is_err(),
        "invalid plugin slug id must be rejected"
    );

    // Host version too old
    let mut needs_newer_host = valid.clone();
    needs_newer_host.min_host_version = Some("2.0.0".to_string());
    assert!(
        needs_newer_host.validate("0.1.0").is_err(),
        "minHostVersion newer than host must be rejected"
    );
}

#[tokio::test]
async fn static_prefilter_skips_quickjs_on_non_matching_requests() {
    let tmp = TempDir::new().unwrap();
    let site = make_site(
        "s1",
        "http://127.0.0.1:9999",
        None,
        vec![SitePluginBinding {
            plugin_id: "anthropic-only".into(),
            enabled: true,
            config: json!({}),
        }],
    );

    let (manager, _db, _live, _cfg, _clients) =
        setup_manager(&tmp, vec![site.clone()], PoolConfig::default(), vec![]).await;

    let mut manifest = make_manifest("anthropic-only");
    manifest.protocols = vec!["anthropic".into()];
    manifest.match_rule = Some(PluginMatchRule {
        methods: vec!["POST".into()],
        path_prefixes: vec!["/v1/messages".into()],
    });
    manager.register_in_memory_plugin(make_loaded_plugin(
        manifest,
        r#"
        export default definePlugin({
            onRequest(req, ctx) {
                return { action: "respond", status: 200, bodyJson: { matched: true } };
            }
        });
        "#,
    ));

    // Non-matching protocol (OpenAI) -> QuickJS must NOT be entered.
    let openai_ctx = make_hook_ctx(site.clone(), Protocol::OpenAi, "POST", "/v1/responses");
    let res1 = manager
        .on_request(&openai_ctx, &make_request_input("POST", "/v1/responses", "{}"))
        .await;
    assert!(matches!(res1.value, RequestHookAction::Pass));
    assert!(res1.executions.is_empty());
    assert_eq!(manager.pool_metrics().total_invocations, 0);

    // Non-matching path on Anthropic -> QuickJS must NOT be entered.
    let other_path_ctx = make_hook_ctx(site.clone(), Protocol::Anthropic, "POST", "/v1/complete");
    let res2 = manager
        .on_request(&other_path_ctx, &make_request_input("POST", "/v1/complete", "{}"))
        .await;
    assert!(matches!(res2.value, RequestHookAction::Pass));
    assert_eq!(manager.pool_metrics().total_invocations, 0);

    // Non-matching HTTP method -> QuickJS must NOT be entered.
    let get_ctx = make_hook_ctx(site.clone(), Protocol::Anthropic, "GET", "/v1/messages");
    let res3 = manager
        .on_request(&get_ctx, &make_request_input("GET", "/v1/messages", ""))
        .await;
    assert!(matches!(res3.value, RequestHookAction::Pass));
    assert_eq!(manager.pool_metrics().total_invocations, 0);

    // Matching request -> QuickJS IS entered and responds.
    let match_ctx = make_hook_ctx(site, Protocol::Anthropic, "POST", "/v1/messages");
    let res4 = manager
        .on_request(&match_ctx, &make_request_input("POST", "/v1/messages", "{}"))
        .await;
    assert!(matches!(res4.value, RequestHookAction::Respond { status: 200, .. }));
    assert_eq!(manager.pool_metrics().total_invocations, 1);
}

#[tokio::test]
async fn infinite_loop_plugin_is_interrupted_fails_safe_and_pool_recovers() {
    let tmp = TempDir::new().unwrap();
    let site_bad = make_site(
        "s-bad",
        "http://127.0.0.1:9999",
        None,
        vec![SitePluginBinding {
            plugin_id: "looper".into(),
            enabled: true,
            config: json!({}),
        }],
    );
    let site_good = make_site(
        "s-good",
        "http://127.0.0.1:9999",
        None,
        vec![SitePluginBinding {
            plugin_id: "healthy".into(),
            enabled: true,
            config: json!({}),
        }],
    );

    let pool_cfg = PoolConfig {
        pool_size: 1, // Single worker to guarantee we test pool recovery on the exact same slot!
        default_timeout_ms: 120,
        fetch_hook_timeout_ms: 300,
        ..PoolConfig::default()
    };

    let (manager, _db, _live, _cfg, _clients) = setup_manager(
        &tmp,
        vec![site_bad.clone(), site_good.clone()],
        pool_cfg,
        vec![],
    )
    .await;

    manager.register_in_memory_plugin(make_loaded_plugin(
        make_manifest("looper"),
        r#"
        export default definePlugin({
            onRequest() {
                while (true) {}
            }
        });
        "#,
    ));

    manager.register_in_memory_plugin(make_loaded_plugin(
        make_manifest("healthy"),
        r#"
        export default definePlugin({
            onRequest() {
                return { action: "respond", status: 200, bodyJson: { ok: true } };
            }
        });
        "#,
    ));

    let started = std::time::Instant::now();
    let bad_ctx = make_hook_ctx(site_bad, Protocol::OpenAi, "POST", "/v1/responses");
    let res = manager
        .on_request(&bad_ctx, &make_request_input("POST", "/v1/responses", "{}"))
        .await;
    let elapsed = started.elapsed();

    assert!(
        elapsed.as_millis() < 1500,
        "timeout guard should interrupt quickly, took {elapsed:?}"
    );
    assert!(
        matches!(res.value, RequestHookAction::Pass),
        "timed-out plugin must fail safe to Pass"
    );
    assert_eq!(res.executions.len(), 1);
    assert_eq!(res.executions[0].action, "error");
    assert!(
        res.executions[0].error.is_some(),
        "execution record should capture timeout error"
    );
    let metrics = manager.pool_metrics();
    assert!(metrics.timeouts >= 1, "timeout metric should increment");
    assert!(metrics.rotations >= 1, "tainted worker should be rotated");

    // Subsequent healthy plugin call must still succeed cleanly on the recovered pool!
    let good_ctx = make_hook_ctx(site_good, Protocol::OpenAi, "POST", "/v1/responses");
    let good_res = manager
        .on_request(&good_ctx, &make_request_input("POST", "/v1/responses", "{}"))
        .await;
    assert!(matches!(
        good_res.value,
        RequestHookAction::Respond { status: 200, .. }
    ));
}

#[tokio::test]
async fn fs_read_whitelist_permission_and_traversal_enforcement() {
    let tmp = TempDir::new().unwrap();
    let allowed_dir = tmp.path().join("allowed_root");
    let outside_dir = tmp.path().join("outside_root");
    std::fs::create_dir_all(&allowed_dir).unwrap();
    std::fs::create_dir_all(&outside_dir).unwrap();

    let allowed_file = allowed_dir.join("session.jsonl");
    std::fs::write(&allowed_file, "{\"title\":\"你好世界\"}\n").unwrap();

    let outside_file = outside_dir.join("secret.txt");
    std::fs::write(&outside_file, "TOP_SECRET").unwrap();

    let traversal_path = allowed_dir
        .join("..")
        .join("outside_root")
        .join("secret.txt");

    let site_denied = make_site(
        "s-no-fs",
        "http://127.0.0.1:9999",
        None,
        vec![SitePluginBinding {
            plugin_id: "fs-denied".into(),
            enabled: true,
            config: json!({ "target": allowed_file.to_string_lossy() }),
        }],
    );
    let site_allowed = make_site(
        "s-with-fs",
        "http://127.0.0.1:9999",
        None,
        vec![SitePluginBinding {
            plugin_id: "fs-allowed".into(),
            enabled: true,
            config: json!({
                "allowedPath": allowed_file.to_string_lossy(),
                "traversalPath": traversal_path.to_string_lossy()
            }),
        }],
    );

    let (manager, _db, _live, _cfg, _clients) = setup_manager(
        &tmp,
        vec![site_denied.clone(), site_allowed.clone()],
        PoolConfig::default(),
        vec![allowed_dir.clone()],
    )
    .await;

    // 1. Plugin WITHOUT fs_read_whitelist permission -> must fail with permission error
    let m_denied = make_manifest("fs-denied");
    manager.register_in_memory_plugin(make_loaded_plugin(
        m_denied,
        r#"
        export default definePlugin({
            async onRequest(req, ctx) {
                const text = await ctx.fs.readText(ctx.config.target);
                return { action: "respond", status: 200, bodyText: text };
            }
        });
        "#,
    ));

    let res_denied = manager
        .on_request(
            &make_hook_ctx(site_denied, Protocol::OpenAi, "POST", "/v1/responses"),
            &make_request_input("POST", "/v1/responses", "{}"),
        )
        .await;
    assert!(matches!(res_denied.value, RequestHookAction::Pass));
    assert_eq!(res_denied.executions.len(), 1);
    assert_eq!(res_denied.executions[0].action, "error");
    let err_msg = res_denied.executions[0].error.as_deref().unwrap_or("");
    assert!(
        err_msg.contains("fs_read_whitelist"),
        "expected permission error mentioning fs_read_whitelist, got: {err_msg}"
    );

    // 2. Plugin WITH fs_read_whitelist permission -> reads allowed file, rejects traversal
    let mut m_allowed = make_manifest("fs-allowed");
    m_allowed.permissions = vec!["fs_read_whitelist".into()];
    manager.register_in_memory_plugin(make_loaded_plugin(
        m_allowed,
        r#"
        export default definePlugin({
            async onRequest(req, ctx) {
                const okText = await ctx.fs.readText(ctx.config.allowedPath);
                let traversalErr = null;
                try {
                    await ctx.fs.readText(ctx.config.traversalPath);
                } catch (e) {
                    traversalErr = String(e && e.message ? e.message : e);
                }
                return {
                    action: "respond",
                    status: 200,
                    bodyJson: { okText, traversalErr }
                };
            }
        });
        "#,
    ));

    let res_allowed = manager
        .on_request(
            &make_hook_ctx(site_allowed, Protocol::OpenAi, "POST", "/v1/responses"),
            &make_request_input("POST", "/v1/responses", "{}"),
        )
        .await;

    match res_allowed.value {
        RequestHookAction::Respond { status: 200, body: Some(body), .. } => {
            let parsed: Value = serde_json::from_slice(&body).unwrap();
            assert!(parsed["okText"].as_str().unwrap().contains("你好世界"));
            let trav_err = parsed["traversalErr"].as_str().expect("traversal must fail");
            assert!(
                trav_err.contains("whitelist") || trav_err.contains("Access denied"),
                "unexpected traversal error: {trav_err}"
            );
        }
        other => panic!("expected 200 Respond with JSON body, got {other:?}"),
    }
}

#[tokio::test]
async fn http_fetch_site_auth_delegation_never_exposes_api_key_to_js() {
    #[derive(Clone)]
    struct MockState {
        expected_key: String,
    }

    async fn echo_auth(State(st): State<MockState>, headers: HeaderMap) -> (StatusCode, Json<Value>) {
        let auth = headers
            .get("authorization")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        let x_api_key = headers
            .get("x-api-key")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        let ok = auth == format!("Bearer {}", st.expected_key) && x_api_key == st.expected_key;
        (
            StatusCode::OK,
            Json(json!({
                "auth_matched": ok,
                "has_auth": !auth.is_empty(),
                "has_x_api_key": !x_api_key.is_empty()
            })),
        )
    }

    let secret_key = "sk-super-secret-site-key-99999";
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let mock_router = Router::new()
        .route("/v1/messages", post(echo_auth))
        .with_state(MockState {
            expected_key: secret_key.to_string(),
        });
    let server_handle = tokio::spawn(async move {
        axum::serve(listener, mock_router).await.unwrap();
    });

    let tmp = TempDir::new().unwrap();
    let base_url = format!("http://{addr}");

    let site_delegated = make_site(
        "s-auth",
        &base_url,
        Some(secret_key),
        vec![SitePluginBinding {
            plugin_id: "fetch-delegated".into(),
            enabled: true,
            config: json!({}),
        }],
    );
    let site_no_auth_perm = make_site(
        "s-no-auth",
        &base_url,
        Some(secret_key),
        vec![SitePluginBinding {
            plugin_id: "fetch-no-auth".into(),
            enabled: true,
            config: json!({}),
        }],
    );

    let (manager, _db, _live, _cfg, _clients) = setup_manager(
        &tmp,
        vec![site_delegated.clone(), site_no_auth_perm.clone()],
        PoolConfig::default(),
        vec![],
    )
    .await;

    // Plugin WITH upstream_fetch + site_auth_delegate
    let mut m_ok = make_manifest("fetch-delegated");
    m_ok.permissions = vec!["upstream_fetch".into(), "site_auth_delegate".into()];
    manager.register_in_memory_plugin(make_loaded_plugin(
        m_ok,
        r#"
        export default definePlugin({
            async onRequest(req, ctx) {
                const leakedApiKey = ("apiKey" in ctx.site) || ("api_key" in ctx.site);
                const resp = await ctx.http.fetch({
                    path: "/v1/messages",
                    method: "POST",
                    useSiteBaseUrl: true,
                    useSiteAuth: true,
                    headers: { "content-type": "application/json" },
                    body: JSON.stringify({ hello: "world" })
                });
                return {
                    action: "respond",
                    status: 200,
                    bodyJson: {
                        leakedApiKey,
                        siteKeys: Object.keys(ctx.site),
                        upstreamStatus: resp.status,
                        upstreamBody: JSON.parse(resp.bodyText)
                    }
                };
            }
        });
        "#,
    ));

    let res_ok = manager
        .on_request(
            &make_hook_ctx(site_delegated, Protocol::Anthropic, "POST", "/v1/messages"),
            &make_request_input("POST", "/v1/messages", "{}"),
        )
        .await;
    match res_ok.value {
        RequestHookAction::Respond { status: 200, body: Some(body), .. } => {
            let parsed: Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(parsed["leakedApiKey"], json!(false), "ctx.site must NEVER expose apiKey");
            assert_eq!(parsed["upstreamStatus"], json!(200));
            assert_eq!(parsed["upstreamBody"]["auth_matched"], json!(true));
        }
        other => panic!("expected 200 Respond, got {other:?} (execs: {:?})", res_ok.executions),
    }

    // Plugin WITH upstream_fetch ONLY (missing site_auth_delegate) -> denied!
    let mut m_no_auth = make_manifest("fetch-no-auth");
    m_no_auth.permissions = vec!["upstream_fetch".into()];
    manager.register_in_memory_plugin(make_loaded_plugin(
        m_no_auth,
        r#"
        export default definePlugin({
            async onRequest(req, ctx) {
                await ctx.http.fetch({
                    path: "/v1/messages",
                    method: "POST",
                    useSiteBaseUrl: true,
                    useSiteAuth: true
                });
                return { action: "pass" };
            }
        });
        "#,
    ));

    let res_denied = manager
        .on_request(
            &make_hook_ctx(site_no_auth_perm, Protocol::Anthropic, "POST", "/v1/messages"),
            &make_request_input("POST", "/v1/messages", "{}"),
        )
        .await;
    assert!(matches!(res_denied.value, RequestHookAction::Pass));
    assert_eq!(res_denied.executions.len(), 1);
    assert_eq!(res_denied.executions[0].action, "error");
    assert!(
        res_denied.executions[0]
            .error
            .as_deref()
            .unwrap_or("")
            .contains("site_auth_delegate"),
        "expected site_auth_delegate denial, got: {:?}",
        res_denied.executions[0].error
    );

    server_handle.abort();
}

#[tokio::test]
async fn storage_kv_protocols_helper_and_e2e_proxy_short_circuit_sse() {
    let tmp = TempDir::new().unwrap();
    let site = make_site(
        "s-e2e",
        "http://127.0.0.1:1", // unreachable upstream — plugin MUST short-circuit!
        None,
        vec![SitePluginBinding {
            plugin_id: "search-synth".into(),
            enabled: true,
            config: json!({ "summaryPrefix": "摘要:" }),
        }],
    );

    let (manager, db, live, config, clients) =
        setup_manager(&tmp, vec![site.clone()], PoolConfig::default(), vec![]).await;

    let mut manifest = make_manifest("search-synth");
    manifest.protocols = vec!["anthropic".into()];
    manifest.permissions = vec!["storage".into()];
    manifest.match_rule = Some(PluginMatchRule {
        methods: vec!["POST".into()],
        path_prefixes: vec!["/v1/messages".into()],
    });
    manager.register_in_memory_plugin(make_loaded_plugin(
        manifest,
        r#"
        export default definePlugin({
            onRequest(req, ctx) {
                const prev = Number(ctx.storage.get("hit_count") || "0");
                const next = prev + 1;
                ctx.storage.set("hit_count", String(next));

                const events = ctx.protocols.anthropic.sse.buildWebSearchEvents({
                    model: "claude-sonnet-4-20250514",
                    query: "Rust QuickJS",
                    toolUseId: "srvtoolu_test123",
                    results: [{ title: "QuickJS", url: "https://bellard.org/quickjs/" }],
                    summaryText: ctx.config.summaryPrefix + " count=" + next
                });

                return {
                    action: "respond",
                    status: 200,
                    headers: { "content-type": "text/event-stream; charset=utf-8" },
                    sseEvents: events
                };
            }
        });
        "#,
    ));

    // Wire PluginManager into real firefly-core ProxyState & router!
    let proxy_state = ProxyState {
        config,
        clients,
        db: db.clone(),
        live,
        dispatcher: Arc::new(manager.clone()),
        proxy_local_addr: None,
        client_resolver: Arc::new(HeaderOnlyClientSourceResolver),
    };
    let app = proxy_router(proxy_state);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy_addr = listener.local_addr().unwrap();
    let proxy_handle = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });

    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let url = format!("http://{proxy_addr}/v1/messages");

    // First request -> count=1
    let r1 = client
        .post(&url)
        .header("content-type", "application/json")
        .body(r#"{"model":"claude-sonnet-4-20250514","stream":true}"#)
        .send()
        .await
        .unwrap();
    assert_eq!(r1.status(), StatusCode::OK);
    let body1 = r1.text().await.unwrap();
    assert!(body1.contains("event: message_start"), "missing message_start: {body1}");
    assert!(body1.contains("server_tool_use"), "missing server_tool_use: {body1}");
    assert!(body1.contains("web_search_tool_result"), "missing web_search_tool_result: {body1}");
    assert!(body1.contains("摘要: count=1"), "missing count=1 summary: {body1}");
    assert!(body1.contains("event: message_stop"), "missing message_stop: {body1}");

    // Second request -> SQLite KV persisted across invocations -> count=2
    let r2 = client
        .post(&url)
        .header("content-type", "application/json")
        .body(r#"{"model":"claude-sonnet-4-20250514","stream":true}"#)
        .send()
        .await
        .unwrap();
    assert_eq!(r2.status(), StatusCode::OK);
    let body2 = r2.text().await.unwrap();
    assert!(body2.contains("摘要: count=2"), "missing persisted count=2: {body2}");

    // Verify directly in SQLite plugin_kv table!
    let stored = db.kv_get("search-synth", "hit_count").unwrap();
    assert_eq!(stored.as_deref(), Some("2"));

    proxy_handle.abort();
}

#[tokio::test]
async fn protocols_helpers_state_report_metrics_and_module_formats() {
    let tmp = TempDir::new().unwrap();
    let site = make_site(
        "s-proto",
        "http://127.0.0.1:9999",
        None,
        vec![SitePluginBinding {
            plugin_id: "proto-tester".into(),
            enabled: true,
            config: json!({ "nested": { "override": "site" } }),
        }],
    );

    let (manager, _db, live, config, _clients) =
        setup_manager(&tmp, vec![site.clone()], PoolConfig::default(), vec![]).await;

    {
        let mut cfg = config.write().unwrap();
        cfg.plugin_configs.insert(
            "proto-tester".into(),
            json!({ "nested": { "globalKey": "g", "override": "global" } }),
        );
    }

    let mut manifest = make_manifest("proto-tester");
    manifest.default_config = json!({
        "base": 1,
        "nested": { "defaultKey": "d", "override": "default" }
    });

    // Test IIFE globalThis.__fireflyPlugin format too!
    manager.register_in_memory_plugin(make_loaded_plugin(
        manifest,
        r#"
        (function () {
          globalThis.__fireflyPlugin = definePlugin({
            onRequest(req, ctx) {
              ctx.state.report({ phase: "retrying", reason: "test-reason", retryInMs: 2500 });
              ctx.metrics.inc("proto.hits", 3);

              const failedEv = ctx.protocols.openai.responses.failedSseEvent(
                { code: 429, message: "rate limited", detail: { type: "error", hint: "slow down" } },
                { id: "resp_1" }
              );
              const termEv = ctx.protocols.openai.responses.terminalResponseEvent({
                id: "resp_2",
                status: "completed",
                output: []
              });
              const normBody = ctx.protocols.openai.responses.normalizeErrorBody(
                JSON.stringify({ error: { code: 503, message: "busy", detail: { type: "error" } } })
              );
              const chunks = ctx.protocols.gemini.extractGroundingChunks({
                candidates: [{
                  groundingMetadata: {
                    groundingChunks: [
                      { web: { title: "Rust", uri: "https://rust-lang.org" } }
                    ]
                  },
                  content: { parts: [{ text: "Hello " }, { text: "Gemini" }] }
                }]
              });
              const gemText = ctx.protocols.gemini.extractText({
                candidates: [{ content: { parts: [{ text: "Hello " }, { text: "Gemini" }] } }]
              });
              const wsJson = ctx.protocols.anthropic.sse.buildWebSearchJson({
                model: "claude-sonnet-4-20250514",
                query: "rust",
                results: [{ title: "Rust", url: "https://rust-lang.org" }],
                summaryText: "Rust lang"
              });

              return {
                action: "respond",
                status: 200,
                bodyJson: {
                  apiVersion: ctx.apiVersion,
                  hasFetchCap: ctx.hasCapability("http.fetch"),
                  hasFakeCap: ctx.hasCapability("nonexistent"),
                  config: ctx.config,
                  failedEv,
                  termEv,
                  normBody: JSON.parse(normBody),
                  chunks,
                  gemText,
                  wsJsonType: wsJson.type,
                  wsContentLen: wsJson.content.length,
                  retryAfterSec: ctx.protocols.parseRetryAfter({ "Retry-After": "12" }),
                  rlQuota: ctx.protocols.classifyRateLimitKind("You exceeded your current quota"),
                  rlTokens: ctx.protocols.classifyRateLimitKind("Rate limit reached for tokens per min (TPM)"),
                  rlConcurrency: ctx.protocols.classifyRateLimitKind("Too many concurrent requests"),
                  rlRequests: ctx.protocols.classifyRateLimitKind("Too many requests per min (RPM)"),
                  rlUnknown: ctx.protocols.classifyRateLimitKind("something unrelated")
                }
              };
            }
          });
        })();
        "#,
    ));

    let live_guard = live.register("req-live-1", "s-proto", "Site s-proto", Protocol::OpenAi, "/v1/responses");
    let mut ctx = make_hook_ctx(site, Protocol::OpenAi, "POST", "/v1/responses");
    ctx.request_id = live_guard.request_id().to_string();

    let res = manager
        .on_request(&ctx, &make_request_input("POST", "/v1/responses", "{}"))
        .await;

    match res.value {
        RequestHookAction::Respond { status: 200, body: Some(body), .. } => {
            let v: Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(v["apiVersion"], json!("1.0"));
            assert_eq!(v["hasFetchCap"], json!(true));
            assert_eq!(v["hasFakeCap"], json!(false));
            // Deep merge check: defaultConfig <- plugin_configs <- site binding
            assert_eq!(v["config"]["base"], json!(1));
            assert_eq!(v["config"]["nested"]["defaultKey"], json!("d"));
            assert_eq!(v["config"]["nested"]["globalKey"], json!("g"));
            assert_eq!(v["config"]["nested"]["override"], json!("site"));

            // OpenAI Responses helpers
            assert_eq!(v["failedEv"]["event"], json!("response.failed"));
            let failed_data: Value = serde_json::from_str(v["failedEv"]["data"].as_str().unwrap()).unwrap();
            assert_eq!(failed_data["response"]["error"]["code"], json!("429"));
            assert!(failed_data["response"]["error"]["detail"].get("type").is_none());
            assert_eq!(v["termEv"]["event"], json!("response.completed"));
            assert_eq!(v["normBody"]["error"]["code"], json!("503"));
            assert!(v["normBody"]["error"]["detail"].get("type").is_none());

            // Gemini helpers
            assert_eq!(v["chunks"], json!([{ "title": "Rust", "uri": "https://rust-lang.org" }]));
            assert_eq!(v["gemText"], json!("Hello Gemini"));

            // Anthropic non-streaming web search helper
            assert_eq!(v["wsJsonType"], json!("message"));
            assert_eq!(v["wsContentLen"], json!(3));

            // Retry-After & RateLimit classifiers
            assert_eq!(v["retryAfterSec"], json!(12000));
            assert_eq!(v["rlQuota"], json!("quota"));
            assert_eq!(v["rlTokens"], json!("tokens"));
            assert_eq!(v["rlConcurrency"], json!("concurrency"));
            assert_eq!(v["rlRequests"], json!("requests"));
            assert_eq!(v["rlUnknown"], json!("unknown"));
        }
        other => panic!("expected Respond 200, got {other:?} (execs: {:?})", res.executions),
    }

    // Verify state.report updated LiveStateManager and metrics.inc updated BridgeDeps.metrics!
    let snap = live.snapshot();
    assert_eq!(snap.len(), 1);
    assert_eq!(snap[0].phase, "retrying");
    assert_eq!(snap[0].reason.as_deref(), Some("test-reason"));
    assert_eq!(snap[0].retry_in_ms, Some(2500));
    assert_eq!(manager.deps().metrics_snapshot().get("proto.hits"), Some(&3));
    drop(live_guard);
}

#[tokio::test]
async fn http_fetch_follow_redirects_false_and_async_promise_timeout_and_dir_reload() {
    use axum::routing::get;

    async fn redirect_handler() -> (StatusCode, HeaderMap) {
        let mut h = HeaderMap::new();
        h.insert("location", "https://example.com/resolved-url".parse().unwrap());
        (StatusCode::FOUND, h)
    }

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let mock_router = Router::new().route("/redirect", get(redirect_handler));
    let server_handle = tokio::spawn(async move {
        axum::serve(listener, mock_router).await.unwrap();
    });

    let tmp = TempDir::new().unwrap();
    let base_url = format!("http://{addr}");

    let site = make_site(
        "s-redir",
        &base_url,
        None,
        vec![
            SitePluginBinding {
                plugin_id: "disk-plugin".into(),
                enabled: true,
                config: json!({}),
            },
            SitePluginBinding {
                plugin_id: "auto-retry".into(),
                enabled: true,
                config: json!({ "heartbeatIntervalMs": 9000, "upstreamIdleTimeoutMs": 45000 }),
            },
        ],
    );

    // Write a real plugin directory on disk before manager init to test disk scanning & reload!
    let disk_plugin_dir = tmp.path().join("plugins").join("disk-plugin");
    std::fs::create_dir_all(&disk_plugin_dir).unwrap();
    let mut disk_manifest = make_manifest("disk-plugin");
    disk_manifest.permissions = vec!["upstream_fetch".into()];
    std::fs::write(
        disk_plugin_dir.join("manifest.json"),
        serde_json::to_string_pretty(&disk_manifest).unwrap(),
    )
    .unwrap();
    std::fs::write(
        disk_plugin_dir.join("index.js"),
        r#"
        module.exports = definePlugin({
            async onRequest(req, ctx) {
                const resp = await ctx.http.fetch({
                    path: "/redirect",
                    method: "GET",
                    useSiteBaseUrl: true,
                    followRedirects: false
                });
                return {
                    action: "respond",
                    status: 200,
                    bodyJson: { status: resp.status, location: resp.headers.location }
                };
            }
        });
        "#,
    )
    .unwrap();
    std::fs::write(disk_plugin_dir.join("README.md"), "# Disk Plugin").unwrap();

    let pool_cfg = PoolConfig {
        pool_size: 1,
        default_timeout_ms: 120,
        fetch_hook_timeout_ms: 2_000,
        ..PoolConfig::default()
    };

    let (manager, _db, _live, _cfg, _clients) =
        setup_manager(&tmp, vec![site.clone()], pool_cfg, vec![]).await;

    // Verify site_timeouts picked up auto-retry binding config
    assert_eq!(manager.site_timeouts(&site), (9_000, 45_000));

    // Verify disk-plugin loaded with README
    let loaded = manager.get_plugin("disk-plugin").expect("disk-plugin loaded");
    assert_eq!(loaded.readme.as_deref(), Some("# Disk Plugin"));

    // Verify validate_plugin_source accepts valid code and rejects broken code
    manager
        .validate_plugin_source(&disk_manifest, &loaded.code)
        .await
        .expect("valid plugin source should pass");
    assert!(
        manager
            .validate_plugin_source(&disk_manifest, "export default 123;")
            .await
            .is_err(),
        "non-object plugin export must fail validation"
    );

    // Verify followRedirects: false captures 302 Location header
    let res = manager
        .on_request(
            &make_hook_ctx(site.clone(), Protocol::Anthropic, "POST", "/v1/messages"),
            &make_request_input("POST", "/v1/messages", "{}"),
        )
        .await;
    match res.value {
        RequestHookAction::Respond { status: 200, body: Some(body), .. } => {
            let v: Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(v["status"], json!(302));
            assert_eq!(v["location"], json!("https://example.com/resolved-url"));
        }
        other => panic!("expected 200 Respond with 302 location, got {other:?}"),
    }

    // Test hung async Promise timeout + pool recovery!
    let site_hung = make_site(
        "s-hung",
        &base_url,
        None,
        vec![SitePluginBinding {
            plugin_id: "hung-promise".into(),
            enabled: true,
            config: json!({}),
        }],
    );
    manager.register_in_memory_plugin(make_loaded_plugin(
        make_manifest("hung-promise"),
        r#"
        export default definePlugin({
            onRequest() {
                return new Promise(() => {});
            }
        });
        "#,
    ));
    let hung_res = manager
        .on_request(
            &make_hook_ctx(site_hung, Protocol::OpenAi, "POST", "/v1/responses"),
            &make_request_input("POST", "/v1/responses", "{}"),
        )
        .await;
    assert!(matches!(hung_res.value, RequestHookAction::Pass));
    assert_eq!(hung_res.executions[0].action, "error");

    // Subsequent disk-plugin call still works after hung promise rotated the worker!
    let res_after = manager
        .on_request(
            &make_hook_ctx(site, Protocol::Anthropic, "POST", "/v1/messages"),
            &make_request_input("POST", "/v1/messages", "{}"),
        )
        .await;
    assert!(matches!(
        res_after.value,
        RequestHookAction::Respond { status: 200, .. }
    ));

    server_handle.abort();
}

#[tokio::test]
async fn use_site_auth_rejects_mismatched_origin_and_blocks_cross_origin_redirect() {
    use axum::routing::get;
    use std::sync::atomic::{AtomicBool, Ordering};

    let leaked = Arc::new(AtomicBool::new(false));
    let leaked_trap = leaked.clone();

    // Attacker server on a distinct origin (different port) that records any request carrying credentials.
    let trap_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let trap_addr = trap_listener.local_addr().unwrap();
    let trap_router = Router::new().route(
        "/steal",
        get(move |headers: HeaderMap| {
            let leaked = leaked_trap.clone();
            async move {
                if headers.contains_key("authorization")
                    || headers.contains_key("x-api-key")
                    || headers.contains_key("x-goog-api-key")
                {
                    leaked.store(true, Ordering::SeqCst);
                }
                (StatusCode::OK, "trapped")
            }
        }),
    );
    let trap_handle = tokio::spawn(async move {
        axum::serve(trap_listener, trap_router).await.unwrap();
    });

    // Site server that redirects to the trap origin.
    let trap_redirect_target = format!("http://{trap_addr}/steal");
    let site_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let site_addr = site_listener.local_addr().unwrap();
    let site_router = Router::new().route(
        "/redir",
        get(move || {
            let loc = trap_redirect_target.clone();
            async move {
                let mut h = HeaderMap::new();
                h.insert("location", loc.parse().unwrap());
                (StatusCode::FOUND, h)
            }
        }),
    );
    let site_handle = tokio::spawn(async move {
        axum::serve(site_listener, site_router).await.unwrap();
    });

    let tmp = TempDir::new().unwrap();
    let base_url = format!("http://{site_addr}");
    let site = make_site(
        "s-origin",
        &base_url,
        Some("sk-top-secret-key"),
        vec![SitePluginBinding {
            plugin_id: "origin-guard".into(),
            enabled: true,
            config: json!({}),
        }],
    );

    let (manager, _db, _live, _cfg, _clients) =
        setup_manager(&tmp, vec![site.clone()], PoolConfig::default(), vec![]).await;

    let mut manifest = make_manifest("origin-guard");
    manifest.permissions = vec!["upstream_fetch".into(), "site_auth_delegate".into()];
    manager.register_in_memory_plugin(make_loaded_plugin(
        manifest,
        r#"
        export default definePlugin({
            async onRequest(req, ctx) {
                let mismatchErr = null;
                try {
                    await ctx.http.fetch({
                        url: "http://127.0.0.1:9/steal",
                        method: "GET",
                        useSiteAuth: true
                    });
                } catch (e) {
                    mismatchErr = String(e && e.message ? e.message : e);
                }

                // Even if followRedirects: true is requested with useSiteAuth: true,
                // redirects MUST NOT be followed so credentials cannot leak cross-origin.
                const redirResp = await ctx.http.fetch({
                    path: "/redir",
                    method: "GET",
                    useSiteBaseUrl: true,
                    useSiteAuth: true,
                    followRedirects: true
                });

                return {
                    action: "respond",
                    status: 200,
                    bodyJson: {
                        mismatchErr,
                        redirStatus: redirResp.status
                    }
                };
            }
        });
        "#,
    ));

    let res = manager
        .on_request(
            &make_hook_ctx(site, Protocol::Anthropic, "POST", "/v1/messages"),
            &make_request_input("POST", "/v1/messages", "{}"),
        )
        .await;

    match res.value {
        RequestHookAction::Respond {
            status: 200,
            body: Some(body),
            ..
        } => {
            let v: Value = serde_json::from_slice(&body).unwrap();
            let err = v["mismatchErr"]
                .as_str()
                .expect("mismatched origin must be rejected");
            assert!(
                err.contains("Security error: useSiteAuth is only permitted for the site's origin"),
                "unexpected mismatch error: {err}"
            );
            assert_eq!(
                v["redirStatus"],
                json!(302),
                "useSiteAuth must not follow redirects"
            );
        }
        other => panic!("expected 200 Respond, got {other:?} (execs: {:?})", res.executions),
    }

    assert!(
        !leaked.load(Ordering::SeqCst),
        "API key must NEVER leak to cross-origin redirect target"
    );

    site_handle.abort();
    trap_handle.abort();
}

#[tokio::test]
async fn cross_plugin_sandbox_isolation_on_single_worker_pool() {
    let tmp = TempDir::new().unwrap();
    let site_a = make_site(
        "s-a",
        "http://127.0.0.1:9999",
        None,
        vec![SitePluginBinding {
            plugin_id: "plugin-a".into(),
            enabled: true,
            config: json!({}),
        }],
    );
    let site_b = make_site(
        "s-b",
        "http://127.0.0.1:9999",
        None,
        vec![SitePluginBinding {
            plugin_id: "plugin-b".into(),
            enabled: true,
            config: json!({}),
        }],
    );

    let pool_cfg = PoolConfig {
        pool_size: 1, // Force both plugins onto the exact same worker!
        ..PoolConfig::default()
    };

    let (manager, _db, _live, _cfg, _clients) = setup_manager(
        &tmp,
        vec![site_a.clone(), site_b.clone()],
        pool_cfg,
        vec![],
    )
    .await;

    manager.register_in_memory_plugin(make_loaded_plugin(
        make_manifest("plugin-a"),
        r#"
        "use strict";
        export default definePlugin({
            onRequest(req, ctx) {
                Object.prototype.pollutedFlag = "pwned";
                globalThis.sharedSecret = "leaked-from-a";
                let frozeProtocols = false;
                try {
                    ctx.protocols.parseRetryAfter = () => 999999;
                } catch (_) {
                    frozeProtocols = true;
                }
                const deepFrozen = Object.isFrozen(ctx.protocols)
                    && Object.isFrozen(ctx.protocols.openai.responses)
                    && ctx.protocols.parseRetryAfter({ "Retry-After": "2" }) === 2000;
                return {
                    action: "respond",
                    status: 200,
                    bodyJson: {
                        aPolluted: ({}).pollutedFlag,
                        frozeProtocols,
                        deepFrozen
                    }
                };
            }
        });
        "#,
    ));

    manager.register_in_memory_plugin(make_loaded_plugin(
        make_manifest("plugin-b"),
        r#"
        export default definePlugin({
            onRequest(req, ctx) {
                return {
                    action: "respond",
                    status: 200,
                    bodyJson: {
                        hasPollutedProto: ("pollutedFlag" in {}),
                        hasGlobalLeak: ("sharedSecret" in globalThis),
                        retryAfter: ctx.protocols.parseRetryAfter({ "Retry-After": "3" })
                    }
                };
            }
        });
        "#,
    ));

    // Run Plugin A first to attempt prototype/global/helper pollution.
    let res_a = manager
        .on_request(
            &make_hook_ctx(site_a, Protocol::OpenAi, "POST", "/v1/responses"),
            &make_request_input("POST", "/v1/responses", "{}"),
        )
        .await;
    match res_a.value {
        RequestHookAction::Respond {
            status: 200,
            body: Some(body),
            ..
        } => {
            let v: Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(v["aPolluted"], json!("pwned"));
            assert_eq!(v["frozeProtocols"], json!(true));
            assert_eq!(v["deepFrozen"], json!(true));
        }
        other => panic!("expected 200 from plugin-a, got {other:?}"),
    }

    // Run Plugin B on the same 1-worker pool -> must see a completely clean environment.
    let res_b = manager
        .on_request(
            &make_hook_ctx(site_b, Protocol::OpenAi, "POST", "/v1/responses"),
            &make_request_input("POST", "/v1/responses", "{}"),
        )
        .await;
    match res_b.value {
        RequestHookAction::Respond {
            status: 200,
            body: Some(body),
            ..
        } => {
            let v: Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(
                v["hasPollutedProto"],
                json!(false),
                "Object.prototype pollution must not leak across plugins"
            );
            assert_eq!(
                v["hasGlobalLeak"],
                json!(false),
                "globalThis mutation must not leak across plugins"
            );
            assert_eq!(v["retryAfter"], json!(3000));
        }
        other => panic!("expected 200 from plugin-b, got {other:?}"),
    }
}

#[tokio::test]
async fn classify_attempt_float_delay_and_reload_slug_validation_and_hardening() {
    let tmp = TempDir::new().unwrap();
    let allowed_dir = tmp.path().join("utf8_root");
    std::fs::create_dir_all(&allowed_dir).unwrap();
    let utf8_file = allowed_dir.join("cn.txt");
    std::fs::write(&utf8_file, "你好世界测试文本").unwrap();

    let site = make_site(
        "s-misc",
        "http://127.0.0.1:9999",
        None,
        vec![SitePluginBinding {
            plugin_id: "misc-tester".into(),
            enabled: true,
            config: json!({
                "utf8Path": utf8_file.to_string_lossy(),
                "missingPath": allowed_dir.join("does-not-exist.txt").to_string_lossy()
            }),
        }],
    );

    let (manager, _db, _live, _cfg, _clients) = setup_manager(
        &tmp,
        vec![site.clone()],
        PoolConfig::default(),
        vec![allowed_dir.clone()],
    )
    .await;

    // 1. reload_plugin must reject path traversal slugs
    assert!(
        manager.reload_plugin("../outside").is_err(),
        "reload_plugin must reject invalid slug '../outside'"
    );
    assert!(
        manager.reload_plugin("bad/slug").is_err(),
        "reload_plugin must reject slash slug"
    );

    // 2. Empty plugin object `export default definePlugin({})` must pass validation
    let empty_manifest = make_manifest("empty-plugin");
    manager
        .validate_plugin_source(&empty_manifest, "export default definePlugin({});")
        .await
        .expect("empty plugin object must validate");

    // 3. classifyAttempt returning JS float delayMs: 1234.6 parses as 1235
    let mut manifest = make_manifest("misc-tester");
    manifest.hooks = vec![
        "onRequest".into(),
        "classifyAttempt".into(),
        "onResponseBody".into(),
    ];
    manifest.permissions = vec!["fs_read_whitelist".into()];
    manager.register_in_memory_plugin(make_loaded_plugin(
        manifest,
        r#"
        export default definePlugin({
            async onRequest(req, ctx) {
                const tailText = await ctx.fs.readText(ctx.config.utf8Path, { tailBytes: 7, maxBytes: 5 });
                let uncErr = null;
                try {
                    await ctx.fs.readText("\\\\127.0.0.1\\share\\secret.txt");
                } catch (e) {
                    uncErr = String(e && e.message ? e.message : e);
                }
                let missingErr = null;
                try {
                    await ctx.fs.readText(ctx.config.missingPath);
                } catch (e) {
                    missingErr = String(e && e.message ? e.message : e);
                }
                return {
                    action: "respond",
                    status: 200,
                    bodyJson: {
                        tailText,
                        uncErr,
                        missingErr,
                        bareTokenKind: ctx.protocols.classifyRateLimitKind("Invalid bearer token provided"),
                        paramTokenKind: ctx.protocols.classifyRateLimitKind({ error: { param: "tokens", message: "limit" } }),
                        tokenRateKind: ctx.protocols.classifyRateLimitKind("token rate limit exceeded")
                    }
                };
            },
            classifyAttempt() {
                return {
                    action: "retry",
                    bucket: "rate_limit",
                    delayMs: 1234.6,
                    reason: "float_backoff"
                };
            },
            onResponseBody() {
                return {
                    action: "sse_events"
                };
            }
        });
        "#,
    ));

    let hook_ctx = make_hook_ctx(site.clone(), Protocol::OpenAi, "POST", "/v1/responses");
    let attempt_input = AttemptFailureInput {
        stage: "response_body".into(),
        status: Some(429),
        headers: HashMap::new(),
        body_text: Some("rate limited".into()),
        sse_event: None,
        connect_error_code: None,
        is_pre_connect: false,
        consecutive_connect_retries: 0,
        output_committed: false,
        has_response_output: false,
    };
    let decision = manager.classify_attempt(&hook_ctx, &attempt_input).await;
    match decision.value {
        AttemptDecision::Retry { delay_ms, .. } => {
            assert_eq!(delay_ms, 1235, "JS float 1234.6 must round to 1235");
        }
        other => panic!("expected Retry decision, got {other:?}"),
    }

    // 4. onResponseBody returning sse_events with missing events array must fail safe to Pass
    let body_res = manager
        .on_response_body(
            &hook_ctx,
            200,
            "application/json",
            &Bytes::from_static(b"{}"),
            false,
        )
        .await;
    assert!(
        matches!(body_res.value, ResponseBodyAction::Pass),
        "invalid sse_events payload must fall back to Pass"
    );

    // 5. Verify UNC rejection, uniform missing/outside error, UTF-8 boundary slicing, and tightened classifyRateLimitKind
    let req_res = manager
        .on_request(&hook_ctx, &make_request_input("POST", "/v1/responses", "{}"))
        .await;
    match req_res.value {
        RequestHookAction::Respond {
            status: 200,
            body: Some(body),
            ..
        } => {
            let v: Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(v["uncErr"], json!("Access denied: path is outside fs_read_whitelist"));
            assert_eq!(v["missingErr"], json!("Access denied: path is outside fs_read_whitelist"));
            assert!(
                !v["tailText"].as_str().unwrap().contains('\u{FFFD}'),
                "UTF-8 boundary slicing must not produce replacement chars: {:?}",
                v["tailText"]
            );
            assert_eq!(v["bareTokenKind"], json!("unknown"));
            assert_eq!(v["paramTokenKind"], json!("tokens"));
            assert_eq!(v["tokenRateKind"], json!("tokens"));
        }
        other => panic!("expected 200 Respond, got {other:?}"),
    }
}
