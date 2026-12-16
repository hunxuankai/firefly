//! In-flight request state bus, broadcast event stream, per-request control handles,
//! and atomic `live-status.json` snapshot writer.

use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use chrono::{Duration as ChronoDuration, SecondsFormat, Utc};
use serde::{Deserialize, Serialize};
use tokio::sync::{Notify, broadcast};
use tokio_util::sync::CancellationToken;

use crate::config::atomic_write_file;
use crate::db::now_utc_timestamp;
use crate::protocol::Protocol;

const LIVE_EVENT_CHANNEL_CAPACITY: usize = 256;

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
    tx: broadcast::Sender<LiveEvent>,
    status_file_path: Option<PathBuf>,
    flush_lock: Mutex<()>,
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
                tx,
                status_file_path,
                flush_lock: Mutex::new(()),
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
        }

        self.emit_event(LiveEvent::Started { request });
        self.flush_status_file();

        LiveRequestGuard {
            manager: self.clone(),
            request_id,
            cancel,
            retry_now,
            finished: false,
        }
    }

    /// Applies a [`LivePatch`] to an active request, emits [`LiveEvent::Updated`],
    /// and updates the status file.
    pub fn update(&self, request_id: &str, patch: LivePatch) {
        let updated = {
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
                let clear_for_phase =
                    matches!(phase.as_str(), "streaming" | "done") && patch.retry_in_ms.is_none();
                req.phase = phase;
                if clear_for_phase {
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
            req.clone()
        };

        self.emit_event(LiveEvent::Updated { request: updated });
        self.flush_status_file();
    }

    /// Removes an active request, emits [`LiveEvent::Finished`], and flushes the status file.
    pub fn finish(&self, request_id: &str, status: Option<u16>) {
        let removed = {
            let mut entries = self
                .inner
                .entries
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            entries.remove(request_id)
        };

        if let Some(entry) = removed {
            let duration_ms = elapsed_millis(entry.started_instant);
            self.emit_event(LiveEvent::Finished {
                request_id: request_id.to_string(),
                status,
                duration_ms,
            });
            self.flush_status_file();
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
    pub fn retry_now(&self, request_id: &str) -> bool {
        let entries = self
            .inner
            .entries
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        if let Some(entry) = entries.get(request_id) {
            entry.retry_now.notify_one();
            true
        } else {
            false
        }
    }

    /// Atomically writes the current status snapshot to the configured `status_file_path`.
    /// Logs a warning on I/O failure and never panics.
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

        if let Err(err) = atomic_write_file(path, &payload) {
            tracing::warn!(
                path = %path.display(),
                error = %err,
                "failed to write live status snapshot"
            );
        }
    }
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
