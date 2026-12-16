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

    /// Removes an active request, emits [`LiveEvent::Finished`], and schedules a status file update.
    pub fn finish(&self, request_id: &str, status: Option<u16>) {
        let should_flush = {
            let mut entries = self
                .inner
                .entries
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            if let Some(entry) = entries.remove(request_id) {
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
