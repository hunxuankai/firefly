//! In-flight request state bus, broadcast event stream, per-request control handles,
//! and atomic `live-status.json` snapshot writer.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use chrono::{Duration as ChronoDuration, SecondsFormat, Utc};
use serde::{Deserialize, Serialize};
use tokio::sync::{Notify, broadcast};
use tokio_util::sync::CancellationToken;

use crate::client_source::ClientSource;
use crate::db::now_utc_timestamp;
use crate::protocol::Protocol;
use crate::terminal_tasks::{
    DEFAULT_IDLE_GAP_MS, TerminalTaskCursor, advance_task_cursor, parse_rfc3339_ms,
};

const LIVE_EVENT_CHANNEL_CAPACITY: usize = 256;
const MAX_TASK_CURSORS: usize = 512;

/// Snapshot of an active in-flight proxied request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LiveRequest {
    pub request_id: String,
    pub site_id: String,
    pub site_name: String,
    pub protocol: Protocol,
    pub path: String,
    pub session_id: Option<String>,
    pub session_title: Option<String>,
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
    #[serde(default)]
    pub task_started_at: Option<String>,
    pub phase: String,
    pub attempt: u32,
    pub retries: u32,
    pub retry_in_ms: Option<u64>,
    pub next_retry_at: Option<String>,
    pub started_at: String,
    pub elapsed_ms: u64,
    pub reason: Option<String>,
    pub rate_limit_kind: Option<String>,
    pub message: Option<String>,
}

/// Partial update applied to an active [`LiveRequest`].
#[derive(Debug, Clone, Default, Deserialize)]
pub struct LivePatch {
    pub phase: Option<String>,
    pub attempt: Option<u32>,
    pub retries: Option<u32>,
    pub retry_in_ms: Option<u64>,
    #[serde(default)]
    pub clear_retry_in: bool,
    pub session_id: Option<String>,
    pub session_title: Option<String>,
    #[serde(default)]
    pub terminal_key: Option<String>,
    #[serde(default)]
    pub client_title: Option<String>,
    #[serde(default)]
    pub client_title_is_explicit: Option<bool>,
    #[serde(default)]
    pub client_app: Option<String>,
    #[serde(default)]
    pub client_cwd: Option<String>,
    #[serde(default)]
    pub client_pid: Option<u32>,
    #[serde(default)]
    pub task_started_at: Option<String>,
    pub reason: Option<String>,
    pub rate_limit_kind: Option<String>,
    pub message: Option<String>,
}

/// Real-time event broadcast to UI, tray, and CLI subscribers.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum LiveEvent {
    Started {
        request: LiveRequest,
    },
    Updated {
        request: LiveRequest,
    },
    Finished {
        request_id: String,
        status: Option<u16>,
        duration_ms: u64,
    },
    PluginUpdateCheck {
        plugin_id: String,
        latest_version: Option<String>,
        has_update: bool,
        error: Option<String>,
    },
}

/// Atomic status file payload written to `~/.firefly/live-status.json`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LiveStatusSnapshot {
    pub updated_at: String,
    pub active_count: usize,
    pub retrying_count: usize,
    pub requests: Vec<LiveRequest>,
}

struct LiveEntry {
    request: LiveRequest,
    started_instant: Instant,
    cancel: CancellationToken,
    retry_now: Arc<Notify>,
}

struct LiveStateInner {
    entries: Mutex<HashMap<String, LiveEntry>>,
    task_cursors: Mutex<HashMap<String, TerminalTaskCursor>>,
    tx: broadcast::Sender<LiveEvent>,
    status_file_path: Option<PathBuf>,
    flush_lock: Mutex<()>,
    flush_dirty: AtomicBool,
    flush_in_flight: AtomicBool,
}

/// Manages active requests, live broadcast events, per-request cancel/retry-now controls,
/// and atomic `live-status.json` snapshots.
#[derive(Clone)]
pub struct LiveStateManager {
    inner: Arc<LiveStateInner>,
}

impl LiveStateManager {
    pub fn new(status_file_path: Option<PathBuf>) -> Self {
        let (tx, _) = broadcast::channel(LIVE_EVENT_CHANNEL_CAPACITY);
        Self {
            inner: Arc::new(LiveStateInner {
                entries: Mutex::new(HashMap::new()),
                task_cursors: Mutex::new(HashMap::new()),
                tx,
                status_file_path,
                flush_lock: Mutex::new(()),
                flush_dirty: AtomicBool::new(false),
                flush_in_flight: AtomicBool::new(false),
            }),
        }
    }

    /// Registers a new in-flight request and returns an RAII guard that auto-finishes on drop.
    pub fn register(
        &self,
        request_id: impl Into<String>,
        site_id: impl Into<String>,
        site_name: impl Into<String>,
        protocol: Protocol,
        path: impl Into<String>,
    ) -> LiveRequestGuard {
        let request_id = request_id.into();
        let cancel = CancellationToken::new();
        let retry_now = Arc::new(Notify::new());
        let request = LiveRequest {
            request_id: request_id.clone(),
            site_id: site_id.into(),
            site_name: site_name.into(),
            protocol,
            path: path.into(),
            session_id: None,
            session_title: None,
            terminal_key: None,
            client_title: None,
            client_title_is_explicit: false,
            client_app: None,
            client_cwd: None,
            client_pid: None,
            task_started_at: None,
            phase: "connecting".to_string(),
            attempt: 1,
            retries: 0,
            retry_in_ms: None,
            next_retry_at: None,
            started_at: now_utc_timestamp(),
            elapsed_ms: 0,
            reason: None,
            rate_limit_kind: None,
            message: None,
        };

        {
            let mut entries = self
                .inner
                .entries
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            entries.insert(
                request_id.clone(),
                LiveEntry {
                    request: request.clone(),
                    started_instant: Instant::now(),
                    cancel: cancel.clone(),
                    retry_now: retry_now.clone(),
                },
            );
            let _ = self.inner.tx.send(LiveEvent::Started { request });
        }

        self.schedule_status_flush();

        LiveRequestGuard {
            manager: self.clone(),
            request_id,
            cancel,
            retry_now,
            finished: false,
        }
    }

    /// Applies a [`LivePatch`] to an active request, emits [`LiveEvent::Updated`],
    /// and schedules a status file update.
    pub fn update(&self, request_id: &str, patch: LivePatch) {
        let should_flush = {
            let mut entries = self
                .inner
                .entries
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            let Some(entry) = entries.get_mut(request_id) else {
                return;
            };

            let req = &mut entry.request;
            if let Some(phase) = patch.phase {
                let leaving_retrying = req.phase == "retrying" && phase != "retrying";
                let clear_for_phase = matches!(phase.as_str(), "streaming" | "done");
                req.phase = phase;
                if leaving_retrying {
                    req.retry_in_ms = None;
                    req.next_retry_at = None;
                    req.reason = None;
                    req.rate_limit_kind = None;
                    req.message = None;
                } else if clear_for_phase {
                    req.retry_in_ms = None;
                    req.next_retry_at = None;
                }
            }
            if let Some(attempt) = patch.attempt {
                req.attempt = attempt;
            }
            if let Some(retries) = patch.retries {
                req.retries = retries;
            }
            if let Some(retry_in_ms) = patch.retry_in_ms {
                req.retry_in_ms = Some(retry_in_ms);
                let delta = ChronoDuration::milliseconds(
                    i64::try_from(retry_in_ms).unwrap_or(i64::MAX / 2),
                );
                req.next_retry_at = Utc::now()
                    .checked_add_signed(delta)
                    .map(|dt| dt.to_rfc3339_opts(SecondsFormat::Millis, true));
            } else if patch.clear_retry_in {
                req.retry_in_ms = None;
                req.next_retry_at = None;
            }
            if let Some(session_id) = patch.session_id {
                req.session_id = Some(session_id);
            }
            if let Some(session_title) = patch.session_title {
                req.session_title = Some(session_title);
            }
            if let Some(terminal_key) = patch.terminal_key {
                req.terminal_key = Some(terminal_key);
            }
            if let Some(client_title) = patch.client_title {
                req.client_title = Some(client_title);
            }
            if let Some(client_title_is_explicit) = patch.client_title_is_explicit {
                req.client_title_is_explicit = client_title_is_explicit;
            }
            if let Some(client_app) = patch.client_app {
                req.client_app = Some(client_app);
            }
            if let Some(client_cwd) = patch.client_cwd {
                req.client_cwd = Some(client_cwd);
            }
            if let Some(client_pid) = patch.client_pid {
                req.client_pid = Some(client_pid);
            }
            if let Some(task_started_at) = patch.task_started_at {
                req.task_started_at = Some(task_started_at);
            }
            if let Some(reason) = patch.reason {
                req.reason = Some(reason);
            }
            if let Some(rate_limit_kind) = patch.rate_limit_kind {
                req.rate_limit_kind = Some(rate_limit_kind);
            }
            if let Some(message) = patch.message {
                req.message = Some(message);
            }

            req.elapsed_ms = elapsed_millis(entry.started_instant);
            let _ = self
                .inner
                .tx
                .send(LiveEvent::Updated { request: req.clone() });
            true
        };

        if should_flush {
            self.schedule_status_flush();
        }
    }

    /// Returns whether an in-memory rolling task cursor already exists for `terminal_key`.
    pub fn has_task_cursor(&self, terminal_key: &str) -> bool {
        let cursors = self
            .inner
            .task_cursors
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        cursors.contains_key(terminal_key)
    }

    /// Attaches resolved terminal/client attribution to an active request, advances the
    /// per-terminal rolling task cursor (falling back to `seeded_cursor` when absent),
    /// emits [`LiveEvent::Updated`], and schedules a status file update.
    pub fn attach_client_source(
        &self,
        request_id: &str,
        source: &ClientSource,
        seeded_cursor: Option<TerminalTaskCursor>,
    ) {
        let should_flush = {
            // Lock order is always `entries` -> `task_cursors` across all methods.
            let mut entries = self
                .inner
                .entries
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            let Some(entry) = entries.get_mut(request_id) else {
                return;
            };

            let started_at = entry.request.started_at.clone();
            let started_at_ms =
                parse_rfc3339_ms(&started_at).unwrap_or_else(|| Utc::now().timestamp_millis());

            let task_started_at = {
                let mut cursors = self
                    .inner
                    .task_cursors
                    .lock()
                    .unwrap_or_else(|poison| poison.into_inner());
                let prior = cursors.get(&source.terminal_key).or(seeded_cursor.as_ref());
                let updated = advance_task_cursor(
                    prior,
                    &started_at,
                    started_at_ms,
                    &source.client_title,
                    source.client_title_is_explicit,
                    DEFAULT_IDLE_GAP_MS,
                );
                if !cursors.contains_key(&source.terminal_key)
                    && cursors.len() >= MAX_TASK_CURSORS
                    && let Some(oldest_key) = cursors
                        .iter()
                        .min_by_key(|(_, cursor)| cursor.last_ended_at_ms)
                        .map(|(k, _)| k.clone())
                {
                    cursors.remove(&oldest_key);
                }
                let task_started_at = updated.task_started_at.clone();
                cursors.insert(source.terminal_key.clone(), updated);
                task_started_at
            };

            let req = &mut entry.request;
            req.terminal_key = Some(source.terminal_key.clone());
            req.client_title = Some(source.client_title.clone());
            req.client_title_is_explicit = source.client_title_is_explicit;
            req.client_app = source.client_app.clone();
            req.client_cwd = source.client_cwd.clone();
            req.client_pid = source.client_pid;
            req.task_started_at = Some(task_started_at);
            req.elapsed_ms = elapsed_millis(entry.started_instant);

            let _ = self
                .inner
                .tx
                .send(LiveEvent::Updated { request: req.clone() });
            true
        };

        if should_flush {
            self.schedule_status_flush();
        }
    }

    /// Removes an active request, emits [`LiveEvent::Finished`], and schedules a status file update.
    pub fn finish(&self, request_id: &str, status: Option<u16>) {
        let should_flush = {
            // Lock order is always `entries` -> `task_cursors` across all methods.
            let mut entries = self
                .inner
                .entries
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            if let Some(entry) = entries.remove(request_id) {
                if let Some(ref terminal_key) = entry.request.terminal_key {
                    let mut cursors = self
                        .inner
                        .task_cursors
                        .lock()
                        .unwrap_or_else(|poison| poison.into_inner());
                    if let Some(cursor) = cursors.get_mut(terminal_key) {
                        cursor.last_ended_at_ms =
                            cursor.last_ended_at_ms.max(Utc::now().timestamp_millis());
                    }
                }
                let duration_ms = elapsed_millis(entry.started_instant);
                let _ = self.inner.tx.send(LiveEvent::Finished {
                    request_id: request_id.to_string(),
                    status,
                    duration_ms,
                });
                true
            } else {
                false
            }
        };

        if should_flush {
            self.schedule_status_flush();
        }
    }

    /// Returns a snapshot of all currently active requests with freshly computed `elapsed_ms`.
    pub fn snapshot(&self) -> Vec<LiveRequest> {
        let entries = self
            .inner
            .entries
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let mut requests: Vec<LiveRequest> = entries
            .values()
            .map(|entry| {
                let mut req = entry.request.clone();
                req.elapsed_ms = elapsed_millis(entry.started_instant);
                req
            })
            .collect();
        requests.sort_by(|a, b| {
            a.started_at
                .cmp(&b.started_at)
                .then_with(|| a.request_id.cmp(&b.request_id))
        });
        requests
    }

    /// Builds a full [`LiveStatusSnapshot`] with aggregate counts.
    pub fn status_snapshot(&self) -> LiveStatusSnapshot {
        let requests = self.snapshot();
        let active_count = requests.len();
        let retrying_count = requests.iter().filter(|r| r.phase == "retrying").count();
        LiveStatusSnapshot {
            updated_at: now_utc_timestamp(),
            active_count,
            retrying_count,
            requests,
        }
    }

    /// Subscribes to the live event broadcast stream.
    pub fn subscribe(&self) -> broadcast::Receiver<LiveEvent> {
        self.inner.tx.subscribe()
    }

    /// Broadcasts an arbitrary [`LiveEvent`] to all subscribers.
    pub fn emit_event(&self, event: LiveEvent) {
        let _ = self.inner.tx.send(event);
    }

    /// Cancels an active request by triggering its [`CancellationToken`].
    pub fn cancel_request(&self, request_id: &str) -> bool {
        let entries = self
            .inner
            .entries
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        if let Some(entry) = entries.get(request_id) {
            entry.cancel.cancel();
            true
        } else {
            false
        }
    }

    /// Wakes a retrying request immediately to skip the remaining backoff sleep.
    /// Returns `false` if the request does not exist or is not currently in `"retrying"` phase.
    pub fn retry_now(&self, request_id: &str) -> bool {
        let entries = self
            .inner
            .entries
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        if let Some(entry) = entries.get(request_id)
            && entry.request.phase == "retrying"
        {
            entry.retry_now.notify_one();
            true
        } else {
            false
        }
    }

    /// Coalesces implicit status file writes onto Tokio's blocking pool when running inside
    /// a Tokio runtime, falling back to a synchronous write otherwise.
    fn schedule_status_flush(&self) {
        if self.inner.status_file_path.is_none() {
            return;
        }

        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            self.inner.flush_dirty.store(true, Ordering::SeqCst);
            if self
                .inner
                .flush_in_flight
                .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
                .is_ok()
            {
                let manager = self.clone();
                handle.spawn_blocking(move || {
                    manager.drain_background_flush();
                });
            }
        } else {
            self.flush_status_file();
        }
    }

    fn drain_background_flush(&self) {
        loop {
            self.inner.flush_dirty.store(false, Ordering::SeqCst);
            self.flush_status_file();

            self.inner.flush_in_flight.store(false, Ordering::SeqCst);
            if !self.inner.flush_dirty.load(Ordering::SeqCst) {
                break;
            }
            if self
                .inner
                .flush_in_flight
                .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
                .is_err()
            {
                break;
            }
        }
    }

    /// Synchronously writes the current status snapshot to the configured `status_file_path`
    /// via a `.tmp` file and rename (no `fsync`). Logs a warning on I/O failure and never panics.
    pub fn flush_status_file(&self) {
        let Some(path) = &self.inner.status_file_path else {
            return;
        };

        let _flush_guard = self
            .inner
            .flush_lock
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());

        let snapshot = self.status_snapshot();
        let payload = match serde_json::to_vec_pretty(&snapshot) {
            Ok(bytes) => bytes,
            Err(err) => {
                tracing::warn!(error = %err, "failed to serialize live status snapshot");
                return;
            }
        };

        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
            && let Err(err) = fs::create_dir_all(parent)
        {
            tracing::warn!(
                path = %parent.display(),
                error = %err,
                "failed to create parent directory for live status file"
            );
            return;
        }

        if let Err(err) = write_ephemeral_status_file(path, &payload) {
            tracing::warn!(
                path = %path.display(),
                error = %err,
                "failed to write live status snapshot"
            );
        }
    }
}

/// Writes an ephemeral status snapshot directly to `<target>.tmp` without `fsync` and renames it
/// into place (with at most one brief retry for transient reader contention).
fn write_ephemeral_status_file(target: &Path, content: &[u8]) -> std::io::Result<()> {
    let mut tmp_os = target.as_os_str().to_os_string();
    tmp_os.push(".tmp");
    let tmp_path = PathBuf::from(tmp_os);

    if let Err(err) = fs::write(&tmp_path, content) {
        let _ = fs::remove_file(&tmp_path);
        return Err(err);
    }

    if let Err(first_err) = fs::rename(&tmp_path, target) {
        std::thread::sleep(Duration::from_millis(5));
        if let Err(retry_err) = fs::rename(&tmp_path, target) {
            let _ = fs::remove_file(&tmp_path);
            return Err(if cfg!(windows) { retry_err } else { first_err });
        }
    }

    Ok(())
}

/// RAII handle for an active request registered in [`LiveStateManager`].
pub struct LiveRequestGuard {
    manager: LiveStateManager,
    request_id: String,
    cancel: CancellationToken,
    retry_now: Arc<Notify>,
    finished: bool,
}

impl LiveRequestGuard {
    pub fn request_id(&self) -> &str {
        &self.request_id
    }

    pub fn cancel_token(&self) -> CancellationToken {
        self.cancel.clone()
    }

    pub fn retry_notify(&self) -> Arc<Notify> {
        self.retry_now.clone()
    }

    pub fn mark_finished(&mut self, status: Option<u16>) {
        if !self.finished {
            self.finished = true;
            self.manager.finish(&self.request_id, status);
        }
    }
}

impl Drop for LiveRequestGuard {
    fn drop(&mut self) {
        if !self.finished {
            self.finished = true;
            self.manager.finish(&self.request_id, None);
        }
    }
}

fn elapsed_millis(started: Instant) -> u64 {
    u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::terminal_tasks::format_utc_ms;

    #[test]
    fn live_state_tracks_terminal_source_and_preserves_task_started_at_across_turns() {
        let manager = LiveStateManager::new(None);
        let mut rx = manager.subscribe();

        assert!(!manager.has_task_cursor("pid:900:1"));

        // 1. First request attaches a fallback title -> task_started_at == req1.started_at.
        let mut g1 = manager.register("req-1", "site-1", "Site 1", Protocol::Anthropic, "/v1/messages");
        let fallback_source = ClientSource {
            terminal_key: "pid:900:1".to_string(),
            client_title: "Windows Terminal · firefly".to_string(),
            client_title_is_explicit: false,
            client_app: Some("Windows Terminal".to_string()),
            client_cwd: Some("D:\\work\\firefly".to_string()),
            client_pid: Some(900),
        };
        manager.attach_client_source("req-1", &fallback_source, None);
        assert!(manager.has_task_cursor("pid:900:1"));

        let snap1 = manager.snapshot();
        assert_eq!(snap1.len(), 1);
        let req1 = &snap1[0];
        assert_eq!(req1.terminal_key.as_deref(), Some("pid:900:1"));
        assert_eq!(req1.client_title.as_deref(), Some("Windows Terminal · firefly"));
        assert!(!req1.client_title_is_explicit);
        assert_eq!(req1.client_app.as_deref(), Some("Windows Terminal"));
        assert_eq!(req1.client_cwd.as_deref(), Some("D:\\work\\firefly"));
        assert_eq!(req1.client_pid, Some(900));
        assert_eq!(req1.task_started_at.as_deref(), Some(req1.started_at.as_str()));
        let first_started_at = req1.started_at.clone();

        // Drain Started + Updated events for req-1 and verify Updated carried attribution.
        assert!(matches!(rx.try_recv(), Ok(LiveEvent::Started { .. })));
        match rx.try_recv() {
            Ok(LiveEvent::Updated { request }) => {
                assert_eq!(request.request_id, "req-1");
                assert_eq!(
                    request.task_started_at.as_deref(),
                    Some(first_started_at.as_str())
                );
            }
            other => panic!("expected LiveEvent::Updated for req-1, got {other:?}"),
        }

        g1.mark_finished(Some(200));

        // Ensure distinct millisecond timestamp for subsequent request.
        std::thread::sleep(Duration::from_millis(5));

        // 2. Second request upgrades fallback title to explicit title -> preserves first task_started_at.
        let mut g2 = manager.register("req-2", "site-1", "Site 1", Protocol::Anthropic, "/v1/messages");
        let explicit_a = ClientSource {
            terminal_key: "pid:900:1".to_string(),
            client_title: "Auth Refactor".to_string(),
            client_title_is_explicit: true,
            client_app: Some("Windows Terminal".to_string()),
            client_cwd: Some("D:\\work\\firefly".to_string()),
            client_pid: Some(900),
        };
        manager.attach_client_source("req-2", &explicit_a, None);

        let snap2 = manager.snapshot();
        assert_eq!(snap2.len(), 1);
        let req2 = &snap2[0];
        assert_ne!(req2.started_at, first_started_at);
        assert_eq!(req2.client_title.as_deref(), Some("Auth Refactor"));
        assert!(req2.client_title_is_explicit);
        assert_eq!(req2.task_started_at.as_deref(), Some(first_started_at.as_str()));

        g2.mark_finished(Some(200));

        std::thread::sleep(Duration::from_millis(5));

        // 3. Third request switches to a different explicit title -> fresh task_started_at == req3.started_at.
        let mut g3 = manager.register("req-3", "site-1", "Site 1", Protocol::Anthropic, "/v1/messages");
        let explicit_b = ClientSource {
            terminal_key: "pid:900:1".to_string(),
            client_title: "Billing Migration".to_string(),
            client_title_is_explicit: true,
            client_app: Some("Windows Terminal".to_string()),
            client_cwd: Some("D:\\work\\firefly".to_string()),
            client_pid: Some(900),
        };
        manager.attach_client_source("req-3", &explicit_b, None);

        let snap3 = manager.snapshot();
        assert_eq!(snap3.len(), 1);
        let req3 = &snap3[0];
        assert_ne!(req3.started_at, first_started_at);
        assert_eq!(req3.task_started_at.as_deref(), Some(req3.started_at.as_str()));
        assert_ne!(req3.task_started_at.as_deref(), Some(first_started_at.as_str()));

        g3.mark_finished(Some(200));

        // 4. Cold terminal with no in-memory cursor seeds from `seeded_cursor` and preserves its task_started_at.
        let now_ms = Utc::now().timestamp_millis();
        let seeded_started_ms = now_ms - 60_000;
        let seeded_started_at = format_utc_ms(seeded_started_ms);
        let seeded_cursor = TerminalTaskCursor {
            task_started_at: seeded_started_at.clone(),
            task_started_at_ms: seeded_started_ms,
            last_ended_at_ms: now_ms - 10_000,
            title: "Seeded Task".to_string(),
            title_is_explicit: true,
        };
        assert!(!manager.has_task_cursor("pid:901:1"));

        let mut g4 = manager.register("req-4", "site-1", "Site 1", Protocol::Anthropic, "/v1/messages");
        let seeded_source = ClientSource {
            terminal_key: "pid:901:1".to_string(),
            client_title: "seeded task".to_string(),
            client_title_is_explicit: true,
            client_app: Some("VS Code".to_string()),
            client_cwd: None,
            client_pid: Some(901),
        };
        manager.attach_client_source("req-4", &seeded_source, Some(seeded_cursor));
        assert!(manager.has_task_cursor("pid:901:1"));

        let snap4 = manager.snapshot();
        assert_eq!(snap4.len(), 1);
        assert_eq!(
            snap4[0].task_started_at.as_deref(),
            Some(seeded_started_at.as_str())
        );

        g4.mark_finished(Some(200));
    }
}
