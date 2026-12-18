//! In-app updater powered by `tauri-plugin-updater` (GitHub Releases `latest.json` + Minisign).
//!
//! State lives in Rust (`AppUpdaterState`) so update notifications and active download
//! progress survive lightweight-tray WebView destruction and respect `config.default_proxy_url`.

use std::sync::atomic::Ordering;
use std::sync::{Mutex, RwLock};
use std::time::Duration;

use chrono::Utc;
use serde::Serialize;
use tauri::{AppHandle, Manager};
use tauri_plugin_updater::{Update, UpdaterExt};
use tokio_util::sync::CancellationToken;
use url::Url;

use crate::DesktopState;

const STARTUP_CHECK_DELAY: Duration = Duration::from_secs(5);
const UPDATER_REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

/// Lifecycle status of the Firefly desktop updater.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AppUpdateStatus {
    Idle,
    Checking,
    UpToDate,
    Available,
    Downloading,
    Installing,
    Error,
}

/// Serializable snapshot returned to the WebView frontend via Tauri commands.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AppUpdateSnapshot {
    pub status: AppUpdateStatus,
    pub current_version: String,
    pub latest_version: Option<String>,
    pub release_notes: Option<String>,
    pub release_date: Option<String>,
    pub checked_at: Option<String>,
    pub downloaded_bytes: u64,
    pub total_bytes: Option<u64>,
    pub error: Option<String>,
    /// Incremented whenever the user clicks "检查更新" from the system tray so the UI
    /// navigates straight to Settings without racing WebView creation.
    pub tray_check_seq: u64,
}

impl AppUpdateSnapshot {
    pub fn initial(current_version: impl Into<String>) -> Self {
        Self {
            status: AppUpdateStatus::Idle,
            current_version: current_version.into(),
            latest_version: None,
            release_notes: None,
            release_date: None,
            checked_at: None,
            downloaded_bytes: 0,
            total_bytes: None,
            error: None,
            tray_check_seq: 0,
        }
    }

    fn is_busy(&self) -> bool {
        matches!(
            self.status,
            AppUpdateStatus::Checking
                | AppUpdateStatus::Downloading
                | AppUpdateStatus::Installing
        )
    }
}

/// Shared updater state managed by Tauri across window recreations.
pub struct AppUpdaterState {
    snapshot: RwLock<AppUpdateSnapshot>,
    pending: Mutex<Option<Update>>,
    op_lock: tokio::sync::Mutex<()>,
}

impl AppUpdaterState {
    pub fn new() -> Self {
        Self::with_version(env!("CARGO_PKG_VERSION"))
    }

    pub fn with_version(version: impl Into<String>) -> Self {
        Self {
            snapshot: RwLock::new(AppUpdateSnapshot::initial(version)),
            pending: Mutex::new(None),
            op_lock: tokio::sync::Mutex::new(()),
        }
    }

    pub fn snapshot(&self) -> AppUpdateSnapshot {
        self.snapshot
            .read()
            .unwrap_or_else(|poison| poison.into_inner())
            .clone()
    }

    pub fn bump_tray_check_seq(&self) -> u64 {
        let mut guard = self
            .snapshot
            .write()
            .unwrap_or_else(|poison| poison.into_inner());
        guard.tray_check_seq = guard.tray_check_seq.saturating_add(1);
        guard.tray_check_seq
    }

    fn update_snapshot<F>(&self, f: F) -> AppUpdateSnapshot
    where
        F: FnOnce(&mut AppUpdateSnapshot),
    {
        let mut guard = self
            .snapshot
            .write()
            .unwrap_or_else(|poison| poison.into_inner());
        f(&mut guard);
        guard.clone()
    }

    fn set_pending(&self, update: Option<Update>) {
        let mut guard = self
            .pending
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        *guard = update;
    }

    fn take_pending(&self) -> Option<Update> {
        self.pending
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .take()
    }

    fn mark_checking(&self) -> AppUpdateSnapshot {
        self.update_snapshot(|s| {
            s.status = AppUpdateStatus::Checking;
            s.error = None;
        })
    }

    fn mark_up_to_date(&self, checked_at: String) -> AppUpdateSnapshot {
        self.set_pending(None);
        self.update_snapshot(|s| {
            s.status = AppUpdateStatus::UpToDate;
            s.latest_version = None;
            s.release_notes = None;
            s.release_date = None;
            s.checked_at = Some(checked_at);
            s.downloaded_bytes = 0;
            s.total_bytes = None;
            s.error = None;
        })
    }

    fn mark_available(
        &self,
        version: String,
        release_notes: Option<String>,
        release_date: Option<String>,
        checked_at: String,
    ) -> AppUpdateSnapshot {
        self.update_snapshot(|s| {
            s.status = AppUpdateStatus::Available;
            s.latest_version = Some(version);
            s.release_notes = release_notes;
            s.release_date = release_date;
            s.checked_at = Some(checked_at);
            s.downloaded_bytes = 0;
            s.total_bytes = None;
            s.error = None;
        })
    }

    fn mark_downloading(&self) -> AppUpdateSnapshot {
        self.update_snapshot(|s| {
            s.status = AppUpdateStatus::Downloading;
            s.downloaded_bytes = 0;
            s.total_bytes = None;
            s.error = None;
        })
    }

    fn record_download_chunk(&self, chunk_length: usize, content_length: Option<u64>) {
        self.update_snapshot(|s| {
            s.downloaded_bytes = s.downloaded_bytes.saturating_add(chunk_length as u64);
            if let Some(total) = content_length {
                s.total_bytes = Some(total);
            }
        });
    }

    fn mark_installing(&self) -> AppUpdateSnapshot {
        self.update_snapshot(|s| {
            s.status = AppUpdateStatus::Installing;
            s.error = None;
        })
    }

    fn mark_error(&self, err_msg: String, checked_at: Option<String>) -> AppUpdateSnapshot {
        self.update_snapshot(|s| {
            s.status = AppUpdateStatus::Error;
            if let Some(ts) = checked_at {
                s.checked_at = Some(ts);
            }
            s.error = Some(err_msg);
        })
    }
}

/// Parses optional user-configured upstream proxy URL for updater HTTP requests.
/// Invalid URLs log a warning and gracefully fall back to direct connection.
pub(crate) fn parse_proxy_url(raw: Option<&str>) -> Option<Url> {
    let trimmed = raw?.trim();
    if trimmed.is_empty() {
        return None;
    }
    match Url::parse(trimmed) {
        Ok(url) => Some(url),
        Err(err) => {
            tracing::warn!(
                proxy = trimmed,
                error = %err,
                "ignoring invalid default_proxy_url for app updater; falling back to direct connection"
            );
            None
        }
    }
}

fn extract_release_date(update: &Update) -> Option<String> {
    if let Some(pub_date) = update
        .raw_json
        .get("pub_date")
        .and_then(|value| value.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Some(pub_date.to_string());
    }
    update.date.map(|dt| dt.to_string())
}

fn build_updater(app: &AppHandle) -> tauri_plugin_updater::Result<tauri_plugin_updater::Updater> {
    let proxy_raw = app
        .state::<DesktopState>()
        .config
        .read()
        .ok()
        .and_then(|cfg| cfg.default_proxy_url.clone());

    let app_for_exit = app.clone();
    let mut builder = app
        .updater_builder()
        .timeout(UPDATER_REQUEST_TIMEOUT)
        .on_before_exit(move || {
            tracing::info!("updater launching Windows NSIS installer; shutting down Firefly servers");
            let desktop = app_for_exit.state::<DesktopState>();
            desktop.quitting.store(true, Ordering::SeqCst);
            desktop.shutdown_servers();
        });

    if let Some(proxy_url) = parse_proxy_url(proxy_raw.as_deref()) {
        tracing::debug!(proxy = %proxy_url, "app updater using configured default_proxy_url");
        builder = builder.proxy(proxy_url);
    }

    builder.build()
}

/// Checks GitHub Releases (`latest.json`) for a newer Firefly version.
/// Deduplicated via `AppUpdaterState.op_lock` so overlapping triggers never double-fetch.
pub async fn check_for_update_inner(app: &AppHandle) -> AppUpdateSnapshot {
    let updater_state = app.state::<AppUpdaterState>();
    let _guard = match updater_state.op_lock.try_lock() {
        Ok(guard) => guard,
        Err(_) => return updater_state.snapshot(),
    };

    if updater_state.snapshot().is_busy() {
        return updater_state.snapshot();
    }

    updater_state.mark_checking();
    let checked_at = Utc::now().to_rfc3339();

    let updater = match build_updater(app) {
        Ok(u) => u,
        Err(err) => {
            tracing::warn!(error = %err, "failed to initialize Tauri updater");
            return updater_state.mark_error(err.to_string(), Some(checked_at));
        }
    };

    match updater.check().await {
        Ok(Some(update)) => {
            let version = update.version.clone();
            let release_notes = update
                .body
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            let release_date = extract_release_date(&update);
            updater_state.set_pending(Some(update));
            tracing::info!(latest_version = %version, "new Firefly desktop update available");
            updater_state.mark_available(version, release_notes, release_date, checked_at)
        }
        Ok(None) => {
            tracing::debug!("Firefly desktop is up to date");
            updater_state.mark_up_to_date(checked_at)
        }
        Err(err) => {
            tracing::warn!(error = %err, "app update check failed");
            updater_state.mark_error(err.to_string(), Some(checked_at))
        }
    }
}

/// Spawns a silent update check shortly after desktop startup without blocking app boot.
pub fn spawn_startup_update_check(app_handle: AppHandle, shutdown: CancellationToken) {
    tauri::async_runtime::spawn(async move {
        tokio::select! {
            _ = shutdown.cancelled() => return,
            _ = tokio::time::sleep(STARTUP_CHECK_DELAY) => {}
        }
        let _ = check_for_update_inner(&app_handle).await;
    });
}

/// Returns the latest cached update status snapshot (survives WebView destroy/recreate).
#[tauri::command]
pub fn get_app_update_state(state: tauri::State<'_, AppUpdaterState>) -> AppUpdateSnapshot {
    state.snapshot()
}

/// Triggers an on-demand update check and returns the updated snapshot.
#[tauri::command]
pub async fn check_app_update(app: AppHandle) -> AppUpdateSnapshot {
    check_for_update_inner(&app).await
}

/// Starts downloading and installing the pending update in the background and returns
/// immediately with the `downloading` snapshot so the UI can render live progress.
#[tauri::command]
pub async fn install_app_update(app: AppHandle) -> Result<AppUpdateSnapshot, String> {
    let updater_state = app.state::<AppUpdaterState>();
    let current = updater_state.snapshot();
    if matches!(
        current.status,
        AppUpdateStatus::Downloading | AppUpdateStatus::Installing
    ) {
        return Ok(current);
    }

    let update = match updater_state.take_pending() {
        Some(pending) => pending,
        None => {
            // Re-check once in case the user triggered install after a previous error or reload.
            let checked = check_for_update_inner(&app).await;
            if checked.status != AppUpdateStatus::Available {
                return Err(checked
                    .error
                    .unwrap_or_else(|| "当前没有可安装的新版本".to_string()));
            }
            updater_state
                .take_pending()
                .ok_or_else(|| "当前没有可安装的新版本".to_string())?
        }
    };

    let downloading_snapshot = updater_state.mark_downloading();
    let app_handle = app.clone();

    tauri::async_runtime::spawn(async move {
        let state = app_handle.state::<AppUpdaterState>();
        let _guard = state.op_lock.lock().await;

        let app_for_chunk = app_handle.clone();
        let app_for_finish = app_handle.clone();

        let result = update
            .download_and_install(
                move |chunk_length, content_length| {
                    app_for_chunk
                        .state::<AppUpdaterState>()
                        .record_download_chunk(chunk_length, content_length);
                },
                move || {
                    app_for_finish.state::<AppUpdaterState>().mark_installing();
                },
            )
            .await;

        match result {
            Ok(()) => {
                // On Windows, `download_and_install` launches the NSIS installer and exits the
                // process inside `install_inner`. On other platforms, restart after installation.
                tracing::info!("update installed successfully; restarting Firefly");
                app_handle.restart();
            }
            Err(err) => {
                tracing::error!(error = %err, "failed to download or install app update");
                // Restore pending update so the user can retry immediately without re-checking.
                state.set_pending(Some(update));
                state.mark_error(err.to_string(), None);
            }
        }
    });

    Ok(downloading_snapshot)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snapshot_serializes_expected_camel_case_fields_and_snake_case_status() {
        let mut snap = AppUpdateSnapshot::initial("0.1.0");
        snap.status = AppUpdateStatus::UpToDate;
        snap.latest_version = Some("0.2.0".to_string());
        snap.release_notes = Some("Bug fixes".to_string());
        snap.release_date = Some("2026-12-18T00:00:00Z".to_string());
        snap.checked_at = Some("2026-12-18T12:00:00Z".to_string());
        snap.downloaded_bytes = 1024;
        snap.total_bytes = Some(4096);
        snap.tray_check_seq = 2;

        let json = serde_json::to_value(&snap).expect("serialize snapshot");
        assert_eq!(json["status"], "up_to_date");
        assert_eq!(json["currentVersion"], "0.1.0");
        assert_eq!(json["latestVersion"], "0.2.0");
        assert_eq!(json["releaseNotes"], "Bug fixes");
        assert_eq!(json["releaseDate"], "2026-12-18T00:00:00Z");
        assert_eq!(json["checkedAt"], "2026-12-18T12:00:00Z");
        assert_eq!(json["downloadedBytes"], 1024);
        assert_eq!(json["totalBytes"], 4096);
        assert_eq!(json["trayCheckSeq"], 2);
        assert!(json["error"].is_null());
    }

    #[test]
    fn parse_proxy_url_handles_empty_valid_and_invalid_values() {
        assert_eq!(parse_proxy_url(None), None);
        assert_eq!(parse_proxy_url(Some("")), None);
        assert_eq!(parse_proxy_url(Some("   ")), None);
        assert_eq!(
            parse_proxy_url(Some(" http://127.0.0.1:7890 "))
                .map(|u| u.as_str().to_string()),
            Some("http://127.0.0.1:7890/".to_string())
        );
        assert_eq!(
            parse_proxy_url(Some("socks5://127.0.0.1:1080"))
                .map(|u| u.as_str().to_string()),
            Some("socks5://127.0.0.1:1080".to_string())
        );
        assert_eq!(parse_proxy_url(Some("not a valid url")), None);
    }

    #[test]
    fn state_transitions_and_download_progress_accumulate_correctly() {
        let state = AppUpdaterState::with_version("0.1.0");
        assert_eq!(state.snapshot().status, AppUpdateStatus::Idle);
        assert_eq!(state.bump_tray_check_seq(), 1);
        assert_eq!(state.bump_tray_check_seq(), 2);

        let checking = state.mark_checking();
        assert_eq!(checking.status, AppUpdateStatus::Checking);
        assert!(checking.is_busy());

        let available = state.mark_available(
            "0.2.0".to_string(),
            Some("Release notes".to_string()),
            Some("2026-12-18T00:00:00Z".to_string()),
            "2026-12-18T01:00:00Z".to_string(),
        );
        assert_eq!(available.status, AppUpdateStatus::Available);
        assert_eq!(available.latest_version.as_deref(), Some("0.2.0"));
        assert_eq!(available.tray_check_seq, 2);

        state.mark_downloading();
        state.record_download_chunk(512, Some(2048));
        state.record_download_chunk(1024, Some(2048));
        let progress = state.snapshot();
        assert_eq!(progress.status, AppUpdateStatus::Downloading);
        assert_eq!(progress.downloaded_bytes, 1536);
        assert_eq!(progress.total_bytes, Some(2048));

        let installing = state.mark_installing();
        assert_eq!(installing.status, AppUpdateStatus::Installing);
        assert!(installing.is_busy());

        let errored = state.mark_error("network timeout".to_string(), None);
        assert_eq!(errored.status, AppUpdateStatus::Error);
        assert_eq!(errored.error.as_deref(), Some("network timeout"));
        assert_eq!(errored.latest_version.as_deref(), Some("0.2.0"));
    }
}
