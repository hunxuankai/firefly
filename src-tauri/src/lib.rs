//! Firefly (萤火) Tauri 2 desktop shell with embedded Rust proxy engine,
//! system tray integration, and true destroy-on-close lightweight mode.

mod updater;

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use anyhow::Context as _;
use firefly_core::config::{AppConfig, ConfigStore, RuntimeInfo, default_data_dir};
use firefly_core::db::Database;
use firefly_core::live::{LiveEvent, LiveStateManager, LiveStatusSnapshot};
use firefly_core::proxy::SiteClientPool;
use firefly_core::{ServerBundle, start_servers};
use firefly_plugins::PluginManager;
use firefly_plugins::bridge::BridgeDeps;
use serde::Serialize;
use tauri::image::Image;
use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Manager, RunEvent, WebviewUrl, WebviewWindowBuilder, WindowEvent};
use tokio::sync::broadcast::error::RecvError;

const MAIN_WINDOW_LABEL: &str = "main";
const TRAY_ID: &str = "firefly-tray";
const WINDOW_TITLE: &str = "Firefly · 萤火";
const WINDOW_WIDTH: f64 = 1220.0;
const WINDOW_HEIGHT: f64 = 800.0;
const WINDOW_MIN_WIDTH: f64 = 960.0;
const WINDOW_MIN_HEIGHT: f64 = 640.0;

const LOG_PRUNE_INTERVAL: Duration = Duration::from_secs(6 * 60 * 60);
const ACTIVE_TOOLTIP_REFRESH_INTERVAL: Duration = Duration::from_secs(2);
const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(3);
const MAX_REASON_CHARS: usize = 40;

const TRAY_ICON_NORMAL_PNG: &[u8] = include_bytes!("../icons/tray.png");
const TRAY_ICON_RETRYING_PNG: &[u8] = include_bytes!("../icons/tray-retrying.png");

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TrayVisualState {
    Normal,
    Retrying,
}

fn tray_visual_state(snapshot: &LiveStatusSnapshot) -> TrayVisualState {
    if snapshot.retrying_count > 0 {
        TrayVisualState::Retrying
    } else {
        TrayVisualState::Normal
    }
}

fn load_tray_icon(state: TrayVisualState) -> tauri::Result<Image<'static>> {
    let bytes = match state {
        TrayVisualState::Normal => TRAY_ICON_NORMAL_PNG,
        TrayVisualState::Retrying => TRAY_ICON_RETRYING_PNG,
    };
    Image::from_bytes(bytes)
}

/// Runtime discovery payload returned to the React UI via `get_runtime_info`.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RuntimeInfoPayload {
    pub proxy_host: String,
    pub proxy_port: u16,
    pub control_port: u16,
    pub token: String,
    pub pid: u32,
    pub started_at: String,
}

impl From<&RuntimeInfo> for RuntimeInfoPayload {
    fn from(info: &RuntimeInfo) -> Self {
        Self {
            proxy_host: info.proxy_host.clone(),
            proxy_port: info.proxy_port,
            control_port: info.control_port,
            token: info.token.clone(),
            pid: info.pid,
            started_at: info.started_at.clone(),
        }
    }
}

/// Shared desktop application state managed by Tauri.
pub struct DesktopState {
    runtime_info: RuntimeInfo,
    data_dir: PathBuf,
    config_store: Arc<ConfigStore>,
    pub(crate) config: Arc<RwLock<AppConfig>>,
    clients: Arc<SiteClientPool>,
    plugins: PluginManager,
    live: LiveStateManager,
    pub(crate) quitting: Arc<AtomicBool>,
    server_bundle: Mutex<Option<ServerBundle>>,
}

impl DesktopState {
    /// Gracefully shuts down the embedded proxy & Control API servers and removes `runtime.json`.
    /// Safe to invoke multiple times (subsequent calls are no-ops) and from either sync main
    /// threads or multi-threaded Tokio worker threads (such as updater `on_before_exit`).
    pub(crate) fn shutdown_servers(&self) {
        let bundle = self
            .server_bundle
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .take();

        if let Some(bundle) = bundle {
            tracing::info!("shutting down embedded Firefly proxy and Control API servers");
            let shutdown_token = bundle.shutdown.clone();
            let shutdown_fut = async move {
                if tokio::time::timeout(SHUTDOWN_TIMEOUT, bundle.shutdown())
                    .await
                    .is_err()
                {
                    tracing::warn!("timed out waiting for Firefly servers to shut down cleanly");
                }
            };
            match tokio::runtime::Handle::try_current() {
                Ok(handle)
                    if handle.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread =>
                {
                    tokio::task::block_in_place(|| handle.block_on(shutdown_fut));
                }
                Ok(_) => {
                    // Current-thread runtime fallback: signal cancellation immediately without nesting block_on.
                    shutdown_token.cancel();
                }
                Err(_) => {
                    tauri::async_runtime::block_on(shutdown_fut);
                }
            }
            RuntimeInfo::remove_from_dir(&self.data_dir);
            self.live.flush_status_file();
        }
    }

    /// Reloads `config.json`, invalidates upstream HTTP client caches, and reloads all plugins.
    async fn reload_config_and_plugins(&self) -> anyhow::Result<(usize, usize)> {
        let store = self.config_store.clone();
        let config_lock = self.config.clone();
        let sites_count = tokio::task::spawn_blocking(move || -> anyhow::Result<usize> {
            let reloaded = store
                .load_or_default()
                .context("failed to reload config.json")?;
            let count = reloaded.sites.len();
            let mut guard = config_lock
                .write()
                .unwrap_or_else(|poison| poison.into_inner());
            *guard = reloaded;
            Ok(count)
        })
        .await
        .context("config reload task panicked")??;

        self.clients.invalidate_all();

        let plugins = self.plugins.clone();
        let plugins_count = tokio::task::spawn_blocking(move || -> anyhow::Result<usize> {
            plugins.reload_all()?;
            Ok(plugins.list_plugins().len())
        })
        .await
        .context("plugin reload task panicked")??;

        Ok((sites_count, plugins_count))
    }
}

/// Exposes local Control API & proxy connection details to the WebView frontend.
#[tauri::command]
fn get_runtime_info(state: tauri::State<'_, DesktopState>) -> RuntimeInfoPayload {
    RuntimeInfoPayload::from(&state.runtime_info)
}

/// Shows and focuses the existing `"main"` window, or recreates it on demand if it was
/// destroyed in lightweight tray mode.
fn open_or_focus_main_window(app: &AppHandle) {
    if let Some(window) = app.get_webview_window(MAIN_WINDOW_LABEL) {
        let _ = window.unminimize();
        let _ = window.show();
        let _ = window.set_focus();
        return;
    }

    tracing::info!("recreating main WebView window on demand");
    let make_builder = || {
        WebviewWindowBuilder::new(
            app,
            MAIN_WINDOW_LABEL,
            WebviewUrl::App("index.html".into()),
        )
        .title(WINDOW_TITLE)
        .inner_size(WINDOW_WIDTH, WINDOW_HEIGHT)
        .min_inner_size(WINDOW_MIN_WIDTH, WINDOW_MIN_HEIGHT)
        .resizable(true)
        .center()
    };

    let builder = match app.default_window_icon().cloned() {
        Some(icon) => match make_builder().icon(icon) {
            Ok(with_icon) => with_icon,
            Err(err) => {
                tracing::warn!(error = %err, "failed to set default icon on recreated main window");
                make_builder()
            }
        },
        None => make_builder(),
    };

    match builder.build() {
        Ok(window) => {
            let _ = window.show();
            let _ = window.set_focus();
        }
        Err(err) => {
            if let Some(window) = app.get_webview_window(MAIN_WINDOW_LABEL) {
                let _ = window.unminimize();
                let _ = window.show();
                let _ = window.set_focus();
            } else {
                tracing::error!(error = %err, "failed to recreate main WebView window");
            }
        }
    }
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    let mut chars = text.chars();
    let truncated: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{truncated}…")
    } else {
        truncated
    }
}

fn format_tray_tooltip(snapshot: &LiveStatusSnapshot, proxy_host: &str, proxy_port: u16) -> String {
    if snapshot.retrying_count > 0 {
        if let Some(req) = snapshot.requests.iter().find(|r| r.phase == "retrying") {
            let site = if !req.site_name.is_empty() {
                req.site_name.as_str()
            } else {
                req.site_id.as_str()
            };
            let reason = req
                .reason
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("retrying");
            let short_reason = truncate_chars(reason, MAX_REASON_CHARS);
            return format!(
                "{WINDOW_TITLE}\n重试中 {} 个请求 · {} 第 {} 次尝试 ({})",
                snapshot.retrying_count, site, req.attempt, short_reason
            );
        }
        return format!(
            "{WINDOW_TITLE}\n重试中 {} 个请求",
            snapshot.retrying_count
        );
    }

    if snapshot.active_count > 0 {
        return format!("{WINDOW_TITLE}\n活跃请求: {}", snapshot.active_count);
    }

    let host = if proxy_host.trim().is_empty() {
        "127.0.0.1"
    } else {
        proxy_host.trim()
    };
    format!("{WINDOW_TITLE}\n运行中 · http://{host}:{proxy_port}")
}

fn setup_tray(app: &tauri::App, runtime_info: &RuntimeInfo) -> tauri::Result<String> {
    let open_item = MenuItem::with_id(app, "open", "打开控制台", true, None::<&str>)?;
    let status_text = format!(
        "代理运行中 · {}:{}",
        runtime_info.proxy_host, runtime_info.proxy_port
    );
    let status_item = MenuItem::with_id(app, "status", status_text, false, None::<&str>)?;
    let sep1 = PredefinedMenuItem::separator(app)?;
    let reload_item = MenuItem::with_id(app, "reload", "重载配置与插件", true, None::<&str>)?;
    let check_update_item = MenuItem::with_id(app, "check_update", "检查更新", true, None::<&str>)?;
    let sep2 = PredefinedMenuItem::separator(app)?;
    let quit_item = MenuItem::with_id(app, "quit", "退出 Firefly", true, None::<&str>)?;

    let menu = Menu::with_items(
        app,
        &[
            &open_item,
            &status_item,
            &sep1,
            &reload_item,
            &check_update_item,
            &sep2,
            &quit_item,
        ],
    )?;

    let icon = load_tray_icon(TrayVisualState::Normal)?;
    let initial_tooltip = format_tray_tooltip(
        &LiveStatusSnapshot {
            updated_at: String::new(),
            active_count: 0,
            retrying_count: 0,
            requests: Vec::new(),
        },
        &runtime_info.proxy_host,
        runtime_info.proxy_port,
    );

    TrayIconBuilder::with_id(TRAY_ID)
        .icon(icon)
        .tooltip(&initial_tooltip)
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_menu_event(|app, event| match event.id().as_ref() {
            "open" => open_or_focus_main_window(app),
            "reload" => {
                let app_handle = app.clone();
                tauri::async_runtime::spawn(async move {
                    let state = app_handle.state::<DesktopState>();
                    match state.reload_config_and_plugins().await {
                        Ok((sites_count, plugins_count)) => {
                            tracing::info!(
                                sites_count,
                                plugins_count,
                                "reloaded config and plugins from tray menu"
                            );
                        }
                        Err(err) => {
                            tracing::error!(
                                error = %err,
                                "failed to reload config and plugins from tray menu"
                            );
                        }
                    }
                });
            }
            "check_update" => {
                app.state::<updater::AppUpdaterState>().bump_tray_check_seq();
                open_or_focus_main_window(app);
                let app_handle = app.clone();
                tauri::async_runtime::spawn(async move {
                    let _ = updater::check_for_update_inner(&app_handle).await;
                });
            }
            "quit" => {
                let state = app.state::<DesktopState>();
                state.quitting.store(true, Ordering::SeqCst);
                state.shutdown_servers();
                app.exit(0);
            }
            _ => {}
        })
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                open_or_focus_main_window(tray.app_handle());
            }
        })
        .build(app)?;

    Ok(initial_tooltip)
}

/// Spawns an event-driven tray tooltip & icon updater that uses zero polling CPU when idle
/// and refreshes every 2s only while active/retrying requests exist.
fn spawn_tray_tooltip_task(
    app_handle: AppHandle,
    live: LiveStateManager,
    proxy_host: String,
    proxy_port: u16,
    initial_tooltip: String,
    shutdown: tokio_util::sync::CancellationToken,
) {
    tauri::async_runtime::spawn(async move {
        let mut rx = live.subscribe();
        let initial = live.status_snapshot();
        let mut has_active = initial.active_count > 0;
        let mut last_tooltip = initial_tooltip;
        let mut last_visual_state = TrayVisualState::Normal;

        let normal_icon = match load_tray_icon(TrayVisualState::Normal) {
            Ok(icon) => Some(icon),
            Err(err) => {
                tracing::warn!(error = %err, "failed to pre-decode normal tray icon");
                None
            }
        };
        let retrying_icon = match load_tray_icon(TrayVisualState::Retrying) {
            Ok(icon) => Some(icon),
            Err(err) => {
                tracing::warn!(error = %err, "failed to pre-decode retrying tray icon");
                None
            }
        };

        let update_tray = |snapshot: &LiveStatusSnapshot,
                           last_tip: &mut String,
                           last_state: &mut TrayVisualState| {
            let next_tip = format_tray_tooltip(snapshot, &proxy_host, proxy_port);
            let next_state = tray_visual_state(snapshot);
            if *last_tip == next_tip && *last_state == next_state {
                return;
            }
            if let Some(tray) = app_handle.tray_by_id(TRAY_ID) {
                if *last_tip != next_tip {
                    match tray.set_tooltip(Some(next_tip.as_str())) {
                        Ok(()) => *last_tip = next_tip,
                        Err(err) => tracing::debug!(error = %err, "failed to update tray tooltip"),
                    }
                }
                if *last_state != next_state {
                    let icon = match next_state {
                        TrayVisualState::Normal => normal_icon.as_ref(),
                        TrayVisualState::Retrying => retrying_icon.as_ref(),
                    };
                    if let Some(icon) = icon {
                        let borrowed = Image::new(icon.rgba(), icon.width(), icon.height());
                        match tray.set_icon(Some(borrowed)) {
                            Ok(()) => *last_state = next_state,
                            Err(err) => {
                                tracing::debug!(error = %err, "failed to update tray icon");
                            }
                        }
                    }
                }
            }
        };

        update_tray(&initial, &mut last_tooltip, &mut last_visual_state);

        loop {
            if !has_active {
                // Idle: block strictly on live broadcast events — zero timers, zero polling CPU.
                tokio::select! {
                    _ = shutdown.cancelled() => break,
                    event = rx.recv() => {
                        match event {
                            Ok(LiveEvent::PluginUpdateCheck { .. }) => continue,
                            Ok(_) | Err(RecvError::Lagged(_)) => {
                                let snapshot = live.status_snapshot();
                                has_active = snapshot.active_count > 0;
                                update_tray(&snapshot, &mut last_tooltip, &mut last_visual_state);
                            }
                            Err(RecvError::Closed) => break,
                        }
                    }
                }
            } else {
                // Active/retrying: react immediately to transitions and refresh at most every 2s.
                tokio::select! {
                    _ = shutdown.cancelled() => break,
                    event = rx.recv() => {
                        match event {
                            Ok(LiveEvent::PluginUpdateCheck { .. }) => continue,
                            Ok(_) | Err(RecvError::Lagged(_)) => {
                                let snapshot = live.status_snapshot();
                                has_active = snapshot.active_count > 0;
                                update_tray(&snapshot, &mut last_tooltip, &mut last_visual_state);
                            }
                            Err(RecvError::Closed) => break,
                        }
                    }
                    _ = tokio::time::sleep(ACTIVE_TOOLTIP_REFRESH_INTERVAL) => {
                        let snapshot = live.status_snapshot();
                        has_active = snapshot.active_count > 0;
                        update_tray(&snapshot, &mut last_tooltip, &mut last_visual_state);
                    }
                }
            }
        }
    });
}

fn spawn_log_prune_task(
    db: Database,
    config: Arc<RwLock<AppConfig>>,
    shutdown: tokio_util::sync::CancellationToken,
) {
    tauri::async_runtime::spawn(async move {
        let mut interval = tokio::time::interval(LOG_PRUNE_INTERVAL);
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                _ = shutdown.cancelled() => break,
                _ = interval.tick() => {
                    let (retention_days, max_rows) = {
                        let guard = config.read().unwrap_or_else(|p| p.into_inner());
                        (guard.log_retention_days, guard.log_max_rows)
                    };
                    let db_for_prune = db.clone();
                    match tokio::task::spawn_blocking(move || {
                        db_for_prune.prune_logs(retention_days, max_rows)
                    })
                    .await
                    {
                        Ok(Ok(pruned)) if pruned > 0 => {
                            tracing::info!(
                                pruned,
                                retention_days,
                                max_rows,
                                "pruned old SQLite request logs"
                            );
                        }
                        Ok(Ok(_)) => {}
                        Ok(Err(err)) => {
                            tracing::warn!(error = %err, "background SQLite log pruning failed");
                        }
                        Err(err) => {
                            tracing::warn!(error = %err, "background SQLite log pruning task panicked");
                        }
                    }
                }
            }
        }
    });
}

/// Entrypoint for the Firefly Tauri 2 desktop application.
#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let env_filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
    let _ = tracing_subscriber::fmt()
        .with_env_filter(env_filter)
        .with_ansi(false)
        .try_init();

    let app = tauri::Builder::default()
        .plugin(tauri_plugin_updater::Builder::new().build())
        .invoke_handler(tauri::generate_handler![
            get_runtime_info,
            updater::get_app_update_state,
            updater::check_app_update,
            updater::install_app_update,
        ])
        .setup(|app| {
            let data_dir = default_data_dir();
            fs::create_dir_all(&data_dir).with_context(|| {
                format!("failed to create Firefly data directory {}", data_dir.display())
            })?;

            let config_store = Arc::new(ConfigStore::new(data_dir.clone()));
            let cfg = config_store.load_or_default()?;
            let global_proxy = cfg.default_proxy_url.clone();
            let config = Arc::new(RwLock::new(cfg));

            let db = Database::open(&data_dir.join("data.db"))?;
            let live = LiveStateManager::new(Some(data_dir.join("live-status.json")));
            let clients = Arc::new(SiteClientPool::new());
            let deps = BridgeDeps::new(db.clone(), live.clone(), clients.clone(), global_proxy);

            let plugins_dir = data_dir.join("plugins");
            fs::create_dir_all(&plugins_dir).with_context(|| {
                format!("failed to create plugins directory {}", plugins_dir.display())
            })?;

            // Boot QuickJS plugin manager + proxy & Control API before the WebView opens
            // so `get_runtime_info` is immediately available on first paint.
            let (plugins, bundle) = tauri::async_runtime::block_on(async {
                let manager = PluginManager::new(plugins_dir, config.clone(), deps).await?;
                let bundle = start_servers(
                    config_store.clone(),
                    config.clone(),
                    clients.clone(),
                    db.clone(),
                    live.clone(),
                    Arc::new(manager.clone()),
                    Arc::new(manager.clone()),
                )
                .await?;
                anyhow::Ok((manager, bundle))
            })?;

            let runtime_info = bundle.runtime_info.clone();
            let shutdown_token = bundle.shutdown.clone();

            tracing::info!(
                proxy = %bundle.proxy_addr,
                control = %bundle.control_addr,
                plugins = plugins.list_plugins().len(),
                "Firefly desktop engine started"
            );

            spawn_log_prune_task(db, config.clone(), shutdown_token.clone());

            let initial_tooltip = setup_tray(app, &runtime_info)?;
            spawn_tray_tooltip_task(
                app.handle().clone(),
                live.clone(),
                runtime_info.proxy_host.clone(),
                runtime_info.proxy_port,
                initial_tooltip,
                shutdown_token.clone(),
            );

            app.manage(updater::AppUpdaterState::new());
            app.manage(DesktopState {
                runtime_info,
                data_dir,
                config_store,
                config,
                clients,
                plugins,
                live,
                quitting: Arc::new(AtomicBool::new(false)),
                server_bundle: Mutex::new(Some(bundle)),
            });

            updater::spawn_startup_update_check(app.handle().clone(), shutdown_token);

            Ok(())
        })
        .on_window_event(|window, event| {
            if window.label() != MAIN_WINDOW_LABEL {
                return;
            }
            if let WindowEvent::CloseRequested { api, .. } = event {
                let state = window.state::<DesktopState>();
                if state.quitting.load(Ordering::SeqCst) {
                    return;
                }

                api.prevent_close();

                let lightweight = state
                    .config
                    .read()
                    .map(|cfg| cfg.lightweight_tray_mode)
                    .unwrap_or(true);

                if lightweight {
                    tracing::info!(
                        "lightweight tray mode enabled: destroying main WebView window to release RAM"
                    );
                    if let Err(err) = window.destroy() {
                        tracing::warn!(
                            error = %err,
                            "failed to destroy main window; falling back to hide"
                        );
                        let _ = window.hide();
                    }
                } else {
                    tracing::debug!("hiding main window to system tray");
                    let _ = window.hide();
                }
            }
        })
        .build(tauri::generate_context!())
        .expect("error while building Firefly desktop application");

    app.run(|app_handle, event| match event {
        RunEvent::ExitRequested { api, .. } => {
            let state = app_handle.state::<DesktopState>();
            if !state.quitting.load(Ordering::SeqCst) {
                api.prevent_exit();
            }
        }
        RunEvent::Exit => {
            let state = app_handle.state::<DesktopState>();
            state.shutdown_servers();
        }
        _ => {}
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use firefly_core::live::LiveRequest;
    use firefly_core::protocol::Protocol;

    #[test]
    fn runtime_info_payload_serializes_expected_camel_case_fields() {
        let info = RuntimeInfo {
            proxy_host: "127.0.0.1".to_string(),
            proxy_port: 17890,
            control_port: 17891,
            pid: 4242,
            token: "secret-token".to_string(),
            started_at: "2026-12-17T00:00:00Z".to_string(),
        };
        let json = serde_json::to_value(RuntimeInfoPayload::from(&info)).expect("serialize");
        assert_eq!(json["proxyHost"], "127.0.0.1");
        assert_eq!(json["proxyPort"], 17890);
        assert_eq!(json["controlPort"], 17891);
        assert_eq!(json["token"], "secret-token");
        assert_eq!(json["pid"], 4242);
        assert_eq!(json["startedAt"], "2026-12-17T00:00:00Z");
    }

    #[test]
    fn tray_tooltip_formats_idle_active_and_retrying_states() {
        let idle = LiveStatusSnapshot {
            updated_at: String::new(),
            active_count: 0,
            retrying_count: 0,
            requests: Vec::new(),
        };
        assert_eq!(
            format_tray_tooltip(&idle, "127.0.0.1", 17890),
            "Firefly · 萤火\n运行中 · http://127.0.0.1:17890"
        );

        let active_req = LiveRequest {
            request_id: "req-1".to_string(),
            site_id: "anyrouter".to_string(),
            site_name: "AnyRouter".to_string(),
            protocol: Protocol::Anthropic,
            path: "/v1/messages".to_string(),
            session_id: None,
            session_title: None,
            terminal_key: None,
            client_title: None,
            client_title_is_explicit: false,
            client_app: None,
            client_cwd: None,
            client_pid: None,
            task_started_at: None,
            phase: "streaming".to_string(),
            attempt: 1,
            retries: 0,
            retry_in_ms: None,
            next_retry_at: None,
            started_at: String::new(),
            elapsed_ms: 100,
            reason: None,
            rate_limit_kind: None,
            message: None,
        };
        let active = LiveStatusSnapshot {
            updated_at: String::new(),
            active_count: 2,
            retrying_count: 0,
            requests: vec![active_req.clone()],
        };
        assert_eq!(
            format_tray_tooltip(&active, "127.0.0.1", 17890),
            "Firefly · 萤火\n活跃请求: 2"
        );

        let mut retrying_req = active_req;
        retrying_req.phase = "retrying".to_string();
        retrying_req.attempt = 3;
        retrying_req.retries = 2;
        retrying_req.reason = Some("http_429".to_string());
        let retrying = LiveStatusSnapshot {
            updated_at: String::new(),
            active_count: 1,
            retrying_count: 1,
            requests: vec![retrying_req],
        };
        assert_eq!(
            format_tray_tooltip(&retrying, "127.0.0.1", 17890),
            "Firefly · 萤火\n重试中 1 个请求 · AnyRouter 第 3 次尝试 (http_429)"
        );
    }

    #[test]
    fn tray_visual_state_tracks_retrying_requests() {
        let idle = LiveStatusSnapshot {
            updated_at: String::new(),
            active_count: 0,
            retrying_count: 0,
            requests: Vec::new(),
        };
        assert_eq!(tray_visual_state(&idle), TrayVisualState::Normal);

        let streaming = LiveStatusSnapshot {
            updated_at: String::new(),
            active_count: 2,
            retrying_count: 0,
            requests: Vec::new(),
        };
        assert_eq!(tray_visual_state(&streaming), TrayVisualState::Normal);

        let retrying = LiveStatusSnapshot {
            updated_at: String::new(),
            active_count: 2,
            retrying_count: 1,
            requests: Vec::new(),
        };
        assert_eq!(tray_visual_state(&retrying), TrayVisualState::Retrying);
    }

    #[test]
    fn embedded_tray_icons_decode_as_64x64_rgba() {
        let normal = load_tray_icon(TrayVisualState::Normal).expect("decode normal tray icon");
        assert_eq!(normal.width(), 64);
        assert_eq!(normal.height(), 64);

        let retrying =
            load_tray_icon(TrayVisualState::Retrying).expect("decode retrying tray icon");
        assert_eq!(retrying.width(), 64);
        assert_eq!(retrying.height(), 64);
        assert_ne!(normal.rgba(), retrying.rgba());

        for (label, icon) in [("normal", &normal), ("retrying", &retrying)] {
            let rgba = icon.rgba();
            let width = icon.width() as usize;
            for (x, y) in [(0usize, 0usize), (63, 0), (0, 63), (63, 63)] {
                let alpha = rgba[(y * width + x) * 4 + 3];
                assert_eq!(
                    alpha, 0,
                    "{label} tray icon corner ({x}, {y}) should be transparent"
                );
            }
        }
    }
}
