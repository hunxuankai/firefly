use std::collections::HashMap;
use std::io::{Cursor, Read as _, Write as _};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::routing::get;
use axum::{Json, Router};
use bytes::Bytes;
use firefly_core::config::{AppConfig, AuthMode, SiteConfig, SitePluginBinding};
use firefly_core::db::Database;
use firefly_core::hooks::{
    HookContextInfo, PluginDispatcher, RequestHookAction, RequestHookInput,
};
use firefly_core::live::{LiveEvent, LiveStateManager};
use firefly_core::protocol::Protocol;
use firefly_core::proxy::SiteClientPool;
use firefly_plugins::PluginManager;
use firefly_plugins::bridge::BridgeDeps;
use firefly_plugins::github::{GitHubConfig, GitHubSourceSpec};
use firefly_plugins::manifest::{LoadedPlugin, PluginManifest, PluginRepository, PluginSource};
use firefly_plugins::package::{MAX_ZIP_ENTRIES, inspect_zip_package, pack_plugin_to_zip};
use firefly_plugins::runtime::{PoolConfig, QuickJsPool};
use serde_json::json;
use tempfile::TempDir;
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

fn make_manifest(id: &str, version: &str, repo: Option<PluginRepository>) -> PluginManifest {
    PluginManifest {
        manifest_version: 1,
        id: id.to_string(),
        version: version.to_string(),
        min_host_version: Some("0.1.0".to_string()),
        name: format!("Plugin {id}"),
        display_name: format!("Plugin {id}"),
        description: format!("Distribution test plugin {id} v{version}"),
        author: Some("Acme".to_string()),
        tags: vec!["test".to_string()],
        protocols: vec!["*".to_string()],
        match_rule: None,
        hooks: vec!["onRequest".to_string()],
        permissions: Vec::new(),
        repository: repo,
        config_schema: json!({}),
        default_config: json!({}),
    }
}

fn make_version_header_plugin(
    id: &str,
    version: &str,
    repo: Option<PluginRepository>,
) -> LoadedPlugin {
    let manifest = make_manifest(id, version, repo);
    let code = format!(
        r#"
export default {{
  onRequest(req, ctx) {{
    return {{
      action: "rewrite",
      headers: {{
        "x-plugin-id": "{id}",
        "x-plugin-version": "{version}"
      }}
    }};
  }}
}};
"#
    );
    LoadedPlugin {
        manifest,
        source: PluginSource::Local,
        code,
        readme: Some(format!("# {id} {version}\n")),
        dir_path: None,
        builtin_override: false,
    }
}

fn make_site_with_plugin(plugin_id: &str) -> SiteConfig {
    SiteConfig {
        id: "site-dist".to_string(),
        name: "Distribution Test Site".to_string(),
        base_url: "http://127.0.0.1:9999".to_string(),
        protocols: vec!["openai".into(), "anthropic".into()],
        auth_mode: AuthMode::Passthrough,
        api_key: None,
        proxy_url: None,
        plugins: vec![SitePluginBinding {
            plugin_id: plugin_id.to_string(),
            enabled: true,
            config: json!({}),
        }],
    }
}

fn make_hook_ctx(site: SiteConfig) -> HookContextInfo {
    HookContextInfo {
        request_id: "req-dist-1".to_string(),
        site,
        protocol: Protocol::OpenAi,
        method: "POST".to_string(),
        path: "/v1/chat/completions".to_string(),
        query: None,
        attempt: 1,
        bucket_retries: HashMap::new(),
        total_retries: 0,
        elapsed_ms: 1,
        cancel: CancellationToken::new(),
    }
}

fn make_request_input() -> RequestHookInput {
    RequestHookInput {
        method: "POST".to_string(),
        path: "/v1/chat/completions".to_string(),
        query: None,
        headers: HashMap::new(),
        body: Bytes::from_static(br#"{"model":"gpt-4o"}"#),
        body_is_compressed: false,
    }
}

async fn setup_manager(
    tmp: &TempDir,
    gh_cfg: GitHubConfig,
) -> (PluginManager, Database, LiveStateManager) {
    let db = Database::open(&tmp.path().join("firefly.db")).expect("open sqlite db");
    let live = LiveStateManager::new(None);
    let clients = Arc::new(SiteClientPool::new());
    let config = Arc::new(RwLock::new(AppConfig::default()));
    let deps = BridgeDeps::new(db.clone(), live.clone(), clients, None);
    let pool = Arc::new(
        QuickJsPool::with_config(PoolConfig {
            pool_size: 2,
            ..PoolConfig::default()
        })
        .await
        .expect("init quickjs pool"),
    );

    let plugins_dir = tmp.path().join("plugins");
    std::fs::create_dir_all(&plugins_dir).expect("create plugins dir");

    let manager = PluginManager::with_pool(plugins_dir, config, deps, pool)
        .await
        .expect("create PluginManager")
        .with_github_config(gh_cfg);

    (manager, db, live)
}

async fn invoke_version_header(manager: &PluginManager, plugin_id: &str) -> Option<String> {
    let site = make_site_with_plugin(plugin_id);
    let ctx = make_hook_ctx(site);
    let input = make_request_input();
    let result = manager.on_request(&ctx, &input).await;
    match result.value {
        RequestHookAction::Rewrite {
            headers: Some(hdrs),
            ..
        } => hdrs.get("x-plugin-version").cloned(),
        _ => None,
    }
}

fn tamper_zip_entry(zip_bytes: &[u8], target_name: &str) -> Vec<u8> {
    let mut archive = ZipArchive::new(Cursor::new(zip_bytes)).expect("open original zip");
    let mut out_cursor = Cursor::new(Vec::new());
    {
        let mut writer = ZipWriter::new(&mut out_cursor);
        let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
        for i in 0..archive.len() {
            let mut file = archive.by_index(i).expect("read entry");
            let name = file.name().to_string();
            let mut data = Vec::new();
            file.read_to_end(&mut data).expect("read bytes");
            if name == target_name {
                data.push(b' ');
            }
            writer.start_file(name, opts).expect("start entry");
            writer.write_all(&data).expect("write bytes");
        }
        writer.finish().expect("finish tampered zip");
    }
    out_cursor.into_inner()
}

fn build_zip_with_entries(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut cursor = Cursor::new(Vec::new());
    {
        let mut writer = ZipWriter::new(&mut cursor);
        let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
        for (name, bytes) in entries {
            writer.start_file(*name, opts).expect("start entry");
            writer.write_all(bytes).expect("write entry");
        }
        writer.finish().expect("finish zip");
    }
    cursor.into_inner()
}

// ---------------------------------------------------------------------------
// Test 1: ZIP Export, SHA-256 Tamper Rejection, ZipSlip Protection & Clean Import
// ---------------------------------------------------------------------------
#[tokio::test]
async fn zip_export_tamper_rejection_zipslip_and_clean_import() {
    let tmp = TempDir::new().expect("tempdir");
    let (manager, _db, _live) = setup_manager(&tmp, GitHubConfig::default()).await;

    // 1a. Deterministic export of built-in `auto-retry`.
    let exported_a = manager
        .export_plugin_zip("auto-retry")
        .expect("export auto-retry");
    let exported_b = manager
        .export_plugin_zip("auto-retry")
        .expect("export auto-retry second time");
    assert_eq!(
        exported_a, exported_b,
        "pack_plugin_to_zip must produce deterministic bytes"
    );

    // 1b. Tamper 1 byte inside `index.js` while keeping `checksums.json` intact -> rejected.
    let tampered = tamper_zip_entry(&exported_a, "index.js");
    let err = manager
        .install_from_zip(&tampered, false)
        .await
        .expect_err("tampered ZIP must be rejected");
    let err_msg = format!("{err:#}");
    assert!(
        err_msg.contains("checksum mismatch"),
        "expected SHA-256 checksum mismatch error, got: {err_msg}"
    );

    // 1c. Craft ZipSlip archives (`../evil.txt`, `/evil.txt`, `C:evil.txt`) -> rejected immediately.
    let zipslip_parent = build_zip_with_entries(&[("../evil.txt", b"pwned")]);
    let err_parent = inspect_zip_package(&zipslip_parent, "0.1.0")
        .expect_err("ZipSlip parent traversal must be rejected");
    assert!(
        format!("{err_parent:#}").contains(".."),
        "unexpected error: {err_parent:#}"
    );

    let zipslip_abs = build_zip_with_entries(&[("/evil.txt", b"pwned")]);
    assert!(
        inspect_zip_package(&zipslip_abs, "0.1.0").is_err(),
        "leading slash zip entry must be rejected"
    );

    let zipslip_drive = build_zip_with_entries(&[(r"C:\evil.txt", b"pwned")]);
    assert!(
        inspect_zip_package(&zipslip_drive, "0.1.0").is_err(),
        "drive letter zip entry must be rejected"
    );

    // 1d. Import valid flat-root `.zip` for custom plugin `hello-zip@1.0.0` -> executable in QuickJS!
    let custom_plugin = make_version_header_plugin("hello-zip", "1.0.0", None);
    let valid_zip = pack_plugin_to_zip(&custom_plugin).expect("pack hello-zip");
    let installed = manager
        .install_from_zip(&valid_zip, false)
        .await
        .expect("install hello-zip from ZIP");
    assert_eq!(installed.manifest.id, "hello-zip");
    assert_eq!(installed.manifest.version, "1.0.0");
    assert_eq!(installed.source, PluginSource::Local);
    assert!(manager.plugins_dir().join("hello-zip/.source.json").is_file());

    let header_ver = invoke_version_header(&manager, "hello-zip").await;
    assert_eq!(
        header_ver.as_deref(),
        Some("1.0.0"),
        "installed hello-zip must execute immediately in QuickJS"
    );

    // 1e. Also verify single top-level folder layout (`nested-zip/manifest.json`, `nested-zip/index.js`).
    let nested_manifest = serde_json::to_vec_pretty(&make_manifest("nested-zip", "1.0.0", None))
        .expect("serialize manifest");
    let nested_code = br#"
export default {
  onRequest() {
    return { action: "rewrite", headers: { "x-plugin-version": "nested-1.0.0" } };
  }
};
"#;
    let nested_zip = build_zip_with_entries(&[
        ("nested-zip-1.0.0/manifest.json", &nested_manifest),
        ("nested-zip-1.0.0/index.js", nested_code),
    ]);
    let nested_installed = manager
        .install_from_zip(&nested_zip, false)
        .await
        .expect("install nested-zip");
    assert_eq!(nested_installed.manifest.id, "nested-zip");
    assert_eq!(
        invoke_version_header(&manager, "nested-zip").await.as_deref(),
        Some("nested-1.0.0")
    );
}

// ---------------------------------------------------------------------------
// Mock GitHub Server State (shared across Tests 2, 3, and 4)
// ---------------------------------------------------------------------------
#[derive(Clone)]
struct MockGitHubState {
    base_url: String,
    demo_release_tag: Arc<RwLock<String>>,
    demo_zip_bytes: Arc<RwLock<Vec<u8>>>,
    sub_plug_manifest: Arc<RwLock<Vec<u8>>>,
    sub_plug_code: Arc<RwLock<Vec<u8>>>,
    demo_release_hits: Arc<AtomicUsize>,
    raw_hits: Arc<AtomicUsize>,
}

async fn start_mock_github_server(
    initial_tag: &str,
    initial_zip: Vec<u8>,
    sub_manifest: Vec<u8>,
    sub_code: Vec<u8>,
) -> MockGitHubState {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind mock GitHub listener");
    let addr = listener.local_addr().expect("mock local_addr");
    let base_url = format!("http://{addr}");

    let state = MockGitHubState {
        base_url: base_url.clone(),
        demo_release_tag: Arc::new(RwLock::new(initial_tag.to_string())),
        demo_zip_bytes: Arc::new(RwLock::new(initial_zip)),
        sub_plug_manifest: Arc::new(RwLock::new(sub_manifest)),
        sub_plug_code: Arc::new(RwLock::new(sub_code)),
        demo_release_hits: Arc::new(AtomicUsize::new(0)),
        raw_hits: Arc::new(AtomicUsize::new(0)),
    };

    let app = Router::new()
        // Standalone release API for acme/demo-plugin
        .route(
            "/api/repos/acme/demo-plugin/releases/latest",
            get(|State(st): State<MockGitHubState>| async move {
                st.demo_release_hits.fetch_add(1, Ordering::SeqCst);
                let tag = st.demo_release_tag.read().unwrap().clone();
                let ver = tag.trim_start_matches('v');
                Json(json!({
                    "tag_name": tag,
                    "html_url": format!("{}/releases/{tag}", st.base_url),
                    "assets": [
                        {
                            "name": format!("demo-plugin-{ver}.zip"),
                            "browser_download_url": format!("{}/downloads/demo-plugin-{ver}.zip", st.base_url)
                        }
                    ]
                }))
            }),
        )
        // Release ZIP download endpoint
        .route(
            "/downloads/{filename}",
            get(|State(st): State<MockGitHubState>| async move {
                let bytes = st.demo_zip_bytes.read().unwrap().clone();
                (StatusCode::OK, bytes)
            }),
        )
        // Monorepo API returns 404 for releases/latest so Strategy 2 raw fallback triggers
        .route(
            "/api/repos/acme/plugins-repo/releases/latest",
            get(|| async { StatusCode::NOT_FOUND }),
        )
        .route(
            "/api/repos/acme/plugins-repo",
            get(|| async { Json(json!({ "default_branch": "main" })) }),
        )
        // Raw monorepo subdir files
        .route(
            "/raw/acme/plugins-repo/main/plugins/sub-plug/manifest.json",
            get(|State(st): State<MockGitHubState>| async move {
                st.raw_hits.fetch_add(1, Ordering::SeqCst);
                let bytes = st.sub_plug_manifest.read().unwrap().clone();
                (StatusCode::OK, bytes)
            }),
        )
        .route(
            "/raw/acme/plugins-repo/main/plugins/sub-plug/dist/index.js",
            get(|State(st): State<MockGitHubState>| async move {
                st.raw_hits.fetch_add(1, Ordering::SeqCst);
                let bytes = st.sub_plug_code.read().unwrap().clone();
                (StatusCode::OK, bytes)
            }),
        )
        .route(
            "/raw/acme/plugins-repo/main/plugins/sub-plug/README.md",
            get(|| async { (StatusCode::OK, "# Sub Plug\n").into_response() }),
        )
        .with_state(state.clone());

    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    state
}

fn mock_github_config(base_url: &str) -> GitHubConfig {
    GitHubConfig {
        api_base_url: format!("{base_url}/api"),
        raw_base_url: format!("{base_url}/raw"),
        proxy_url: None,
        token: Some("ghp_test_token_12345".to_string()),
        request_timeout: Duration::from_secs(5),
        download_timeout: Duration::from_secs(10),
        cache_ttl_secs: 600,
    }
}

// ---------------------------------------------------------------------------
// Test 2: Pure-HTTPS GitHub Install (Releases ZIP + Raw Subdir Fallback)
// ---------------------------------------------------------------------------
#[tokio::test]
async fn pure_https_github_install_release_zip_and_raw_subdir_fallback() {
    let demo_repo = PluginRepository {
        repo_type: "github".to_string(),
        repo: "acme/demo-plugin".to_string(),
        subdir: None,
    };
    let demo_plugin = make_version_header_plugin("demo-plugin", "1.1.0", Some(demo_repo));
    let demo_zip = pack_plugin_to_zip(&demo_plugin).expect("pack demo-plugin");

    let sub_repo = PluginRepository {
        repo_type: "github".to_string(),
        repo: "acme/plugins-repo".to_string(),
        subdir: Some("plugins/sub-plug".to_string()),
    };
    let sub_plugin = make_version_header_plugin("sub-plug", "2.0.0", Some(sub_repo));
    let sub_manifest_bytes =
        serde_json::to_vec_pretty(&sub_plugin.manifest).expect("serialize sub-plug manifest");
    let sub_code_bytes = sub_plugin.code.as_bytes().to_vec();

    let mock = start_mock_github_server(
        "v1.1.0",
        demo_zip,
        sub_manifest_bytes,
        sub_code_bytes,
    )
    .await;

    let tmp = TempDir::new().expect("tempdir");
    let (manager, _db, _live) = setup_manager(&tmp, mock_github_config(&mock.base_url)).await;

    // 2a. Strategy 1: Releases ZIP install
    let installed_demo = manager
        .install_from_github("acme/demo-plugin", false)
        .await
        .expect("install acme/demo-plugin via Releases ZIP");
    assert_eq!(installed_demo.manifest.id, "demo-plugin");
    assert_eq!(installed_demo.manifest.version, "1.1.0");
    assert_eq!(installed_demo.source, PluginSource::GitHub);
    assert_eq!(
        invoke_version_header(&manager, "demo-plugin").await.as_deref(),
        Some("1.1.0")
    );

    // 2b. Strategy 2: Monorepo raw subdir fallback install
    let installed_sub = manager
        .install_from_github("acme/plugins-repo/plugins/sub-plug", false)
        .await
        .expect("install acme/plugins-repo/plugins/sub-plug via raw fallback");
    assert_eq!(installed_sub.manifest.id, "sub-plug");
    assert_eq!(installed_sub.manifest.version, "2.0.0");
    assert_eq!(installed_sub.source, PluginSource::GitHub);
    assert!(installed_sub.readme.as_deref().is_some_and(|r| r.contains("Sub Plug")));
    assert_eq!(
        invoke_version_header(&manager, "sub-plug").await.as_deref(),
        Some("2.0.0")
    );
}

// ---------------------------------------------------------------------------
// Test 3: Async Update Checker (Debounce Cache, SemVer & LiveEvent Streaming)
// ---------------------------------------------------------------------------
#[tokio::test]
async fn async_update_checker_debounce_cache_semver_and_live_event() {
    let demo_repo = PluginRepository {
        repo_type: "github".to_string(),
        repo: "acme/demo-plugin".to_string(),
        subdir: None,
    };
    let demo_v10 = make_version_header_plugin("demo-plugin", "1.0.0", Some(demo_repo.clone()));
    let demo_v12 = make_version_header_plugin("demo-plugin", "1.2.0", Some(demo_repo));
    let zip_v10 = pack_plugin_to_zip(&demo_v10).expect("pack v1.0.0");
    let zip_v12 = pack_plugin_to_zip(&demo_v12).expect("pack v1.2.0");

    let mock = start_mock_github_server("v1.2.0", zip_v12, Vec::new(), Vec::new()).await;

    let tmp = TempDir::new().expect("tempdir");
    let (manager, db, live) = setup_manager(&tmp, mock_github_config(&mock.base_url)).await;

    // Install demo-plugin@1.0.0 locally from ZIP (with GitHub repository metadata).
    manager
        .install_from_zip(&zip_v10, false)
        .await
        .expect("install demo-plugin@1.0.0");

    let mut rx = live.subscribe();

    // First check (uncached) hits mock server and emits LiveEvent::PluginUpdateCheck.
    let statuses = manager.check_updates(false).await;
    let demo_status = statuses
        .iter()
        .find(|s| s.plugin_id == "demo-plugin")
        .expect("demo-plugin status present");
    assert_eq!(demo_status.current_version, "1.0.0");
    assert_eq!(demo_status.latest_version.as_deref(), Some("1.2.0"));
    assert!(demo_status.has_update);
    assert!(!demo_status.from_cache);
    assert!(demo_status.error.is_none());

    let hits_after_first = mock.demo_release_hits.load(Ordering::SeqCst);
    assert_eq!(hits_after_first, 1, "first check must make 1 HTTP hit");

    // Verify SQLite cache row was persisted.
    let cached_row = db
        .get_update_cache("demo-plugin")
        .expect("read update_cache")
        .expect("cache row exists");
    assert_eq!(cached_row.latest_version.as_deref(), Some("1.2.0"));

    // Verify LiveEvent::PluginUpdateCheck was emitted.
    let mut saw_demo_event = false;
    while let Ok(ev) = rx.try_recv() {
        if let LiveEvent::PluginUpdateCheck {
            plugin_id,
            latest_version,
            has_update,
            error,
        } = ev
            && plugin_id == "demo-plugin"
        {
            assert_eq!(latest_version.as_deref(), Some("1.2.0"));
            assert!(has_update);
            assert!(error.is_none());
            saw_demo_event = true;
        }
    }
    assert!(
        saw_demo_event,
        "expected LiveEvent::PluginUpdateCheck for demo-plugin"
    );

    // Second check with force=false MUST use SQLite cache and make ZERO HTTP hits.
    let cached_statuses = manager.check_updates(false).await;
    let demo_cached = cached_statuses
        .iter()
        .find(|s| s.plugin_id == "demo-plugin")
        .expect("cached demo-plugin status");
    assert!(demo_cached.from_cache);
    assert!(demo_cached.has_update);
    assert_eq!(demo_cached.latest_version.as_deref(), Some("1.2.0"));
    assert_eq!(
        mock.demo_release_hits.load(Ordering::SeqCst),
        1,
        "debounced check_updates(false) must make ZERO additional HTTP hits"
    );

    // Third check with force=true bypasses SQLite cache.
    let forced_statuses = manager.check_updates(true).await;
    let demo_forced = forced_statuses
        .iter()
        .find(|s| s.plugin_id == "demo-plugin")
        .expect("forced demo-plugin status");
    assert!(!demo_forced.from_cache);
    assert!(demo_forced.has_update);
    assert_eq!(
        mock.demo_release_hits.load(Ordering::SeqCst),
        2,
        "check_updates(true) must bypass cache"
    );

    // Non-blocking background check returns immediately and streams LiveEvent asynchronously.
    let mut bg_rx = live.subscribe();
    let snapshot = manager.trigger_background_update_check(true);
    let snap_demo = snapshot
        .iter()
        .find(|s| s.plugin_id == "demo-plugin")
        .expect("demo-plugin in immediate snapshot");
    assert!(snap_demo.checking);

    let bg_event = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match bg_rx.recv().await {
                Ok(LiveEvent::PluginUpdateCheck {
                    plugin_id,
                    latest_version,
                    has_update,
                    error,
                }) if plugin_id == "demo-plugin" => {
                    return (latest_version, has_update, error);
                }
                Ok(_) => continue,
                Err(_) => panic!("broadcast channel closed unexpectedly"),
            }
        }
    })
    .await
    .expect("background update check should emit LiveEvent promptly");

    assert_eq!(bg_event.0.as_deref(), Some("1.2.0"));
    assert!(bg_event.1);
    assert!(bg_event.2.is_none());
    assert_eq!(mock.demo_release_hits.load(Ordering::SeqCst), 3);
}

// ---------------------------------------------------------------------------
// Test 4: Atomic Update from GitHub & Atomic Rollback with Live Hot-Reload
// ---------------------------------------------------------------------------
#[tokio::test]
async fn atomic_update_and_rollback_with_live_hot_reload() {
    let demo_repo = PluginRepository {
        repo_type: "github".to_string(),
        repo: "acme/demo-plugin".to_string(),
        subdir: None,
    };
    let demo_v10 = make_version_header_plugin("demo-plugin", "1.0.0", Some(demo_repo.clone()));
    let demo_v12 = make_version_header_plugin("demo-plugin", "1.2.0", Some(demo_repo));
    let zip_v10 = pack_plugin_to_zip(&demo_v10).expect("pack v1.0.0");
    let zip_v12 = pack_plugin_to_zip(&demo_v12).expect("pack v1.2.0");

    let mock = start_mock_github_server("v1.2.0", zip_v12, Vec::new(), Vec::new()).await;

    let tmp = TempDir::new().expect("tempdir");
    let (manager, _db, _live) = setup_manager(&tmp, mock_github_config(&mock.base_url)).await;

    // 1. Install v1.0.0 and verify live QuickJS execution.
    manager
        .install_from_zip(&zip_v10, false)
        .await
        .expect("install v1.0.0");
    assert_eq!(
        invoke_version_header(&manager, "demo-plugin").await.as_deref(),
        Some("1.0.0")
    );
    assert!(
        manager
            .list_plugin_backups("demo-plugin")
            .expect("list backups")
            .is_empty()
    );

    // 2. Upgrade 1.0.0 -> 1.2.0 via update_plugin_from_github.
    let upgraded = manager
        .update_plugin_from_github("demo-plugin")
        .await
        .expect("upgrade demo-plugin to 1.2.0");
    assert_eq!(upgraded.manifest.version, "1.2.0");
    assert_eq!(upgraded.source, PluginSource::GitHub);
    assert_eq!(
        manager
            .list_plugin_backups("demo-plugin")
            .expect("list backups after upgrade"),
        vec!["1.0.0".to_string()]
    );
    assert_eq!(
        invoke_version_header(&manager, "demo-plugin").await.as_deref(),
        Some("1.2.0"),
        "upgraded 1.2.0 must hot-reload immediately in QuickJS"
    );

    // 3. Reject path traversal in rollback target_version.
    assert!(
        manager
            .rollback_plugin("demo-plugin", Some("../1.0.0"))
            .await
            .is_err(),
        "rollback must reject path traversal in target_version"
    );

    // 4. Rollback to latest backup (1.0.0) and verify live hot-reload.
    let rolled_back = manager
        .rollback_plugin("demo-plugin", None)
        .await
        .expect("rollback demo-plugin to 1.0.0");
    assert_eq!(rolled_back.manifest.version, "1.0.0");
    assert_eq!(
        invoke_version_header(&manager, "demo-plugin").await.as_deref(),
        Some("1.0.0"),
        "rolled-back 1.0.0 must hot-reload immediately in QuickJS"
    );
}

// ---------------------------------------------------------------------------
// Test 5: Collision Protection (Built-in & Existing) and ZIP Entry Cap
// ---------------------------------------------------------------------------
#[tokio::test]
async fn install_from_zip_rejects_builtin_collision_and_zip_entry_bomb() {
    let tmp = TempDir::new().expect("tempdir");
    let (manager, _db, _live) = setup_manager(&tmp, GitHubConfig::default()).await;

    // 5a. Attempt to install a ZIP with id "auto-retry" with overwrite=false -> must fail.
    let spoofed_builtin = make_version_header_plugin("auto-retry", "9.9.9", None);
    let spoofed_zip = pack_plugin_to_zip(&spoofed_builtin).expect("pack spoofed auto-retry");
    let err = manager
        .install_from_zip(&spoofed_zip, false)
        .await
        .expect_err("install_from_zip(..., false) must reject built-in collision");
    let msg = format!("{err:#}");
    assert!(
        msg.contains("already installed") && msg.contains("auto-retry"),
        "expected collision error mentioning auto-retry, got: {msg}"
    );
    // Built-in auto-retry must remain untouched.
    assert_eq!(
        manager
            .get_plugin("auto-retry")
            .expect("built-in auto-retry still loaded")
            .source,
        PluginSource::BuiltIn
    );

    // 5b. With overwrite=true, overriding is explicitly permitted.
    let overridden = manager
        .install_from_zip(&spoofed_zip, true)
        .await
        .expect("install_from_zip(..., true) allows explicit overwrite");
    assert_eq!(overridden.manifest.version, "9.9.9");
    assert!(overridden.builtin_override);

    // 5c. ZIP with more than MAX_ZIP_ENTRIES entries is rejected before extraction.
    let mut cursor = Cursor::new(Vec::new());
    {
        let mut writer = ZipWriter::new(&mut cursor);
        let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
        for i in 0..=MAX_ZIP_ENTRIES {
            writer
                .start_file(format!("empty-{i}.txt"), opts)
                .expect("start entry");
        }
        writer.finish().expect("finish zip");
    }
    let bomb_err = inspect_zip_package(&cursor.into_inner(), "0.1.0")
        .expect_err("ZIP with > MAX_ZIP_ENTRIES must be rejected");
    assert!(
        format!("{bomb_err:#}").contains("too many entries"),
        "unexpected error: {bomb_err:#}"
    );
}

// ---------------------------------------------------------------------------
// Test 6: Strict URL-Safe GitHub Spec Parsing (Encoded Traversal & Query)
// ---------------------------------------------------------------------------
#[test]
fn github_source_spec_rejects_percent_encoded_traversal_and_query_injection() {
    let encoded_traversal = GitHubSourceSpec::parse("owner/repo/%2e%2e/evil")
        .expect_err("percent-encoded '..' in subdir must be rejected");
    assert!(
        format!("{encoded_traversal:#}").contains("disallowed"),
        "unexpected error: {encoded_traversal:#}"
    );

    let query_injection = GitHubSourceSpec::parse("owner/repo/sub?x=1")
        .expect_err("query string in subdir must be rejected");
    assert!(
        format!("{query_injection:#}").contains("disallowed"),
        "unexpected error: {query_injection:#}"
    );

    assert!(
        GitHubSourceSpec::parse("owner/repo/sub#anchor").is_err(),
        "fragment in subdir must be rejected"
    );
    assert!(
        GitHubSourceSpec::parse("https://github.com/owner/repo/tree/main/%2e%2e/evil").is_err(),
        "percent-encoded traversal in tree URL must be rejected"
    );
    assert!(
        GitHubSourceSpec::parse("https://github.com/owner/repo/tree/main/sub?x=1").is_err(),
        "query string in tree URL must be rejected"
    );
}

// ---------------------------------------------------------------------------
// Test 7: Preserve `.source.json` Repository Across Reload & Non-Main Branch Updates
// ---------------------------------------------------------------------------
#[tokio::test]
async fn github_plugin_without_manifest_repository_preserves_source_json_on_reload() {
    // Plugin manifest intentionally has `repository: None`.
    let plugin_v10 = make_version_header_plugin("no-repo-plug", "1.0.0", None);
    let manifest_v10 =
        serde_json::to_vec_pretty(&plugin_v10.manifest).expect("serialize v1.0.0 manifest");
    let code_v10 = plugin_v10.code.as_bytes().to_vec();

    let plugin_v13 = make_version_header_plugin("no-repo-plug", "1.3.0", None);
    let manifest_v13 =
        serde_json::to_vec_pretty(&plugin_v13.manifest).expect("serialize v1.3.0 manifest");

    let remote_manifest = Arc::new(RwLock::new(manifest_v10));
    let remote_code = Arc::new(RwLock::new(code_v10));

    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind mock listener");
    let addr = listener.local_addr().expect("local_addr");
    let base_url = format!("http://{addr}");

    let app = Router::new()
        .route(
            "/api/repos/acme/no-repo-plug/releases/latest",
            get(|| async { StatusCode::NOT_FOUND }),
        )
        // Non-main/master default branch to also verify resolve_candidate_refs in update checks!
        .route(
            "/api/repos/acme/no-repo-plug",
            get(|| async { Json(json!({ "default_branch": "develop" })) }),
        )
        .route(
            "/raw/acme/no-repo-plug/develop/manifest.json",
            get({
                let remote_manifest = remote_manifest.clone();
                move || async move {
                    let bytes = remote_manifest.read().unwrap().clone();
                    (StatusCode::OK, bytes)
                }
            }),
        )
        .route(
            "/raw/acme/no-repo-plug/develop/index.js",
            get({
                let remote_code = remote_code.clone();
                move || async move {
                    let bytes = remote_code.read().unwrap().clone();
                    (StatusCode::OK, bytes)
                }
            }),
        );

    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let tmp = TempDir::new().expect("tempdir");
    let (manager, _db, _live) = setup_manager(&tmp, mock_github_config(&base_url)).await;

    let installed = manager
        .install_from_github("acme/no-repo-plug", false)
        .await
        .expect("install plugin without manifest.repository");
    assert_eq!(installed.manifest.id, "no-repo-plug");
    assert_eq!(installed.source, PluginSource::GitHub);
    assert_eq!(
        installed
            .manifest
            .repository
            .as_ref()
            .map(|r| r.repo.as_str()),
        Some("acme/no-repo-plug"),
        "repository from .source.json must be populated on load"
    );

    // Reload all from disk and verify repository metadata survives restart/reload.
    manager.reload_all().expect("reload_all");
    let reloaded = manager
        .get_plugin("no-repo-plug")
        .expect("plugin present after reload_all");
    assert_eq!(
        reloaded
            .manifest
            .repository
            .as_ref()
            .map(|r| r.repo.as_str()),
        Some("acme/no-repo-plug"),
        "repository from .source.json must survive reload_all"
    );

    // Bump remote manifest on `develop` branch to 1.3.0 and confirm check_updates detects it.
    *remote_manifest.write().unwrap() = manifest_v13;
    let statuses = manager.check_updates(true).await;
    let status = statuses
        .iter()
        .find(|s| s.plugin_id == "no-repo-plug")
        .expect("no-repo-plug must be included in check_updates");
    assert_eq!(status.current_version, "1.0.0");
    assert_eq!(status.latest_version.as_deref(), Some("1.3.0"));
    assert!(status.has_update);
    assert!(status.error.is_none());
}

// ---------------------------------------------------------------------------
// Test 8: Rapid Repeated `trigger_background_update_check` Deduplicates In-Flight Checks
// ---------------------------------------------------------------------------
#[tokio::test]
async fn rapid_background_update_check_deduplicates_in_flight_requests() {
    let demo_repo = PluginRepository {
        repo_type: "github".to_string(),
        repo: "acme/slow-plugin".to_string(),
        subdir: None,
    };
    let slow_v10 = make_version_header_plugin("slow-plugin", "1.0.0", Some(demo_repo));
    let zip_v10 = pack_plugin_to_zip(&slow_v10).expect("pack slow-plugin");

    let hits = Arc::new(AtomicUsize::new(0));
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind slow mock listener");
    let addr = listener.local_addr().expect("local_addr");
    let base_url = format!("http://{addr}");

    let app = Router::new().route(
        "/api/repos/acme/slow-plugin/releases/latest",
        get({
            let hits = hits.clone();
            let base_url = base_url.clone();
            move || async move {
                hits.fetch_add(1, Ordering::SeqCst);
                tokio::time::sleep(Duration::from_millis(200)).await;
                Json(json!({
                    "tag_name": "v1.5.0",
                    "html_url": format!("{base_url}/releases/v1.5.0"),
                    "assets": []
                }))
            }
        }),
    );

    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let tmp = TempDir::new().expect("tempdir");
    let (manager, _db, live) = setup_manager(&tmp, mock_github_config(&base_url)).await;
    manager
        .install_from_zip(&zip_v10, false)
        .await
        .expect("install slow-plugin@1.0.0");

    let mut rx = live.subscribe();

    // Fire 5 rapid overlapping background update checks back-to-back.
    for _ in 0..5 {
        let snapshot = manager.trigger_background_update_check(true);
        let entry = snapshot
            .iter()
            .find(|s| s.plugin_id == "slow-plugin")
            .expect("slow-plugin in immediate snapshot");
        assert!(
            entry.checking,
            "every overlapping call must report checking=true"
        );
    }

    // Wait for the single in-flight check to complete and emit LiveEvent.
    let event = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match rx.recv().await {
                Ok(LiveEvent::PluginUpdateCheck {
                    plugin_id,
                    latest_version,
                    has_update,
                    error,
                }) if plugin_id == "slow-plugin" => {
                    return (latest_version, has_update, error);
                }
                Ok(_) => continue,
                Err(_) => panic!("broadcast channel closed unexpectedly"),
            }
        }
    })
    .await
    .expect("in-flight background check must complete promptly");

    assert_eq!(event.0.as_deref(), Some("1.5.0"));
    assert!(event.1);
    assert!(event.2.is_none());

    // Give any hypothetical duplicate task a moment to show up, then assert strictly 1 HTTP hit.
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(
        hits.load(Ordering::SeqCst),
        1,
        "overlapping trigger_background_update_check calls must deduplicate to 1 HTTP request"
    );

    // After completion, a subsequent force=true call must be able to run a fresh check (in-flight cleared).
    let _ = manager.trigger_background_update_check(true);
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let Ok(LiveEvent::PluginUpdateCheck { plugin_id, .. }) = rx.recv().await
                && plugin_id == "slow-plugin"
            {
                break;
            }
        }
    })
    .await
    .expect("subsequent forced check should run after prior check finished");
    assert_eq!(hits.load(Ordering::SeqCst), 2);
}
