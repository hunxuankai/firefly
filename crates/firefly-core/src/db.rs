//! SQLite WAL persistence layer for request logs, attempt traces, plugin
//! executions, plugin KV state, and plugin update cache.

use std::collections::HashSet;
use std::fs;
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard};

use anyhow::{Context, Result, anyhow};
use chrono::{DateTime, Duration, SecondsFormat, Utc};
use rusqlite::types::Value as SqlValue;
use rusqlite::{Connection, OptionalExtension, Row, params, params_from_iter};
use serde::{Deserialize, Serialize};

const SCHEMA_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS request_logs (
    id TEXT PRIMARY KEY,
    created_at TEXT NOT NULL,
    site_id TEXT NOT NULL,
    protocol TEXT NOT NULL,
    method TEXT NOT NULL,
    path TEXT NOT NULL,
    status INTEGER,
    response_status TEXT,
    duration_ms INTEGER NOT NULL,
    attempts INTEGER NOT NULL DEFAULT 1,
    retries INTEGER NOT NULL DEFAULT 0,
    rate_limit_kind TEXT,
    session_id TEXT,
    session_title TEXT,
    error_code TEXT,
    error_type TEXT,
    diagnostics_json TEXT,
    replay_payload_json TEXT,
    terminal_key TEXT,
    client_title TEXT,
    client_title_is_explicit INTEGER NOT NULL DEFAULT 0,
    client_app TEXT,
    client_cwd TEXT,
    client_pid INTEGER
);

CREATE TABLE IF NOT EXISTS attempt_logs (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    request_id TEXT NOT NULL,
    attempt INTEGER NOT NULL,
    started_at TEXT NOT NULL,
    duration_ms INTEGER NOT NULL,
    connection_phase TEXT,
    reused_socket INTEGER,
    upstream_response_received INTEGER NOT NULL DEFAULT 0,
    upstream_status INTEGER,
    last_upstream_event TEXT,
    last_upstream_event_age_ms INTEGER,
    retry_reason TEXT,
    retry_delay_ms INTEGER,
    stop_reason TEXT,
    error_code TEXT,
    FOREIGN KEY(request_id) REFERENCES request_logs(id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS plugin_executions (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    request_id TEXT NOT NULL,
    plugin_id TEXT NOT NULL,
    hook TEXT NOT NULL,
    duration_ms INTEGER NOT NULL,
    action TEXT NOT NULL,
    error TEXT,
    created_at TEXT NOT NULL,
    FOREIGN KEY(request_id) REFERENCES request_logs(id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS plugin_kv (
    plugin_id TEXT NOT NULL,
    key TEXT NOT NULL,
    value TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    PRIMARY KEY(plugin_id, key)
);

CREATE TABLE IF NOT EXISTS update_cache (
    plugin_id TEXT PRIMARY KEY,
    latest_version TEXT,
    download_url TEXT,
    checked_at TEXT NOT NULL,
    error TEXT
);

CREATE INDEX IF NOT EXISTS idx_request_logs_created_at
    ON request_logs(created_at DESC);
CREATE INDEX IF NOT EXISTS idx_request_logs_site_created
    ON request_logs(site_id, created_at DESC);
CREATE INDEX IF NOT EXISTS idx_request_logs_session
    ON request_logs(session_id);
CREATE INDEX IF NOT EXISTS idx_attempt_logs_request_id
    ON attempt_logs(request_id, attempt);
CREATE INDEX IF NOT EXISTS idx_plugin_executions_request_id
    ON plugin_executions(request_id);
CREATE INDEX IF NOT EXISTS idx_plugin_executions_plugin_id
    ON plugin_executions(plugin_id);
"#;

/// Returns the current UTC timestamp formatted as fixed-width RFC 3339 with millisecond precision
/// (`YYYY-MM-DDTHH:MM:SS.sssZ`), matching JavaScript `Date.prototype.toISOString()`.
pub fn now_utc_timestamp() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true)
}

/// Normalizes an RFC 3339 timestamp string to fixed-width UTC millisecond precision
/// (`YYYY-MM-DDTHH:MM:SS.sssZ`) so SQLite lexicographic ordering and comparisons are exact.
///
/// If `ts` cannot be parsed as RFC 3339, returns `ts` unchanged.
pub fn normalize_utc_timestamp(ts: &str) -> String {
    match DateTime::parse_from_rfc3339(ts) {
        Ok(dt) => dt
            .with_timezone(&Utc)
            .to_rfc3339_opts(SecondsFormat::Millis, true),
        Err(_) => ts.to_string(),
    }
}

/// Thread-safe handle to the local SQLite WAL database.
#[derive(Clone, Debug)]
pub struct Database {
    conn: Arc<Mutex<Connection>>,
}

/// Top-level request log entry stored in `request_logs`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RequestLogRow {
    pub id: String,
    pub created_at: String,
    pub site_id: String,
    pub protocol: String,
    pub method: String,
    pub path: String,
    pub status: Option<u16>,
    pub response_status: Option<String>,
    pub duration_ms: i64,
    pub attempts: u32,
    pub retries: u32,
    pub rate_limit_kind: Option<String>,
    pub session_id: Option<String>,
    pub session_title: Option<String>,
    pub error_code: Option<String>,
    pub error_type: Option<String>,
    pub diagnostics_json: Option<String>,
    pub replay_payload_json: Option<String>,
    #[serde(default)]
    pub terminal_key: Option<String>,
    #[serde(default)]
    pub client_title: Option<String>,
    #[serde(default)]
    pub client_title_is_explicit: bool,
    #[serde(default)]
    pub client_app: Option<String>,
    #[serde(default)]
    pub client_cwd: Option<String>,
    #[serde(default)]
    pub client_pid: Option<u32>,
}

impl RequestLogRow {
    /// Creates a minimal [`RequestLogRow`] populated with sensible defaults for tests and quick inserts.
    pub fn stub(id: impl Into<String>, site_id: impl Into<String>, status: u16) -> Self {
        Self {
            id: id.into(),
            created_at: now_utc_timestamp(),
            site_id: site_id.into(),
            protocol: "anthropic".to_string(),
            method: "POST".to_string(),
            path: "/v1/messages".to_string(),
            status: Some(status),
            response_status: None,
            duration_ms: 100,
            attempts: 1,
            retries: 0,
            rate_limit_kind: None,
            session_id: None,
            session_title: None,
            error_code: None,
            error_type: None,
            diagnostics_json: None,
            replay_payload_json: None,
            terminal_key: None,
            client_title: None,
            client_title_is_explicit: false,
            client_app: None,
            client_cwd: None,
            client_pid: None,
        }
    }
}

/// Individual upstream attempt entry stored in `attempt_logs`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttemptLogRow {
    pub id: Option<i64>,
    pub request_id: String,
    pub attempt: u32,
    pub started_at: String,
    pub duration_ms: i64,
    pub connection_phase: Option<String>,
    pub reused_socket: Option<bool>,
    pub upstream_response_received: bool,
    pub upstream_status: Option<u16>,
    pub last_upstream_event: Option<String>,
    pub last_upstream_event_age_ms: Option<i64>,
    pub retry_reason: Option<String>,
    pub retry_delay_ms: Option<i64>,
    pub stop_reason: Option<String>,
    pub error_code: Option<String>,
}

/// Plugin hook execution entry stored in `plugin_executions`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginExecutionRow {
    pub id: Option<i64>,
    pub request_id: String,
    pub plugin_id: String,
    pub hook: String,
    pub duration_ms: i64,
    pub action: String,
    pub error: Option<String>,
    pub created_at: String,
}

/// Full request trace combining the request log, ordered attempt logs, and plugin executions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RequestTrace {
    pub request: RequestLogRow,
    pub attempts: Vec<AttemptLogRow>,
    pub plugin_executions: Vec<PluginExecutionRow>,
}

/// Sort ordering for [`Database::query_logs`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LogSortOrder {
    #[default]
    CreatedDesc,
    DurationDesc,
}

/// Query filter for [`Database::query_logs`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LogQueryFilter {
    pub site_id: Option<String>,
    pub protocol: Option<String>,
    pub status: Option<u16>,
    #[serde(default)]
    pub retried_only: bool,
    pub plugin_id: Option<String>,
    pub session_id: Option<String>,
    pub terminal_key: Option<String>,
    pub client_query: Option<String>,
    pub since: Option<String>,
    pub until: Option<String>,
    #[serde(default)]
    pub sort: LogSortOrder,
    pub limit: Option<usize>,
    pub offset: Option<usize>,
}

/// Aggregated request statistics for the current UTC day.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DailyStats {
    pub total_requests: u64,
    pub success_count: u64,
    pub error_count: u64,
    pub retried_requests: u64,
    pub recovered_requests: u64,
    pub total_retries: u64,
}

/// Cached GitHub release check status for an installed plugin.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateCacheRow {
    pub plugin_id: String,
    pub latest_version: Option<String>,
    pub download_url: Option<String>,
    pub checked_at: String,
    pub error: Option<String>,
}

impl Database {
    /// Opens (or creates) the SQLite database at `path`, enables WAL mode and
    /// foreign keys, and runs idempotent schema migrations.
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent).with_context(|| {
                format!("failed to create database directory {}", parent.display())
            })?;
        }

        let conn = Connection::open(path)
            .with_context(|| format!("failed to open SQLite database {}", path.display()))?;

        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA synchronous = NORMAL;
             PRAGMA foreign_keys = ON;
             PRAGMA busy_timeout = 5000;",
        )
        .context("failed to configure SQLite WAL pragmas")?;

        conn.execute_batch(SCHEMA_SQL)
            .context("failed to run SQLite schema migration")?;

        migrate_request_logs_columns(&conn)?;

        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
        })
    }

    fn lock_conn(&self) -> Result<MutexGuard<'_, Connection>> {
        self.conn
            .lock()
            .map_err(|_| anyhow!("database connection mutex poisoned"))
    }

    /// Returns the active SQLite `journal_mode` pragma value (e.g. `"wal"`).
    pub fn journal_mode(&self) -> Result<String> {
        let conn = self.lock_conn()?;
        let mode: String = conn
            .query_row("PRAGMA journal_mode;", [], |row| row.get(0))
            .context("failed to query PRAGMA journal_mode")?;
        Ok(mode)
    }

    /// Inserts a row into `request_logs`.
    pub fn insert_request_log(&self, row: &RequestLogRow) -> Result<()> {
        let conn = self.lock_conn()?;
        let created_at = normalize_utc_timestamp(&row.created_at);
        conn.execute(
            "INSERT INTO request_logs (
                id, created_at, site_id, protocol, method, path,
                status, response_status, duration_ms, attempts, retries,
                rate_limit_kind, session_id, session_title,
                error_code, error_type, diagnostics_json, replay_payload_json,
                terminal_key, client_title, client_title_is_explicit,
                client_app, client_cwd, client_pid
            ) VALUES (
                ?1, ?2, ?3, ?4, ?5, ?6,
                ?7, ?8, ?9, ?10, ?11,
                ?12, ?13, ?14,
                ?15, ?16, ?17, ?18,
                ?19, ?20, ?21,
                ?22, ?23, ?24
            )",
            params![
                row.id,
                created_at,
                row.site_id,
                row.protocol,
                row.method,
                row.path,
                row.status.map(i64::from),
                row.response_status,
                row.duration_ms,
                i64::from(row.attempts),
                i64::from(row.retries),
                row.rate_limit_kind,
                row.session_id,
                row.session_title,
                row.error_code,
                row.error_type,
                row.diagnostics_json,
                row.replay_payload_json,
                row.terminal_key,
                row.client_title,
                i64::from(row.client_title_is_explicit),
                row.client_app,
                row.client_cwd,
                row.client_pid.map(i64::from),
            ],
        )
        .with_context(|| format!("failed to insert request_log {}", row.id))?;
        Ok(())
    }

    /// Inserts a row into `attempt_logs` and returns the generated row ID.
    pub fn insert_attempt_log(&self, row: &AttemptLogRow) -> Result<i64> {
        let conn = self.lock_conn()?;
        let started_at = normalize_utc_timestamp(&row.started_at);
        conn.execute(
            "INSERT INTO attempt_logs (
                request_id, attempt, started_at, duration_ms,
                connection_phase, reused_socket, upstream_response_received,
                upstream_status, last_upstream_event, last_upstream_event_age_ms,
                retry_reason, retry_delay_ms, stop_reason, error_code
            ) VALUES (
                ?1, ?2, ?3, ?4,
                ?5, ?6, ?7,
                ?8, ?9, ?10,
                ?11, ?12, ?13, ?14
            )",
            params![
                row.request_id,
                i64::from(row.attempt),
                started_at,
                row.duration_ms,
                row.connection_phase,
                row.reused_socket.map(i64::from),
                i64::from(row.upstream_response_received),
                row.upstream_status.map(i64::from),
                row.last_upstream_event,
                row.last_upstream_event_age_ms,
                row.retry_reason,
                row.retry_delay_ms,
                row.stop_reason,
                row.error_code,
            ],
        )
        .with_context(|| {
            format!(
                "failed to insert attempt_log for request {} attempt {}",
                row.request_id, row.attempt
            )
        })?;
        Ok(conn.last_insert_rowid())
    }

    /// Inserts a row into `plugin_executions` and returns the generated row ID.
    pub fn insert_plugin_execution(&self, row: &PluginExecutionRow) -> Result<i64> {
        let conn = self.lock_conn()?;
        let created_at = normalize_utc_timestamp(&row.created_at);
        conn.execute(
            "INSERT INTO plugin_executions (
                request_id, plugin_id, hook, duration_ms, action, error, created_at
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                row.request_id,
                row.plugin_id,
                row.hook,
                row.duration_ms,
                row.action,
                row.error,
                created_at,
            ],
        )
        .with_context(|| {
            format!(
                "failed to insert plugin_execution for request {} plugin {}",
                row.request_id, row.plugin_id
            )
        })?;
        Ok(conn.last_insert_rowid())
    }

    /// Atomically inserts a request log together with its attempt logs and plugin executions
    /// inside a single SQLite transaction.
    pub fn insert_request_trace_batch(
        &self,
        req: &RequestLogRow,
        attempts: &[AttemptLogRow],
        execs: &[PluginExecutionRow],
    ) -> Result<()> {
        let mut conn = self.lock_conn()?;
        let tx = conn
            .transaction()
            .with_context(|| format!("failed to begin trace transaction for request {}", req.id))?;

        let req_created_at = normalize_utc_timestamp(&req.created_at);
        tx.execute(
            "INSERT INTO request_logs (
                id, created_at, site_id, protocol, method, path,
                status, response_status, duration_ms, attempts, retries,
                rate_limit_kind, session_id, session_title,
                error_code, error_type, diagnostics_json, replay_payload_json,
                terminal_key, client_title, client_title_is_explicit,
                client_app, client_cwd, client_pid
            ) VALUES (
                ?1, ?2, ?3, ?4, ?5, ?6,
                ?7, ?8, ?9, ?10, ?11,
                ?12, ?13, ?14,
                ?15, ?16, ?17, ?18,
                ?19, ?20, ?21,
                ?22, ?23, ?24
            )",
            params![
                req.id,
                req_created_at,
                req.site_id,
                req.protocol,
                req.method,
                req.path,
                req.status.map(i64::from),
                req.response_status,
                req.duration_ms,
                i64::from(req.attempts),
                i64::from(req.retries),
                req.rate_limit_kind,
                req.session_id,
                req.session_title,
                req.error_code,
                req.error_type,
                req.diagnostics_json,
                req.replay_payload_json,
                req.terminal_key,
                req.client_title,
                i64::from(req.client_title_is_explicit),
                req.client_app,
                req.client_cwd,
                req.client_pid.map(i64::from),
            ],
        )
        .with_context(|| format!("failed to insert request_log {}", req.id))?;

        if !attempts.is_empty() {
            let mut stmt = tx
                .prepare_cached(
                    "INSERT INTO attempt_logs (
                        request_id, attempt, started_at, duration_ms,
                        connection_phase, reused_socket, upstream_response_received,
                        upstream_status, last_upstream_event, last_upstream_event_age_ms,
                        retry_reason, retry_delay_ms, stop_reason, error_code
                    ) VALUES (
                        ?1, ?2, ?3, ?4,
                        ?5, ?6, ?7,
                        ?8, ?9, ?10,
                        ?11, ?12, ?13, ?14
                    )",
                )
                .context("failed to prepare attempt_logs batch insert")?;

            for row in attempts {
                let started_at = normalize_utc_timestamp(&row.started_at);
                stmt.execute(params![
                    row.request_id,
                    i64::from(row.attempt),
                    started_at,
                    row.duration_ms,
                    row.connection_phase,
                    row.reused_socket.map(i64::from),
                    i64::from(row.upstream_response_received),
                    row.upstream_status.map(i64::from),
                    row.last_upstream_event,
                    row.last_upstream_event_age_ms,
                    row.retry_reason,
                    row.retry_delay_ms,
                    row.stop_reason,
                    row.error_code,
                ])
                .with_context(|| {
                    format!(
                        "failed to insert attempt_log for request {} attempt {}",
                        row.request_id, row.attempt
                    )
                })?;
            }
        }

        if !execs.is_empty() {
            let mut stmt = tx
                .prepare_cached(
                    "INSERT INTO plugin_executions (
                        request_id, plugin_id, hook, duration_ms, action, error, created_at
                    ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                )
                .context("failed to prepare plugin_executions batch insert")?;

            for row in execs {
                let created_at = normalize_utc_timestamp(&row.created_at);
                stmt.execute(params![
                    row.request_id,
                    row.plugin_id,
                    row.hook,
                    row.duration_ms,
                    row.action,
                    row.error,
                    created_at,
                ])
                .with_context(|| {
                    format!(
                        "failed to insert plugin_execution for request {} plugin {}",
                        row.request_id, row.plugin_id
                    )
                })?;
            }
        }

        tx.commit()
            .with_context(|| format!("failed to commit trace transaction for request {}", req.id))?;
        Ok(())
    }

    /// Queries `request_logs` matching `filter`, ordered according to `filter.sort`.
    pub fn query_logs(&self, filter: &LogQueryFilter) -> Result<Vec<RequestLogRow>> {
        let conn = self.lock_conn()?;
        let mut sql = String::from(
            "SELECT
                r.id, r.created_at, r.site_id, r.protocol, r.method, r.path,
                r.status, r.response_status, r.duration_ms, r.attempts, r.retries,
                r.rate_limit_kind, r.session_id, r.session_title,
                r.error_code, r.error_type, r.diagnostics_json, r.replay_payload_json,
                r.terminal_key, r.client_title, r.client_title_is_explicit,
                r.client_app, r.client_cwd, r.client_pid
            FROM request_logs r",
        );

        let mut conditions: Vec<&str> = Vec::new();
        let mut bind_values: Vec<SqlValue> = Vec::new();

        if let Some(site_id) = &filter.site_id {
            conditions.push("r.site_id = ?");
            bind_values.push(SqlValue::Text(site_id.clone()));
        }
        if let Some(protocol) = &filter.protocol {
            conditions.push("r.protocol = ?");
            bind_values.push(SqlValue::Text(protocol.clone()));
        }
        if let Some(status) = filter.status {
            conditions.push("r.status = ?");
            bind_values.push(SqlValue::Integer(i64::from(status)));
        }
        if filter.retried_only {
            conditions.push("r.retries > 0");
        }
        if let Some(plugin_id) = &filter.plugin_id {
            conditions.push(
                "EXISTS (SELECT 1 FROM plugin_executions pe WHERE pe.request_id = r.id AND pe.plugin_id = ?)",
            );
            bind_values.push(SqlValue::Text(plugin_id.clone()));
        }
        if let Some(session_id) = &filter.session_id {
            conditions.push("r.session_id = ?");
            bind_values.push(SqlValue::Text(session_id.clone()));
        }
        if let Some(terminal_key) = &filter.terminal_key {
            conditions.push("r.terminal_key = ?");
            bind_values.push(SqlValue::Text(terminal_key.clone()));
        }
        if let Some(client_query) = &filter.client_query {
            let pattern = format!("%{}%", escape_like_pattern(client_query));
            conditions.push(
                "(LOWER(COALESCE(r.client_title, '')) LIKE LOWER(?) ESCAPE '\\' OR LOWER(COALESCE(r.client_app, '')) LIKE LOWER(?) ESCAPE '\\' OR LOWER(COALESCE(r.client_cwd, '')) LIKE LOWER(?) ESCAPE '\\')",
            );
            bind_values.push(SqlValue::Text(pattern.clone()));
            bind_values.push(SqlValue::Text(pattern.clone()));
            bind_values.push(SqlValue::Text(pattern));
        }
        if let Some(since) = &filter.since {
            conditions.push("r.created_at >= ?");
            bind_values.push(SqlValue::Text(normalize_utc_timestamp(since)));
        }
        if let Some(until) = &filter.until {
            conditions.push("r.created_at <= ?");
            bind_values.push(SqlValue::Text(normalize_utc_timestamp(until)));
        }

        if !conditions.is_empty() {
            sql.push_str(" WHERE ");
            sql.push_str(&conditions.join(" AND "));
        }

        match filter.sort {
            LogSortOrder::CreatedDesc => {
                sql.push_str(" ORDER BY r.created_at DESC, r.rowid DESC");
            }
            LogSortOrder::DurationDesc => {
                sql.push_str(" ORDER BY r.duration_ms DESC, r.created_at DESC, r.rowid DESC");
            }
        }

        match (filter.limit, filter.offset) {
            (Some(limit), Some(offset)) => {
                sql.push_str(" LIMIT ? OFFSET ?");
                bind_values.push(SqlValue::Integer(i64::try_from(limit).unwrap_or(i64::MAX)));
                bind_values.push(SqlValue::Integer(i64::try_from(offset).unwrap_or(i64::MAX)));
            }
            (Some(limit), None) => {
                sql.push_str(" LIMIT ?");
                bind_values.push(SqlValue::Integer(i64::try_from(limit).unwrap_or(i64::MAX)));
            }
            (None, Some(offset)) => {
                sql.push_str(" LIMIT -1 OFFSET ?");
                bind_values.push(SqlValue::Integer(i64::try_from(offset).unwrap_or(i64::MAX)));
            }
            (None, None) => {}
        }

        let mut stmt = conn.prepare(&sql).context("failed to prepare query_logs")?;
        let rows = stmt
            .query_map(params_from_iter(bind_values), map_request_log_row)
            .context("failed to execute query_logs")?;

        let mut results = Vec::new();
        for row in rows {
            results.push(row?);
        }
        Ok(results)
    }

    /// Loads completed request logs with a non-null `terminal_key` since `since_utc`
    /// (ordered oldest-first).
    pub fn query_terminal_logs_since(&self, since_utc: &str) -> Result<Vec<RequestLogRow>> {
        let conn = self.lock_conn()?;
        let normalized = normalize_utc_timestamp(since_utc);
        let mut stmt = conn
            .prepare(
                "SELECT
                    id, created_at, site_id, protocol, method, path,
                    status, response_status, duration_ms, attempts, retries,
                    rate_limit_kind, session_id, session_title,
                    error_code, error_type, diagnostics_json, replay_payload_json,
                    terminal_key, client_title, client_title_is_explicit,
                    client_app, client_cwd, client_pid
                FROM request_logs
                WHERE terminal_key IS NOT NULL AND created_at >= ?1
                ORDER BY created_at ASC, rowid ASC",
            )
            .context("failed to prepare query_terminal_logs_since")?;
        let rows = stmt
            .query_map(params![normalized], map_request_log_row)
            .context("failed to execute query_terminal_logs_since")?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    /// Loads up to `limit` most recent logs for a specific `terminal_key` (returned oldest-first)
    /// to seed the live task cursor after a daemon restart.
    pub fn query_recent_logs_for_terminal(
        &self,
        terminal_key: &str,
        limit: usize,
    ) -> Result<Vec<RequestLogRow>> {
        let conn = self.lock_conn()?;
        let mut stmt = conn
            .prepare(
                "SELECT
                    id, created_at, site_id, protocol, method, path,
                    status, response_status, duration_ms, attempts, retries,
                    rate_limit_kind, session_id, session_title,
                    error_code, error_type, diagnostics_json, replay_payload_json,
                    terminal_key, client_title, client_title_is_explicit,
                    client_app, client_cwd, client_pid
                FROM request_logs
                WHERE terminal_key = ?1
                ORDER BY created_at DESC, rowid DESC
                LIMIT ?2",
            )
            .context("failed to prepare query_recent_logs_for_terminal")?;
        let rows = stmt
            .query_map(
                params![terminal_key, i64::try_from(limit).unwrap_or(i64::MAX)],
                map_request_log_row,
            )
            .context("failed to execute query_recent_logs_for_terminal")?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        out.reverse();
        Ok(out)
    }

    /// Loads a full [`RequestTrace`] (request + attempts + plugin executions) by `request_id`.
    pub fn get_request_trace(&self, request_id: &str) -> Result<Option<RequestTrace>> {
        let conn = self.lock_conn()?;
        let request = conn
            .query_row(
                "SELECT
                    id, created_at, site_id, protocol, method, path,
                    status, response_status, duration_ms, attempts, retries,
                    rate_limit_kind, session_id, session_title,
                    error_code, error_type, diagnostics_json, replay_payload_json,
                    terminal_key, client_title, client_title_is_explicit,
                    client_app, client_cwd, client_pid
                FROM request_logs
                WHERE id = ?1",
                params![request_id],
                map_request_log_row,
            )
            .optional()
            .with_context(|| format!("failed to fetch request_log {request_id}"))?;

        let Some(request) = request else {
            return Ok(None);
        };

        let mut attempt_stmt = conn
            .prepare(
                "SELECT
                    id, request_id, attempt, started_at, duration_ms,
                    connection_phase, reused_socket, upstream_response_received,
                    upstream_status, last_upstream_event, last_upstream_event_age_ms,
                    retry_reason, retry_delay_ms, stop_reason, error_code
                FROM attempt_logs
                WHERE request_id = ?1
                ORDER BY attempt ASC, id ASC",
            )
            .context("failed to prepare attempt_logs query")?;
        let attempts = attempt_stmt
            .query_map(params![request_id], map_attempt_log_row)?
            .collect::<rusqlite::Result<Vec<_>>>()?;

        let mut plugin_stmt = conn
            .prepare(
                "SELECT
                    id, request_id, plugin_id, hook, duration_ms, action, error, created_at
                FROM plugin_executions
                WHERE request_id = ?1
                ORDER BY id ASC",
            )
            .context("failed to prepare plugin_executions query")?;
        let plugin_executions = plugin_stmt
            .query_map(params![request_id], map_plugin_execution_row)?
            .collect::<rusqlite::Result<Vec<_>>>()?;

        Ok(Some(RequestTrace {
            request,
            attempts,
            plugin_executions,
        }))
    }

    /// Deletes all rows from `request_logs` (cascading to `attempt_logs` and `plugin_executions`).
    pub fn clear_logs(&self) -> Result<usize> {
        let conn = self.lock_conn()?;
        let deleted = conn
            .execute("DELETE FROM request_logs", [])
            .context("failed to clear request_logs")?;
        Ok(deleted)
    }

    /// Deletes logs older than `retention_days` and caps total rows at `max_rows`
    /// (keeping newest rows), then runs `PRAGMA wal_checkpoint(TRUNCATE);`.
    pub fn prune_logs(&self, retention_days: u32, max_rows: usize) -> Result<usize> {
        let mut conn = self.lock_conn()?;
        let cutoff = Duration::try_days(i64::from(retention_days))
            .and_then(|delta| Utc::now().checked_sub_signed(delta))
            .map(|dt| dt.to_rfc3339_opts(SecondsFormat::Millis, true));
        let max_rows_i64 = i64::try_from(max_rows).unwrap_or(i64::MAX);

        let tx = conn
            .transaction()
            .context("failed to begin prune_logs transaction")?;

        let deleted_by_age = if let Some(cutoff) = cutoff {
            tx.execute(
                "DELETE FROM request_logs WHERE created_at < ?1",
                params![cutoff],
            )
            .context("failed to prune aged request_logs")?
        } else {
            0
        };

        let deleted_by_cap = tx
            .execute(
                "DELETE FROM request_logs
                 WHERE rowid NOT IN (
                     SELECT rowid FROM request_logs
                     ORDER BY created_at DESC, rowid DESC
                     LIMIT ?1
                 )",
                params![max_rows_i64],
            )
            .context("failed to cap request_logs row count")?;

        tx.commit()
            .context("failed to commit prune_logs transaction")?;

        conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")
            .context("failed to run WAL truncate checkpoint")?;

        Ok(deleted_by_age + deleted_by_cap)
    }

    /// Computes aggregated request statistics for the current UTC day.
    pub fn stats_today(&self) -> Result<DailyStats> {
        let conn = self.lock_conn()?;
        let today = Utc::now().date_naive();
        let today_start = today
            .and_hms_opt(0, 0, 0)
            .expect("midnight is always valid")
            .and_utc()
            .to_rfc3339_opts(SecondsFormat::Millis, true);
        let tomorrow_start = today
            .succ_opt()
            .expect("UTC date has a next day")
            .and_hms_opt(0, 0, 0)
            .expect("midnight is always valid")
            .and_utc()
            .to_rfc3339_opts(SecondsFormat::Millis, true);

        let stats = conn
            .query_row(
                "SELECT
                    COUNT(*),
                    COALESCE(SUM(CASE WHEN status >= 200 AND status < 300 AND error_code IS NULL THEN 1 ELSE 0 END), 0),
                    COALESCE(SUM(CASE WHEN status IS NULL OR status >= 400 OR error_code IS NOT NULL THEN 1 ELSE 0 END), 0),
                    COALESCE(SUM(CASE WHEN retries > 0 THEN 1 ELSE 0 END), 0),
                    COALESCE(SUM(CASE WHEN retries > 0 AND status >= 200 AND status < 300 AND error_code IS NULL THEN 1 ELSE 0 END), 0),
                    COALESCE(SUM(retries), 0)
                 FROM request_logs
                 WHERE created_at >= ?1 AND created_at < ?2",
                params![today_start, tomorrow_start],
                |row| {
                    Ok(DailyStats {
                        total_requests: row.get::<_, i64>(0)? as u64,
                        success_count: row.get::<_, i64>(1)? as u64,
                        error_count: row.get::<_, i64>(2)? as u64,
                        retried_requests: row.get::<_, i64>(3)? as u64,
                        recovered_requests: row.get::<_, i64>(4)? as u64,
                        total_retries: row.get::<_, i64>(5)? as u64,
                    })
                },
            )
            .context("failed to compute stats_today")?;

        Ok(stats)
    }

    /// Reads a plugin KV value by `(plugin_id, key)`.
    pub fn kv_get(&self, plugin_id: &str, key: &str) -> Result<Option<String>> {
        let conn = self.lock_conn()?;
        conn.query_row(
            "SELECT value FROM plugin_kv WHERE plugin_id = ?1 AND key = ?2",
            params![plugin_id, key],
            |row| row.get(0),
        )
        .optional()
        .with_context(|| format!("failed to read plugin_kv ({plugin_id}, {key})"))
    }

    /// Inserts or updates a plugin KV entry.
    pub fn kv_set(&self, plugin_id: &str, key: &str, value: &str) -> Result<()> {
        let conn = self.lock_conn()?;
        let now = now_utc_timestamp();
        conn.execute(
            "INSERT INTO plugin_kv (plugin_id, key, value, updated_at)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(plugin_id, key) DO UPDATE SET
                 value = excluded.value,
                 updated_at = excluded.updated_at",
            params![plugin_id, key, value, now],
        )
        .with_context(|| format!("failed to set plugin_kv ({plugin_id}, {key})"))?;
        Ok(())
    }

    /// Deletes a plugin KV entry, returning `true` if a row was removed.
    pub fn kv_delete(&self, plugin_id: &str, key: &str) -> Result<bool> {
        let conn = self.lock_conn()?;
        let deleted = conn
            .execute(
                "DELETE FROM plugin_kv WHERE plugin_id = ?1 AND key = ?2",
                params![plugin_id, key],
            )
            .with_context(|| format!("failed to delete plugin_kv ({plugin_id}, {key})"))?;
        Ok(deleted > 0)
    }

    /// Reads the cached update check entry for `plugin_id`.
    pub fn get_update_cache(&self, plugin_id: &str) -> Result<Option<UpdateCacheRow>> {
        let conn = self.lock_conn()?;
        conn.query_row(
            "SELECT plugin_id, latest_version, download_url, checked_at, error
             FROM update_cache
             WHERE plugin_id = ?1",
            params![plugin_id],
            map_update_cache_row,
        )
        .optional()
        .with_context(|| format!("failed to fetch update_cache for {plugin_id}"))
    }

    /// Inserts or updates the cached update check entry for `row.plugin_id`.
    pub fn set_update_cache(&self, row: &UpdateCacheRow) -> Result<()> {
        let conn = self.lock_conn()?;
        let checked_at = normalize_utc_timestamp(&row.checked_at);
        conn.execute(
            "INSERT INTO update_cache (plugin_id, latest_version, download_url, checked_at, error)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(plugin_id) DO UPDATE SET
                 latest_version = excluded.latest_version,
                 download_url = excluded.download_url,
                 checked_at = excluded.checked_at,
                 error = excluded.error",
            params![
                row.plugin_id,
                row.latest_version,
                row.download_url,
                checked_at,
                row.error,
            ],
        )
        .with_context(|| format!("failed to upsert update_cache for {}", row.plugin_id))?;
        Ok(())
    }

    /// Lists all cached plugin update entries ordered by `plugin_id`.
    pub fn list_update_cache(&self) -> Result<Vec<UpdateCacheRow>> {
        let conn = self.lock_conn()?;
        let mut stmt = conn
            .prepare(
                "SELECT plugin_id, latest_version, download_url, checked_at, error
                 FROM update_cache
                 ORDER BY plugin_id ASC",
            )
            .context("failed to prepare list_update_cache")?;
        let rows = stmt
            .query_map([], map_update_cache_row)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }
}

fn migrate_request_logs_columns(conn: &Connection) -> Result<()> {
    let mut stmt = conn
        .prepare("PRAGMA table_info(request_logs);")
        .context("failed to inspect request_logs columns")?;
    let existing: HashSet<String> = stmt
        .query_map([], |row| row.get::<_, String>(1))?
        .collect::<rusqlite::Result<_>>()?;

    let additions = [
        (
            "terminal_key",
            "ALTER TABLE request_logs ADD COLUMN terminal_key TEXT;",
        ),
        (
            "client_title",
            "ALTER TABLE request_logs ADD COLUMN client_title TEXT;",
        ),
        (
            "client_title_is_explicit",
            "ALTER TABLE request_logs ADD COLUMN client_title_is_explicit INTEGER NOT NULL DEFAULT 0;",
        ),
        (
            "client_app",
            "ALTER TABLE request_logs ADD COLUMN client_app TEXT;",
        ),
        (
            "client_cwd",
            "ALTER TABLE request_logs ADD COLUMN client_cwd TEXT;",
        ),
        (
            "client_pid",
            "ALTER TABLE request_logs ADD COLUMN client_pid INTEGER;",
        ),
    ];

    for (col, ddl) in additions {
        if !existing.contains(col) {
            conn.execute_batch(ddl)
                .with_context(|| format!("failed to add column {col} to request_logs"))?;
        }
    }

    conn.execute_batch(
        "CREATE INDEX IF NOT EXISTS idx_request_logs_terminal_created
            ON request_logs(terminal_key, created_at DESC);
         CREATE INDEX IF NOT EXISTS idx_request_logs_duration
            ON request_logs(duration_ms DESC, created_at DESC);",
    )
    .context("failed to create terminal/duration indexes on request_logs")?;

    Ok(())
}

fn escape_like_pattern(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '\\' | '%' | '_' => {
                out.push('\\');
                out.push(ch);
            }
            _ => out.push(ch),
        }
    }
    out
}

fn map_request_log_row(row: &Row<'_>) -> rusqlite::Result<RequestLogRow> {
    let status: Option<i64> = row.get(6)?;
    let attempts: i64 = row.get(9)?;
    let retries: i64 = row.get(10)?;
    let client_title_is_explicit: Option<i64> = row.get(20)?;
    let client_pid: Option<i64> = row.get(23)?;

    Ok(RequestLogRow {
        id: row.get(0)?,
        created_at: row.get(1)?,
        site_id: row.get(2)?,
        protocol: row.get(3)?,
        method: row.get(4)?,
        path: row.get(5)?,
        status: status.and_then(|v| u16::try_from(v).ok()),
        response_status: row.get(7)?,
        duration_ms: row.get(8)?,
        attempts: u32::try_from(attempts).unwrap_or(0),
        retries: u32::try_from(retries).unwrap_or(0),
        rate_limit_kind: row.get(11)?,
        session_id: row.get(12)?,
        session_title: row.get(13)?,
        error_code: row.get(14)?,
        error_type: row.get(15)?,
        diagnostics_json: row.get(16)?,
        replay_payload_json: row.get(17)?,
        terminal_key: row.get(18)?,
        client_title: row.get(19)?,
        client_title_is_explicit: client_title_is_explicit.unwrap_or(0) != 0,
        client_app: row.get(21)?,
        client_cwd: row.get(22)?,
        client_pid: client_pid.and_then(|v| u32::try_from(v).ok()),
    })
}

fn map_attempt_log_row(row: &Row<'_>) -> rusqlite::Result<AttemptLogRow> {
    let attempt: i64 = row.get(2)?;
    let reused_socket: Option<i64> = row.get(6)?;
    let upstream_response_received: i64 = row.get(7)?;
    let upstream_status: Option<i64> = row.get(8)?;

    Ok(AttemptLogRow {
        id: Some(row.get(0)?),
        request_id: row.get(1)?,
        attempt: u32::try_from(attempt).unwrap_or(0),
        started_at: row.get(3)?,
        duration_ms: row.get(4)?,
        connection_phase: row.get(5)?,
        reused_socket: reused_socket.map(|v| v != 0),
        upstream_response_received: upstream_response_received != 0,
        upstream_status: upstream_status.and_then(|v| u16::try_from(v).ok()),
        last_upstream_event: row.get(9)?,
        last_upstream_event_age_ms: row.get(10)?,
        retry_reason: row.get(11)?,
        retry_delay_ms: row.get(12)?,
        stop_reason: row.get(13)?,
        error_code: row.get(14)?,
    })
}

fn map_plugin_execution_row(row: &Row<'_>) -> rusqlite::Result<PluginExecutionRow> {
    Ok(PluginExecutionRow {
        id: Some(row.get(0)?),
        request_id: row.get(1)?,
        plugin_id: row.get(2)?,
        hook: row.get(3)?,
        duration_ms: row.get(4)?,
        action: row.get(5)?,
        error: row.get(6)?,
        created_at: row.get(7)?,
    })
}

fn map_update_cache_row(row: &Row<'_>) -> rusqlite::Result<UpdateCacheRow> {
    Ok(UpdateCacheRow {
        plugin_id: row.get(0)?,
        latest_version: row.get(1)?,
        download_url: row.get(2)?,
        checked_at: row.get(3)?,
        error: row.get(4)?,
    })
}
