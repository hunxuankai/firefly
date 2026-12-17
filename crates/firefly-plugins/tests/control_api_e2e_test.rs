use std::fs;
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use axum::Router;
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::routing::{get, post};
use firefly_core::config::{AppConfig, AuthMode, ConfigStore, SiteConfig, SitePluginBinding};
use firefly_core::control_api::{ControlState, router as control_router};
use firefly_core::db::{Database, now_utc_timestamp};
use firefly_core::live::LiveStateManager;
use firefly_core::proxy::SiteClientPool;
use firefly_plugins::bridge::BridgeDeps;
use firefly_plugins::github::GitHubConfig;
use firefly_plugins::manifest::{LoadedPlugin, PluginManifest, PluginRepository, PluginSource};
use firefly_plugins::package::{inspect_zip_package, pack_plugin_to_zip};
use firefly_plugins::{PluginManager, VERSION};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::net::TcpListener;

struct E2eHarness {
    _tmp: TempDir,
    base_url: String,
    token: String,
    manager: PluginManager,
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

async fn spawn_real_control_api(initial_cfg: AppConfig) -> E2eHarness {
    let tmp = TempDir::new().expect("tempdir");
    let config_store = Arc::new(ConfigStore::new(tmp.path().to_path_buf()));
    config_store.save(&initial_cfg).expect("save config");
    let config = Arc::new(RwLock::new(initial_cfg));
    let clients = Arc::new(SiteClientPool::new());
    let db = Database::open(&tmp.path().join("data.db")).expect("open db");
    let live = LiveStateManager::new(Some(tmp.path().join("live-status.json")));
    let deps = BridgeDeps::new(db.clone(), live.clone(), clients.clone(), None);
    let plugins_dir = tmp.path().join("plugins");
    fs::create_dir_all(&plugins_dir).expect("create plugins dir");

    let manager = PluginManager::new(plugins_dir, config.clone(), deps)
        .await
        .expect("init PluginManager");

    let token = "e2e-bearer-token-abcdef0123456789".to_string();
    let state = ControlState {
        config_store,
        config,
        clients,
        db,
        live,
        dispatcher: Arc::new(manager.clone()),
        plugins: Arc::new(manager.clone()),
        auth_token: token.clone(),
        proxy_addr: "127.0.0.1:17890".to_string(),
        started_at: now_utc_timestamp(),
        started_instant: Instant::now(),
    };

    let base_url = spawn_axum(control_router(state)).await;
    let client = reqwest::Client::builder()
        .no_proxy()
        .build()
        .expect("build client");

    E2eHarness {
        _tmp: tmp,
        base_url,
        token,
        manager,
        client,
    }
}

fn make_test_plugin_zip(id: &str, version: &str, repo: Option<PluginRepository>) -> Vec<u8> {
    let manifest = PluginManifest {
        manifest_version: 1,
        id: id.to_string(),
        version: version.to_string(),
        min_host_version: Some("0.1.0".to_string()),
        name: format!("Plugin {id}"),
        display_name: format!("测试插件 {id}"),
        description: format!("用于端到端验证的插件 {id} v{version}"),
        author: Some("firefly-test".to_string()),
        tags: vec!["test".to_string()],
        protocols: vec!["*".to_string()],
        match_rule: None,
        hooks: vec!["onRequest".to_string()],
        permissions: Vec::new(),
        repository: repo,
        config_schema: json!({ "type": "object" }),
        default_config: json!({ "greeting": "hi" }),
    };
    let loaded = LoadedPlugin {
        manifest,
        source: PluginSource::Local,
        code: r#"export default definePlugin({ onRequest(req) { return { action: "pass" }; } });"#
            .to_string(),
        readme: Some(format!("# {id}\nVersion {version}\n")),
        dir_path: None,
        builtin_override: false,
    };
    pack_plugin_to_zip(&loaded).expect("pack test zip")
}

#[tokio::test]
async fn plugins_list_detail_config_and_sdk_self_docs() {
    let h = spawn_real_control_api(AppConfig::default()).await;

    // GET /api/v1/plugins -> all 3 built-in plugins with Chinese displayName & description
    let list: Value = h
        .client
        .get(format!("{}/api/v1/plugins", h.base_url))
        .bearer_auth(&h.token)
        .send()
        .await
        .expect("list plugins")
        .json()
        .await
        .expect("json");
    let plugins = list["plugins"].as_array().expect("plugins array");
    assert_eq!(plugins.len(), 3);

    let ids: Vec<&str> = plugins
        .iter()
        .filter_map(|p| p["id"].as_str())
        .collect();
    assert!(ids.contains(&"auto-retry"));
    assert!(ids.contains(&"codex-compat"));
    assert!(ids.contains(&"anyrouter-websearch"));

    for p in plugins {
        let display_name = p["displayName"].as_str().expect("displayName string");
        let description = p["description"].as_str().expect("description string");
        assert!(
            display_name.chars().any(|c| ('\u{4e00}'..='\u{9fff}').contains(&c)),
            "expected Chinese displayName for {}, got {display_name}",
            p["id"]
        );
        assert!(
            description.chars().any(|c| ('\u{4e00}'..='\u{9fff}').contains(&c)),
            "expected Chinese description for {}, got {description}",
            p["id"]
        );
        assert_eq!(p["source"], "builtin");
        assert_eq!(p["enabled"], true);
        assert_eq!(p["hasReadme"], true);
    }

    // GET /api/v1/plugins/anyrouter-websearch -> includes readme
    let detail: Value = h
        .client
        .get(format!("{}/api/v1/plugins/anyrouter-websearch", h.base_url))
        .bearer_auth(&h.token)
        .send()
        .await
        .expect("get plugin")
        .json()
        .await
        .expect("json");
    assert_eq!(detail["id"], "anyrouter-websearch");
    assert!(
        detail["readme"]
            .as_str()
            .is_some_and(|r| !r.trim().is_empty())
    );

    // PUT /api/v1/plugins/auto-retry/config -> updates globalConfig and toggles enabled
    let updated: Value = h
        .client
        .put(format!("{}/api/v1/plugins/auto-retry/config", h.base_url))
        .bearer_auth(&h.token)
        .json(&json!({
            "config": { "maxTotalRetries": 12 },
            "enabled": false
        }))
        .send()
        .await
        .expect("put plugin config")
        .json()
        .await
        .expect("json");
    assert_eq!(updated["enabled"], false);
    assert_eq!(updated["globalConfig"]["maxTotalRetries"], 12);

    // Omitting `config` leaves existing globalConfig intact while toggling `enabled`
    let preserved: Value = h
        .client
        .put(format!("{}/api/v1/plugins/auto-retry/config", h.base_url))
        .bearer_auth(&h.token)
        .json(&json!({ "enabled": true }))
        .send()
        .await
        .expect("put plugin enabled only")
        .json()
        .await
        .expect("json");
    assert_eq!(preserved["enabled"], true);
    assert_eq!(preserved["globalConfig"]["maxTotalRetries"], 12);

    // Explicit `{"config": null}` clears globalConfig
    let cleared: Value = h
        .client
        .put(format!("{}/api/v1/plugins/auto-retry/config", h.base_url))
        .bearer_auth(&h.token)
        .json(&json!({ "config": null }))
        .send()
        .await
        .expect("clear plugin config")
        .json()
        .await
        .expect("json");
    assert_eq!(cleared["enabled"], true);
    assert!(
        cleared["globalConfig"].is_null(),
        "expected globalConfig to be null after clearing, got: {cleared}"
    );

    // GET /api/v1/sdk/overview
    let overview: Value = h
        .client
        .get(format!("{}/api/v1/sdk/overview", h.base_url))
        .bearer_auth(&h.token)
        .send()
        .await
        .expect("sdk overview")
        .json()
        .await
        .expect("json");
    assert_eq!(overview["apiVersion"], "1.0");
    assert_eq!(overview["hooks"].as_array().unwrap().len(), 6);
    assert_eq!(overview["permissions"].as_array().unwrap().len(), 4);

    // GET /api/v1/sdk/types (text/plain default)
    let types_resp = h
        .client
        .get(format!("{}/api/v1/sdk/types", h.base_url))
        .bearer_auth(&h.token)
        .send()
        .await
        .expect("sdk types");
    assert_eq!(types_resp.status(), StatusCode::OK);
    let ct = types_resp
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    assert!(ct.starts_with("text/plain"), "unexpected content-type: {ct}");
    let dts = types_resp.text().await.expect("dts text");
    assert!(dts.contains("definePlugin"), "expected definePlugin in index.d.ts");
    assert!(dts.contains("HostContext"), "expected HostContext in index.d.ts");

    // GET /api/v1/sdk/types?format=json
    let types_json: Value = h
        .client
        .get(format!("{}/api/v1/sdk/types?format=json", h.base_url))
        .bearer_auth(&h.token)
        .send()
        .await
        .expect("sdk types json")
        .json()
        .await
        .expect("json");
    assert!(types_json["content"].as_str().unwrap().contains("HostContext"));

    // GET /api/v1/sdk/manifest-schema
    let schema: Value = h
        .client
        .get(format!("{}/api/v1/sdk/manifest-schema", h.base_url))
        .bearer_auth(&h.token)
        .send()
        .await
        .expect("sdk schema")
        .json()
        .await
        .expect("json");
    assert_eq!(schema["title"], "Firefly Plugin Manifest");
    assert!(schema["properties"]["displayName"].is_object());

    // GET /api/v1/sdk/examples & /api/v1/sdk/examples/anyrouter-websearch
    let examples: Value = h
        .client
        .get(format!("{}/api/v1/sdk/examples", h.base_url))
        .bearer_auth(&h.token)
        .send()
        .await
        .expect("sdk examples")
        .json()
        .await
        .expect("json");
    assert_eq!(examples["examples"].as_array().unwrap().len(), 3);

    let ws_example: Value = h
        .client
        .get(format!(
            "{}/api/v1/sdk/examples/anyrouter-websearch",
            h.base_url
        ))
        .bearer_auth(&h.token)
        .send()
        .await
        .expect("sdk example detail")
        .json()
        .await
        .expect("json");
    assert_eq!(ws_example["id"], "anyrouter-websearch");
    assert_eq!(ws_example["manifest"]["id"], "anyrouter-websearch");
    let source_ts = ws_example["sourceTs"].as_str().expect("sourceTs string");
    assert!(source_ts.contains("onRequest"), "expected TS source in sourceTs");
    assert!(source_ts.contains("web_search"), "expected web_search logic in sourceTs");
}

#[tokio::test]
async fn export_zip_install_zip_and_validate_plugin_dir_or_zip() {
    let h = spawn_real_control_api(AppConfig::default()).await;

    // GET /api/v1/plugins/auto-retry/export -> valid ZIP with checksums
    let export_resp = h
        .client
        .get(format!("{}/api/v1/plugins/auto-retry/export", h.base_url))
        .bearer_auth(&h.token)
        .send()
        .await
        .expect("export zip");
    assert_eq!(export_resp.status(), StatusCode::OK);
    assert_eq!(
        export_resp
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok()),
        Some("application/zip")
    );
    let disp = export_resp
        .headers()
        .get("content-disposition")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    assert!(disp.contains("auto-retry-"), "unexpected disposition: {disp}");
    let zip_bytes = export_resp.bytes().await.expect("zip bytes");
    let pkg = inspect_zip_package(&zip_bytes, VERSION).expect("exported zip must pass inspection");
    assert_eq!(pkg.manifest.id, "auto-retry");

    // POST /api/v1/debug/validate-plugin on a valid temp plugin dir (using dist/index.js)
    let valid_dir = TempDir::new().expect("valid plugin dir");
    fs::create_dir_all(valid_dir.path().join("dist")).expect("mkdir dist");
    fs::write(
        valid_dir.path().join("manifest.json"),
        serde_json::to_string_pretty(&json!({
            "manifestVersion": 1,
            "id": "valid-demo",
            "version": "1.0.0",
            "name": "Valid Demo",
            "displayName": "有效示例插件",
            "description": "用于验证目录校验的插件",
            "protocols": ["*"],
            "hooks": ["onRequest"],
            "permissions": []
        }))
        .unwrap(),
    )
    .expect("write manifest");
    fs::write(
        valid_dir.path().join("dist").join("index.js"),
        r#"export default definePlugin({ onRequest() { return { action: "pass" }; } });"#,
    )
    .expect("write dist/index.js");

    let valid_res: Value = h
        .client
        .post(format!("{}/api/v1/debug/validate-plugin", h.base_url))
        .bearer_auth(&h.token)
        .json(&json!({ "path": valid_dir.path().to_string_lossy() }))
        .send()
        .await
        .expect("validate valid dir")
        .json()
        .await
        .expect("json");
    assert_eq!(valid_res["valid"], true, "expected valid=true, got: {valid_res}");
    assert!(valid_res["errors"].as_array().unwrap().is_empty());
    assert_eq!(valid_res["manifest"]["id"], "valid-demo");

    // POST /api/v1/debug/validate-plugin on a broken plugin dir (JS syntax error)
    let broken_dir = TempDir::new().expect("broken plugin dir");
    fs::write(
        broken_dir.path().join("manifest.json"),
        serde_json::to_string_pretty(&json!({
            "manifestVersion": 1,
            "id": "broken-demo",
            "version": "1.0.0",
            "name": "Broken Demo",
            "displayName": "损坏示例插件",
            "description": "包含语法错误的插件",
            "protocols": ["*"],
            "hooks": ["onRequest"],
            "permissions": []
        }))
        .unwrap(),
    )
    .expect("write manifest");
    fs::write(
        broken_dir.path().join("index.js"),
        "var __fireflyPlugin = { default: { onRequest( { SYNTAX ERROR !!!",
    )
    .expect("write broken js");

    let broken_res: Value = h
        .client
        .post(format!("{}/api/v1/debug/validate-plugin", h.base_url))
        .bearer_auth(&h.token)
        .json(&json!({ "path": broken_dir.path().to_string_lossy() }))
        .send()
        .await
        .expect("validate broken dir")
        .json()
        .await
        .expect("json");
    assert_eq!(broken_res["valid"], false);
    assert!(
        !broken_res["errors"].as_array().unwrap().is_empty(),
        "expected non-empty errors for broken plugin"
    );

    // Validate a .zip file AND install from raw ZIP bytes
    let custom_zip = make_test_plugin_zip("custom-zip-plugin", "1.0.0", None);
    let zip_file = valid_dir.path().join("custom-zip-plugin-1.0.0.zip");
    fs::write(&zip_file, &custom_zip).expect("write zip file");

    let zip_val_res: Value = h
        .client
        .post(format!("{}/api/v1/debug/validate-plugin", h.base_url))
        .bearer_auth(&h.token)
        .json(&json!({ "path": zip_file.to_string_lossy() }))
        .send()
        .await
        .expect("validate zip")
        .json()
        .await
        .expect("json");
    assert_eq!(zip_val_res["valid"], true);

    let install_resp = h
        .client
        .post(format!("{}/api/v1/plugins/install/zip", h.base_url))
        .bearer_auth(&h.token)
        .header("content-type", "application/zip")
        .body(custom_zip)
        .send()
        .await
        .expect("install raw zip");
    assert_eq!(install_resp.status(), StatusCode::CREATED);
    let installed: Value = install_resp.json().await.expect("json");
    assert_eq!(installed["id"], "custom-zip-plugin");
    assert_eq!(installed["source"], "local");

    // Installing again via JSON { path, overwrite: false } returns 409 Conflict, overwrite: true succeeds
    let conflict_resp = h
        .client
        .post(format!("{}/api/v1/plugins/install/zip", h.base_url))
        .bearer_auth(&h.token)
        .json(&json!({ "path": zip_file.to_string_lossy(), "overwrite": false }))
        .send()
        .await
        .expect("install zip path conflict");
    assert_eq!(conflict_resp.status(), StatusCode::CONFLICT);

    let overwrite_resp = h
        .client
        .post(format!("{}/api/v1/plugins/install/zip", h.base_url))
        .bearer_auth(&h.token)
        .json(&json!({ "path": zip_file.to_string_lossy(), "overwrite": true }))
        .send()
        .await
        .expect("install zip path overwrite");
    assert_eq!(overwrite_resp.status(), StatusCode::CREATED);
}

#[tokio::test]
async fn debug_test_pipeline_runs_codex_compat_and_anyrouter_websearch() {
    // Mock Gemini endpoint for anyrouter-websearch
    let mock_gemini = Router::new().route(
        "/v1beta/models/gemini-4-neon:generateContent",
        post(|| async {
            let payload = json!({
                "candidates": [{
                    "content": {
                        "parts": [
                            { "text": "Rust 2024 edition brings ergonomic improvements." }
                        ]
                    },
                    "groundingMetadata": {
                        "groundingChunks": [
                            {
                                "web": {
                                    "title": "Rust Edition Guide",
                                    "uri": "https://doc.rust-lang.org/edition-guide/"
                                }
                            }
                        ]
                    }
                }]
            });
            (
                StatusCode::OK,
                [("content-type", "application/json")],
                payload.to_string(),
            )
                .into_response()
        }),
    );
    let gemini_url = spawn_axum(mock_gemini).await;

    let initial_cfg = AppConfig {
        active_site_id: Some("codex-site".to_string()),
        sites: vec![
            SiteConfig {
                id: "codex-site".to_string(),
                name: "Codex Site".to_string(),
                base_url: "http://127.0.0.1:1".to_string(),
                protocols: vec!["openai".to_string()],
                auth_mode: AuthMode::Passthrough,
                api_key: None,
                proxy_url: None,
                plugins: vec![SitePluginBinding {
                    plugin_id: "codex-compat".to_string(),
                    enabled: true,
                    config: json!({}),
                }],
            },
            SiteConfig {
                id: "anyrouter".to_string(),
                name: "AnyRouter".to_string(),
                base_url: gemini_url,
                protocols: vec!["anthropic".to_string(), "gemini".to_string()],
                auth_mode: AuthMode::UseSiteKey,
                api_key: Some("sk-test-gemini-key".to_string()),
                proxy_url: None,
                plugins: vec![SitePluginBinding {
                    plugin_id: "anyrouter-websearch".to_string(),
                    enabled: true,
                    config: json!({}),
                }],
            },
        ],
        ..AppConfig::default()
    };

    let h = spawn_real_control_api(initial_cfg).await;

    // 1. codex-compat rewrites /responses -> /v1/responses
    let codex_res: Value = h
        .client
        .post(format!("{}/api/v1/debug/test-pipeline", h.base_url))
        .bearer_auth(&h.token)
        .json(&json!({
            "siteId": "codex-site",
            "method": "POST",
            "path": "/responses",
            "headers": { "content-type": "application/json" },
            "body": { "model": "gpt-5", "input": "hello" }
        }))
        .send()
        .await
        .expect("test codex-compat pipeline")
        .json()
        .await
        .expect("json");
    assert_eq!(codex_res["action"], "rewrite");
    assert_eq!(codex_res["rewritten"]["path"], "/v1/responses");
    let execs = codex_res["executions"].as_array().expect("executions");
    assert!(
        execs
            .iter()
            .any(|e| e["plugin_id"] == "codex-compat" && e["action"] == "rewrite"),
        "expected codex-compat rewrite execution: {execs:?}"
    );

    // 2. anyrouter-websearch intercepts web_search_20250305 and calls mock Gemini server
    let ws_res: Value = h
        .client
        .post(format!("{}/api/v1/debug/test-pipeline", h.base_url))
        .bearer_auth(&h.token)
        .json(&json!({
            "siteId": "anyrouter",
            "method": "POST",
            "path": "/v1/messages",
            "headers": { "content-type": "application/json" },
            "body": {
                "model": "claude-sonnet-4-5",
                "max_tokens": 512,
                "stream": true,
                "messages": [
                    { "role": "user", "content": "What is new in Rust 2024 edition?" }
                ],
                "tools": [
                    { "type": "web_search_20250305", "name": "web_search" }
                ]
            }
        }))
        .send()
        .await
        .expect("test anyrouter-websearch pipeline")
        .json()
        .await
        .expect("json");
    assert_eq!(
        ws_res["action"], "respond",
        "expected anyrouter-websearch to short-circuit respond, got: {ws_res}"
    );
    assert_eq!(ws_res["shortCircuit"]["status"], 200);
    let sse_events = ws_res["shortCircuit"]["sseEvents"]
        .as_array()
        .expect("sseEvents array");
    assert!(!sse_events.is_empty(), "expected synthesized Anthropic SSE events");
    let combined_sse: String = sse_events
        .iter()
        .filter_map(|e| e["data"].as_str())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        combined_sse.contains("Rust Edition Guide"),
        "expected Gemini grounding result in SSE events: {combined_sse}"
    );
}

#[tokio::test]
async fn check_updates_non_blocking_returns_immediately_and_update_rollback_work() {
    let repo = PluginRepository {
        repo_type: "github".to_string(),
        repo: "acme/firefly-demo-plugin".to_string(),
        subdir: None,
    };
    let v1_zip = make_test_plugin_zip("demo-gh-plugin", "1.0.0", Some(repo.clone()));
    let v2_zip = make_test_plugin_zip("demo-gh-plugin", "2.0.0", Some(repo));
    let v2_zip_shared = Arc::new(v2_zip);

    // Bind first so we can put the real download URL in the release asset response!
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    let gh_base = format!("http://{addr}");
    let download_url = format!("{gh_base}/download/v2.zip");

    let mock_gh_app = Router::new()
        .route(
            "/repos/acme/firefly-demo-plugin/releases/latest",
            get({
                let dl = download_url.clone();
                move || {
                    let dl = dl.clone();
                    async move {
                        tokio::time::sleep(Duration::from_millis(1200)).await;
                        axum::Json(json!({
                            "tag_name": "v2.0.0",
                            "assets": [
                                {
                                    "name": "demo-gh-plugin-2.0.0.zip",
                                    "browser_download_url": dl
                                }
                            ]
                        }))
                    }
                }
            }),
        )
        .route(
            "/download/v2.zip",
            get({
                let z = v2_zip_shared.clone();
                move || {
                    let z = z.clone();
                    async move { (StatusCode::OK, [("content-type", "application/zip")], (*z).clone()) }
                }
            }),
        );
    tokio::spawn(async move {
        let _ = axum::serve(listener, mock_gh_app).await;
    });

    let h = spawn_real_control_api(AppConfig::default()).await;
    h.manager.set_github_config(GitHubConfig {
        api_base_url: gh_base.clone(),
        raw_base_url: gh_base.clone(),
        request_timeout: Duration::from_secs(5),
        download_timeout: Duration::from_secs(5),
        cache_ttl_secs: 600,
        token: None,
        proxy_url: None,
    });

    // Install v1.0.0 via ZIP first
    let install_resp = h
        .client
        .post(format!("{}/api/v1/plugins/install/zip", h.base_url))
        .bearer_auth(&h.token)
        .header("content-type", "application/zip")
        .body(v1_zip)
        .send()
        .await
        .expect("install v1");
    assert_eq!(install_resp.status(), StatusCode::CREATED);

    // POST /api/v1/plugins/check-updates with blocking: false MUST return immediately (< 500ms)
    let started = Instant::now();
    let check_res: Value = h
        .client
        .post(format!("{}/api/v1/plugins/check-updates", h.base_url))
        .bearer_auth(&h.token)
        .json(&json!({ "force": true, "blocking": false }))
        .send()
        .await
        .expect("non-blocking check-updates")
        .json()
        .await
        .expect("json");
    let elapsed = started.elapsed();
    assert!(
        elapsed < Duration::from_millis(600),
        "non-blocking check-updates blocked for {elapsed:?}"
    );
    let updates = check_res["updates"].as_array().expect("updates array");
    let demo_status = updates
        .iter()
        .find(|u| u["pluginId"] == "demo-gh-plugin")
        .expect("demo-gh-plugin status");
    assert_eq!(demo_status["checking"], true);

    // POST /api/v1/plugins/demo-gh-plugin/update -> upgrades to 2.0.0 and creates backup 1.0.0
    let updated: Value = h
        .client
        .post(format!("{}/api/v1/plugins/demo-gh-plugin/update", h.base_url))
        .bearer_auth(&h.token)
        .send()
        .await
        .expect("update plugin")
        .json()
        .await
        .expect("json");
    assert_eq!(updated["version"], "2.0.0");
    assert!(
        updated["backups"]
            .as_array()
            .unwrap()
            .iter()
            .any(|b| b == "1.0.0"),
        "expected backup 1.0.0 in {updated}"
    );

    // POST /api/v1/plugins/demo-gh-plugin/rollback -> restores 1.0.0
    let rolled_back: Value = h
        .client
        .post(format!(
            "{}/api/v1/plugins/demo-gh-plugin/rollback",
            h.base_url
        ))
        .bearer_auth(&h.token)
        .json(&json!({ "version": "1.0.0" }))
        .send()
        .await
        .expect("rollback plugin")
        .json()
        .await
        .expect("json");
    assert_eq!(rolled_back["version"], "1.0.0");
}
