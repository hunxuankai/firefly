use chrono::{Duration, Utc};
use firefly_core::config::{
    AppConfig, AuthMode, ConfigStore, RuntimeInfo, SiteConfig, SitePluginBinding,
};
use firefly_core::db::{
    AttemptLogRow, Database, LogQueryFilter, PluginExecutionRow, RequestLogRow, UpdateCacheRow,
};
use serde_json::json;
use tempfile::TempDir;

#[test]
fn config_atomic_save_creates_backups_and_caps_at_five() {
    let dir = TempDir::new().unwrap();
    let store = ConfigStore::new(dir.path().to_path_buf());

    // First load on empty directory returns defaults.
    let initial = store.load_or_default().unwrap();
    assert_eq!(initial.proxy_host, "127.0.0.1");
    assert_eq!(initial.proxy_port, 17890);
    assert_eq!(initial.control_port, 17891);
    assert!(initial.lightweight_tray_mode);
    assert!(!initial.launch_at_login);
    assert_eq!(initial.log_retention_days, 7);
    assert_eq!(initial.log_max_rows, 20_000);
    assert_eq!(initial.max_request_body_bytes, 32 * 1024 * 1024);

    // Save 7 times -> 6 previous versions backed up, pruned to at most 5.
    let mut cfg = initial;
    cfg.sites.push(SiteConfig {
        id: "anyrouter".to_string(),
        name: "AnyRouter".to_string(),
        base_url: "https://anyrouter.top".to_string(),
        protocols: vec!["anthropic".to_string(), "openai".to_string()],
        auth_mode: AuthMode::UseSiteKey,
        api_key: Some("sk-secret-1234567890abcdef".to_string()),
        proxy_url: Some("http://127.0.0.1:7890".to_string()),
        plugins: vec![SitePluginBinding {
            plugin_id: "auto-retry".to_string(),
            enabled: true,
            config: json!({ "max_retries": 3 }),
        }],
    });
    cfg.active_site_id = Some("anyrouter".to_string());

    for i in 0..7 {
        cfg.proxy_port = 17890 + i;
        store.save(&cfg).unwrap();
    }

    let loaded = store.load_or_default().unwrap();
    assert_eq!(loaded.proxy_port, 17896);
    assert_eq!(loaded.active_site_id.as_deref(), Some("anyrouter"));
    assert_eq!(loaded.sites.len(), 1);
    assert_eq!(loaded.sites[0].auth_mode, AuthMode::UseSiteKey);
    assert_eq!(
        loaded.sites[0].api_key.as_deref(),
        Some("sk-secret-1234567890abcdef")
    );
    assert_eq!(loaded.sites[0].plugins.len(), 1);

    // Sanitized view must never expose raw api_key or github_token.
    let mut cfg_with_gh = loaded.clone();
    cfg_with_gh.github_token = Some("ghp_supersecret1234567890".to_string());
    let sanitized_app = cfg_with_gh.sanitized();
    let sanitized_app_str = sanitized_app.to_string();
    assert!(!sanitized_app_str.contains("sk-secret-1234567890abcdef"));
    assert!(!sanitized_app_str.contains("ghp_supersecret1234567890"));
    assert_eq!(sanitized_app["has_github_token"], json!(true));
    assert_eq!(
        AppConfig::default().proxy_port,
        17890,
        "AppConfig default proxy port"
    );

    let sanitized = loaded.sites[0].sanitized();
    let sanitized_str = sanitized.to_string();
    assert!(!sanitized_str.contains("sk-secret-1234567890abcdef"));
    assert_eq!(sanitized["has_api_key"], json!(true));
    assert!(sanitized["api_key_masked"].as_str().is_some());

    // Backup directory has exactly 5 backups (6 rotations capped at 5).
    let backups: Vec<_> = std::fs::read_dir(dir.path().join("backups"))
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    assert_eq!(backups.len(), 5);

    // No leftover temp file.
    assert!(!dir.path().join("config.json.tmp").exists());
}

#[test]
fn config_loads_minimal_legacy_json_with_defaults() {
    let dir = TempDir::new().unwrap();
    std::fs::write(dir.path().join("config.json"), r#"{"proxy_port": 18000}"#).unwrap();

    let store = ConfigStore::new(dir.path().to_path_buf());
    let loaded = store.load_or_default().unwrap();
    assert_eq!(loaded.proxy_port, 18000);
    assert_eq!(loaded.proxy_host, "127.0.0.1");
    assert_eq!(loaded.control_port, 17891);
    assert!(loaded.lightweight_tray_mode);
    assert_eq!(loaded.log_retention_days, 7);
    assert_eq!(loaded.log_max_rows, 20_000);
    assert_eq!(loaded.max_request_body_bytes, 32 * 1024 * 1024);
}

#[test]
fn runtime_info_generates_64_hex_token_and_round_trips() {
    let dir = TempDir::new().unwrap();
    let rt = RuntimeInfo::generate("127.0.0.1", 17890, 17891);

    assert_eq!(rt.token.len(), 64);
    assert!(
        rt.token
            .chars()
            .all(|c| matches!(c, '0'..='9' | 'a'..='f'))
    );
    assert_eq!(rt.proxy_host, "127.0.0.1");
    assert_eq!(rt.proxy_port, 17890);
    assert_eq!(rt.control_port, 17891);
    assert_eq!(rt.pid, std::process::id());
    assert!(chrono::DateTime::parse_from_rfc3339(&rt.started_at).is_ok());

    rt.write_to_dir(dir.path()).unwrap();
    let loaded = RuntimeInfo::read_from_dir(dir.path()).unwrap();
    assert_eq!(loaded.token, rt.token);
    assert_eq!(loaded.proxy_host, "127.0.0.1");
    assert_eq!(loaded.proxy_port, 17890);
    assert_eq!(loaded.control_port, 17891);
    assert_eq!(loaded.pid, rt.pid);

    RuntimeInfo::remove_from_dir(dir.path());
    assert!(RuntimeInfo::read_from_dir(dir.path()).is_err());
}

#[test]
fn sqlite_wal_logs_traces_filters_stats_prune_kv_and_update_cache() {
    let dir = TempDir::new().unwrap();
    let db = Database::open(&dir.path().join("data.db")).unwrap();

    // 1. Verify WAL journal mode.
    assert_eq!(db.journal_mode().unwrap().to_lowercase(), "wal");

    // 2. Insert requests, attempts, and plugin executions.
    let now = Utc::now();

    let mut r1 = RequestLogRow::stub("req-1", "anyrouter", 200);
    r1.protocol = "anthropic".to_string();
    r1.attempts = 2;
    r1.retries = 1;
    r1.session_id = Some("sess-a".to_string());
    r1.created_at = (now - Duration::seconds(30)).to_rfc3339();
    db.insert_request_log(&r1).unwrap();

    db.insert_attempt_log(&AttemptLogRow {
        id: None,
        request_id: "req-1".to_string(),
        attempt: 1,
        started_at: (now - Duration::seconds(30)).to_rfc3339(),
        duration_ms: 120,
        connection_phase: Some("response".to_string()),
        reused_socket: Some(false),
        upstream_response_received: true,
        upstream_status: Some(429),
        last_upstream_event: None,
        last_upstream_event_age_ms: None,
        retry_reason: Some("rate_limit".to_string()),
        retry_delay_ms: Some(500),
        stop_reason: None,
        error_code: Some("HTTP_429".to_string()),
    })
    .unwrap();

    db.insert_attempt_log(&AttemptLogRow {
        id: None,
        request_id: "req-1".to_string(),
        attempt: 2,
        started_at: (now - Duration::seconds(29)).to_rfc3339(),
        duration_ms: 340,
        connection_phase: Some("stream".to_string()),
        reused_socket: Some(true),
        upstream_response_received: true,
        upstream_status: Some(200),
        last_upstream_event: Some("message_stop".to_string()),
        last_upstream_event_age_ms: Some(5),
        retry_reason: None,
        retry_delay_ms: None,
        stop_reason: Some("completed".to_string()),
        error_code: None,
    })
    .unwrap();

    db.insert_plugin_execution(&PluginExecutionRow {
        id: None,
        request_id: "req-1".to_string(),
        plugin_id: "auto-retry".to_string(),
        hook: "onResponse".to_string(),
        duration_ms: 2,
        action: "retry".to_string(),
        error: None,
        created_at: (now - Duration::seconds(30)).to_rfc3339(),
    })
    .unwrap();

    let mut r2 = RequestLogRow::stub("req-2", "openai-direct", 502);
    r2.protocol = "openai".to_string();
    r2.attempts = 3;
    r2.retries = 2;
    r2.error_code = Some("UPSTREAM_502".to_string());
    r2.session_id = Some("sess-b".to_string());
    r2.created_at = (now - Duration::seconds(10)).to_rfc3339();
    db.insert_request_log(&r2).unwrap();

    // 3. Verify full request trace.
    let trace = db.get_request_trace("req-1").unwrap().unwrap();
    assert_eq!(trace.request.id, "req-1");
    assert_eq!(trace.attempts.len(), 2);
    assert_eq!(trace.attempts[0].attempt, 1);
    assert_eq!(trace.attempts[0].upstream_status, Some(429));
    assert_eq!(trace.attempts[1].attempt, 2);
    assert_eq!(trace.attempts[1].reused_socket, Some(true));
    assert_eq!(trace.plugin_executions.len(), 1);
    assert_eq!(trace.plugin_executions[0].plugin_id, "auto-retry");
    assert!(db.get_request_trace("missing").unwrap().is_none());

    // 4. Verify filtered query_logs (newest first).
    let all = db.query_logs(&LogQueryFilter::default()).unwrap();
    assert_eq!(all.len(), 2);
    assert_eq!(all[0].id, "req-2");
    assert_eq!(all[1].id, "req-1");

    let by_site = db
        .query_logs(&LogQueryFilter {
            site_id: Some("anyrouter".to_string()),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(by_site.len(), 1);
    assert_eq!(by_site[0].id, "req-1");

    let by_plugin = db
        .query_logs(&LogQueryFilter {
            plugin_id: Some("auto-retry".to_string()),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(by_plugin.len(), 1);
    assert_eq!(by_plugin[0].id, "req-1");

    let by_status = db
        .query_logs(&LogQueryFilter {
            status: Some(502),
            retried_only: true,
            ..Default::default()
        })
        .unwrap();
    assert_eq!(by_status.len(), 1);
    assert_eq!(by_status[0].id, "req-2");

    let by_session_and_protocol = db
        .query_logs(&LogQueryFilter {
            protocol: Some("anthropic".to_string()),
            session_id: Some("sess-a".to_string()),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(by_session_and_protocol.len(), 1);
    assert_eq!(by_session_and_protocol[0].id, "req-1");

    let paged = db
        .query_logs(&LogQueryFilter {
            limit: Some(1),
            offset: Some(1),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(paged.len(), 1);
    assert_eq!(paged[0].id, "req-1");

    // 5. Verify stats_today.
    let stats = db.stats_today().unwrap();
    assert_eq!(stats.total_requests, 2);
    assert_eq!(stats.success_count, 1);
    assert_eq!(stats.error_count, 1);
    assert_eq!(stats.retried_requests, 2);
    assert_eq!(stats.recovered_requests, 1);
    assert_eq!(stats.total_retries, 3);

    // 6. Verify pruning by retention_days and max_rows + cascade delete.
    let mut old_row = RequestLogRow::stub("req-old", "anyrouter", 200);
    old_row.created_at = (now - Duration::days(10)).to_rfc3339();
    db.insert_request_log(&old_row).unwrap();

    for i in 0..8 {
        let mut r = RequestLogRow::stub(format!("req-extra-{i}"), "anyrouter", 200);
        r.created_at = (now + Duration::seconds(i as i64 + 1)).to_rfc3339();
        db.insert_request_log(&r).unwrap();
    }

    // Total = 11 rows (1 old + 2 initial + 8 extra). Pruning with 7 days & max 5 rows removes 6.
    let deleted = db.prune_logs(7, 5).unwrap();
    assert_eq!(deleted, 6);
    let remaining = db.query_logs(&LogQueryFilter::default()).unwrap();
    assert_eq!(remaining.len(), 5);
    // req-1 was pruned, so its trace and cascaded attempt_logs / plugin_executions must be gone.
    assert!(db.get_request_trace("req-1").unwrap().is_none());
    let raw_conn = rusqlite::Connection::open(dir.path().join("data.db")).unwrap();
    let attempt_count: i64 = raw_conn
        .query_row("SELECT COUNT(*) FROM attempt_logs", [], |r| r.get(0))
        .unwrap();
    let plugin_exec_count: i64 = raw_conn
        .query_row("SELECT COUNT(*) FROM plugin_executions", [], |r| r.get(0))
        .unwrap();
    assert_eq!(attempt_count, 0);
    assert_eq!(plugin_exec_count, 0);
    drop(raw_conn);

    // 7. Verify clear_logs.
    let cleared = db.clear_logs().unwrap();
    assert_eq!(cleared, 5);
    assert!(db.query_logs(&LogQueryFilter::default()).unwrap().is_empty());

    // 8. Verify KV set / get / overwrite / delete.
    assert_eq!(db.kv_get("auto-retry", "k1").unwrap(), None);
    db.kv_set("auto-retry", "k1", r#"{"count":1}"#).unwrap();
    assert_eq!(
        db.kv_get("auto-retry", "k1").unwrap().as_deref(),
        Some(r#"{"count":1}"#)
    );
    db.kv_set("auto-retry", "k1", r#"{"count":2}"#).unwrap();
    assert_eq!(
        db.kv_get("auto-retry", "k1").unwrap().as_deref(),
        Some(r#"{"count":2}"#)
    );
    assert!(db.kv_delete("auto-retry", "k1").unwrap());
    assert!(!db.kv_delete("auto-retry", "k1").unwrap());
    assert_eq!(db.kv_get("auto-retry", "k1").unwrap(), None);

    // 9. Verify update_cache set / get / list.
    assert!(db.get_update_cache("auto-retry").unwrap().is_none());
    let cache_row = UpdateCacheRow {
        plugin_id: "auto-retry".to_string(),
        latest_version: Some("1.2.0".to_string()),
        download_url: Some("https://github.com/example/plugin.zip".to_string()),
        checked_at: now.to_rfc3339(),
        error: None,
    };
    db.set_update_cache(&cache_row).unwrap();
    let fetched = db.get_update_cache("auto-retry").unwrap().unwrap();
    assert_eq!(fetched, cache_row);
    let listed = db.list_update_cache().unwrap();
    assert_eq!(listed, vec![cache_row]);
}
