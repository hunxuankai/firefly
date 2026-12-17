use std::fs;
use std::io::Cursor;
use std::path::Path;
use std::process::{Command, Output};
use std::sync::{Arc, RwLock};

use firefly_core::config::{AppConfig, ConfigStore};
use firefly_core::db::{AttemptLogRow, Database, PluginExecutionRow, RequestLogRow, now_utc_timestamp};
use firefly_core::live::LiveStateManager;
use firefly_core::proxy::SiteClientPool;
use firefly_core::{ServerBundle, start_servers};
use firefly_plugins::PluginManager;
use firefly_plugins::bridge::BridgeDeps;
use serde_json::Value;
use tempfile::TempDir;

const FIREFLY_BIN: &str = env!("CARGO_BIN_EXE_firefly");

async fn run_cli(args: &[String]) -> Output {
    let owned_args = args.to_vec();
    tokio::task::spawn_blocking(move || {
        Command::new(FIREFLY_BIN)
            .args(&owned_args)
            .output()
            .expect("failed to execute firefly binary")
    })
    .await
    .expect("CLI subprocess task panicked")
}

fn parse_stdout_json(output: &Output) -> Value {
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "expected success exit code, got {:?}\nstdout: {stdout}\nstderr: {stderr}",
        output.status.code()
    );
    serde_json::from_str(&stdout).unwrap_or_else(|err| {
        panic!("stdout was not valid JSON ({err}):\nstdout: {stdout}\nstderr: {stderr}")
    })
}

async fn start_test_daemon() -> (TempDir, Database, ServerBundle) {
    let tmp = TempDir::new().expect("create temp data dir");
    let data_dir = tmp.path().to_path_buf();

    let cfg = AppConfig {
        proxy_host: "127.0.0.1".to_string(),
        proxy_port: 0,
        control_port: 0,
        ..AppConfig::default()
    };

    let config_store = Arc::new(ConfigStore::new(data_dir.clone()));
    config_store.save(&cfg).expect("save initial config");
    let config = Arc::new(RwLock::new(cfg));
    let clients = Arc::new(SiteClientPool::new());
    let db = Database::open(&data_dir.join("data.db")).expect("open sqlite db");
    let live = LiveStateManager::new(Some(data_dir.join("live-status.json")));
    let deps = BridgeDeps::new(db.clone(), live.clone(), clients.clone(), None);

    let plugins_dir = data_dir.join("plugins");
    fs::create_dir_all(&plugins_dir).expect("create plugins dir");
    let manager = PluginManager::new(plugins_dir, config.clone(), deps)
        .await
        .expect("init PluginManager");

    let bundle = start_servers(
        config_store,
        config,
        clients,
        db.clone(),
        live,
        Arc::new(manager.clone()),
        Arc::new(manager),
    )
    .await
    .expect("start Firefly servers");

    (tmp, db, bundle)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cli_end_to_end_against_live_daemon() {
    let (data_tmp, db, bundle) = start_test_daemon().await;
    let data_dir_str = data_tmp.path().display().to_string();

    // 1. status --json
    let out = run_cli(&[
        "--data-dir".into(),
        data_dir_str.clone(),
        "--json".into(),
        "status".into(),
    ])
    .await;
    let status_json = parse_stdout_json(&out);
    assert_eq!(status_json["info"]["app"], "firefly");
    assert!(status_json["metrics"]["quickjs"]["poolSize"].as_u64().unwrap_or(0) >= 1);

    // 2. site add, site list, site activate, site show
    let out = run_cli(&[
        "--data-dir".into(),
        data_dir_str.clone(),
        "--json".into(),
        "site".into(),
        "add".into(),
        "--id".into(),
        "anyrouter".into(),
        "--name".into(),
        "AnyRouter Relay".into(),
        "--base-url".into(),
        "https://anyrouter.example.com".into(),
        "--protocols".into(),
        "anthropic,openai".into(),
        "--auth-mode".into(),
        "use_site_key".into(),
        "--api-key".into(),
        "sk-super-secret-value-9876".into(),
        "--plugins".into(),
        "auto-retry,anyrouter-websearch".into(),
    ])
    .await;
    let added_site = parse_stdout_json(&out);
    assert_eq!(added_site["id"], "anyrouter");
    assert_eq!(added_site["has_api_key"], true);
    assert!(
        !added_site.to_string().contains("sk-super-secret-value-9876"),
        "raw API key must never appear in CLI output"
    );

    let out = run_cli(&[
        "--data-dir".into(),
        data_dir_str.clone(),
        "--json".into(),
        "site".into(),
        "activate".into(),
        "anyrouter".into(),
    ])
    .await;
    let act_json = parse_stdout_json(&out);
    assert_eq!(act_json["activeSiteId"], "anyrouter");

    let out = run_cli(&[
        "--data-dir".into(),
        data_dir_str.clone(),
        "--json".into(),
        "site".into(),
        "list".into(),
    ])
    .await;
    let list_json = parse_stdout_json(&out);
    assert_eq!(list_json["activeSiteId"], "anyrouter");
    assert_eq!(list_json["sites"].as_array().unwrap().len(), 1);

    // 3. plugin list -> verifies all 3 built-in plugins with Chinese displayName
    let out = run_cli(&[
        "--data-dir".into(),
        data_dir_str.clone(),
        "--json".into(),
        "plugin".into(),
        "list".into(),
    ])
    .await;
    let plugins_json = parse_stdout_json(&out);
    let plugins = plugins_json["plugins"].as_array().expect("plugins array");
    let find_display = |id: &str| {
        plugins
            .iter()
            .find(|p| p["id"] == id)
            .and_then(|p| p["displayName"].as_str())
            .map(str::to_string)
    };
    assert_eq!(find_display("auto-retry").as_deref(), Some("智能自动重试"));
    assert_eq!(find_display("codex-compat").as_deref(), Some("Codex 协议兼容"));
    assert_eq!(
        find_display("anyrouter-websearch").as_deref(),
        Some("AnyRouter 搜索复活")
    );

    // 4. sdk types --json -> contains definePlugin and HostContext
    let out = run_cli(&[
        "--data-dir".into(),
        data_dir_str.clone(),
        "--json".into(),
        "sdk".into(),
        "types".into(),
    ])
    .await;
    let types_json = parse_stdout_json(&out);
    let types_str = types_json["types"].as_str().expect("types string");
    assert!(types_str.contains("definePlugin"));
    assert!(types_str.contains("HostContext"));

    // 5. plugin pack auto-retry --out <temp.zip>
    let out_tmp = TempDir::new().expect("temp dir for zip");
    let zip_path = out_tmp.path().join("auto-retry-export.zip");
    let out = run_cli(&[
        "--data-dir".into(),
        data_dir_str.clone(),
        "--json".into(),
        "plugin".into(),
        "pack".into(),
        "auto-retry".into(),
        "--out".into(),
        zip_path.display().to_string(),
    ])
    .await;
    let pack_json = parse_stdout_json(&out);
    assert_eq!(pack_json["pluginId"], "auto-retry");
    assert!(zip_path.is_file(), "packed zip must exist");
    let zip_bytes = fs::read(&zip_path).expect("read packed zip");
    assert!(!zip_bytes.is_empty(), "packed zip must be non-empty");
    let mut archive = zip::ZipArchive::new(Cursor::new(zip_bytes)).expect("valid zip archive");
    assert!(archive.by_name("manifest.json").is_ok());
    assert!(archive.by_name("index.js").is_ok());

    // 6. logs + trace
    let mut log_row = RequestLogRow::stub("req-cli-trace-1", "anyrouter", 200);
    log_row.attempts = 2;
    log_row.retries = 1;
    log_row.rate_limit_kind = Some("concurrency".to_string());
    db.insert_request_trace_batch(
        &log_row,
        &[AttemptLogRow {
            id: None,
            request_id: "req-cli-trace-1".to_string(),
            attempt: 1,
            started_at: now_utc_timestamp(),
            duration_ms: 120,
            connection_phase: Some("headers".to_string()),
            reused_socket: Some(false),
            upstream_response_received: true,
            upstream_status: Some(429),
            last_upstream_event: None,
            last_upstream_event_age_ms: None,
            retry_reason: Some("rate_limit_429".to_string()),
            retry_delay_ms: Some(3000),
            stop_reason: None,
            error_code: None,
        }],
        &[PluginExecutionRow {
            id: None,
            request_id: "req-cli-trace-1".to_string(),
            plugin_id: "auto-retry".to_string(),
            hook: "classifyAttempt".to_string(),
            duration_ms: 4,
            action: "retry".to_string(),
            error: None,
            created_at: now_utc_timestamp(),
        }],
    )
    .expect("seed trace");

    let out = run_cli(&[
        "--data-dir".into(),
        data_dir_str.clone(),
        "--json".into(),
        "logs".into(),
        "--retried-only".into(),
        "--limit".into(),
        "10".into(),
    ])
    .await;
    let logs_json = parse_stdout_json(&out);
    assert_eq!(logs_json["items"][0]["id"], "req-cli-trace-1");

    let out = run_cli(&[
        "--data-dir".into(),
        data_dir_str.clone(),
        "--json".into(),
        "trace".into(),
        "req-cli-trace-1".into(),
    ])
    .await;
    let trace_json = parse_stdout_json(&out);
    assert_eq!(trace_json["request"]["id"], "req-cli-trace-1");
    assert_eq!(trace_json["attempts"][0]["retry_reason"], "rate_limit_429");
    assert_eq!(trace_json["plugin_executions"][0]["plugin_id"], "auto-retry");

    // 7. debug test dry-run
    let req_file = out_tmp.path().join("req.json");
    fs::write(
        &req_file,
        r#"{"method":"POST","path":"/v1/messages","body":{"model":"claude-sonnet-4-20250514","messages":[{"role":"user","content":"hi"}]}}"#,
    )
    .expect("write req.json");
    let out = run_cli(&[
        "--data-dir".into(),
        data_dir_str.clone(),
        "--json".into(),
        "debug".into(),
        "test".into(),
        "--site".into(),
        "anyrouter".into(),
        "--request".into(),
        req_file.display().to_string(),
    ])
    .await;
    let debug_json = parse_stdout_json(&out);
    assert_eq!(debug_json["siteId"], "anyrouter");
    assert_eq!(debug_json["dryRun"], true);

    // 8. scaffold + online validate against running daemon
    let scaffold_tmp = TempDir::new().expect("temp dir for scaffold");
    let plugin_dir = scaffold_tmp.path().join("demo");
    let out = run_cli(&[
        "--json".into(),
        "plugin".into(),
        "scaffold".into(),
        plugin_dir.display().to_string(),
        "--id".into(),
        "demo-plug".into(),
        "--protocol".into(),
        "anthropic".into(),
        "--display-name".into(),
        "示例插件".into(),
        "--description".into(),
        "测试脚手架".into(),
    ])
    .await;
    let scaffold_json = parse_stdout_json(&out);
    assert_eq!(scaffold_json["id"], "demo-plug");
    assert!(plugin_dir.join("manifest.json").is_file());
    assert!(plugin_dir.join("src").join("index.ts").is_file());
    assert!(plugin_dir.join("dist").join("index.js").is_file());
    assert!(plugin_dir.join("index.js").is_file());
    assert!(plugin_dir.join("package.json").is_file());
    assert!(plugin_dir.join("tsconfig.json").is_file());
    assert!(plugin_dir.join("README.md").is_file());

    let out = run_cli(&[
        "--data-dir".into(),
        data_dir_str.clone(),
        "--json".into(),
        "plugin".into(),
        "validate".into(),
        plugin_dir.display().to_string(),
    ])
    .await;
    let validate_json = parse_stdout_json(&out);
    assert_eq!(validate_json["valid"], true, "validation errors: {validate_json}");

    bundle.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cli_offline_fallbacks_and_json_errors() {
    let empty_data = TempDir::new().expect("empty data dir");
    let empty_dir_str = empty_data.path().display().to_string();

    // 1. status without running daemon -> non-zero exit & structured JSON error on stderr
    let out = run_cli(&[
        "--data-dir".into(),
        empty_dir_str.clone(),
        "--json".into(),
        "status".into(),
    ])
    .await;
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    let err_json: Value = serde_json::from_str(stderr.trim())
        .unwrap_or_else(|e| panic!("stderr should be valid JSON ({e}): {stderr}"));
    let msg = err_json["error"]["message"].as_str().unwrap_or("");
    assert!(
        msg.contains("Firefly daemon is not running"),
        "unexpected error message: {msg}"
    );

    // 2. sdk commands fall back offline when daemon is stopped
    let out = run_cli(&[
        "--data-dir".into(),
        empty_dir_str.clone(),
        "--json".into(),
        "sdk".into(),
        "overview".into(),
    ])
    .await;
    let overview = parse_stdout_json(&out);
    assert_eq!(overview["app"], "firefly");

    let out = run_cli(&[
        "--data-dir".into(),
        empty_dir_str.clone(),
        "--json".into(),
        "sdk".into(),
        "types".into(),
    ])
    .await;
    let types = parse_stdout_json(&out);
    assert!(types["types"].as_str().unwrap().contains("definePlugin"));

    // 3. scaffold + offline plugin validate works without daemon
    let scaffold_tmp = TempDir::new().expect("temp dir for offline scaffold");
    let plugin_dir = scaffold_tmp.path().join("demo-plug");
    let out = run_cli(&[
        "--json".into(),
        "plugin".into(),
        "scaffold".into(),
        plugin_dir.display().to_string(),
        "--id".into(),
        "demo-plug".into(),
        "--protocol".into(),
        "anthropic".into(),
        "--display-name".into(),
        "示例插件".into(),
        "--description".into(),
        "测试脚手架".into(),
    ])
    .await;
    let _ = parse_stdout_json(&out);

    let out = run_cli(&[
        "--data-dir".into(),
        empty_dir_str,
        "--json".into(),
        "plugin".into(),
        "validate".into(),
        plugin_dir.display().to_string(),
    ])
    .await;
    let validate = parse_stdout_json(&out);
    assert_eq!(validate["valid"], true, "offline validation failed: {validate}");
}

#[tokio::test]
async fn cli_skill_install_creates_official_skill_md() {
    let dest_tmp = TempDir::new().expect("temp skills dest");
    let out = run_cli(&[
        "--json".into(),
        "skill".into(),
        "install".into(),
        "--dest".into(),
        dest_tmp.path().display().to_string(),
    ])
    .await;
    let json = parse_stdout_json(&out);
    assert_eq!(json["target"], "custom");

    let installed_path = dest_tmp.path().join("firefly").join("SKILL.md");
    assert!(
        Path::new(&installed_path).is_file(),
        "SKILL.md should exist at {}",
        installed_path.display()
    );
    let content = fs::read_to_string(&installed_path).expect("read SKILL.md");
    assert!(content.contains("name: firefly"));
    assert!(content.contains("firefly sdk overview --json"));
    assert!(content.contains("firefly plugin validate"));
}
