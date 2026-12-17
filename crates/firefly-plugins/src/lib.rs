//! Firefly embedded QuickJS plugin runtime, host capabilities, and plugin distribution.

pub mod bridge;
pub mod builtin;
pub mod github;
pub mod manifest;
pub mod package;
pub mod protocols_js;
pub mod runtime;

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use std::time::Instant;

use anyhow::{Context, Result, anyhow};
use async_trait::async_trait;
use bytes::Bytes;
use firefly_core::config::{AppConfig, SiteConfig};
use firefly_core::control_api::{
    PluginAdmin, PluginDetailDto, PluginRepositoryDto, PluginSummaryDto, PluginUpdateStatusDto,
    PluginValidationDto, PoolMetricsDto, SdkExampleDto,
};
use firefly_core::db::UpdateCacheRow;
use firefly_core::hooks::{
    AttemptDecision, AttemptFailureInput, DEFAULT_HEARTBEAT_INTERVAL_MS,
    DEFAULT_UPSTREAM_IDLE_TIMEOUT_MS, DiagnosticsEnrichment, DiagnosticsInput, HookContextInfo,
    HookResult, PluginDispatcher, PluginExecutionRecord, RequestHookAction, RequestHookInput,
    ResponseBodyAction, ResponseHeadersAction, SseEventAction, SynthesizedSseEvent,
};
use firefly_core::protocol::detect_protocol;
use firefly_core::sse::SseFrame;
use serde_json::{Map, Value, json};

use crate::bridge::{BridgeDeps, HookBridgeState};
use crate::builtin::{
    SDK_TYPES_DTS, builtin_plugins, sdk_example as builtin_sdk_example,
    sdk_examples as builtin_sdk_examples, sdk_manifest_schema as builtin_sdk_manifest_schema,
    sdk_overview as builtin_sdk_overview,
};
use crate::github::{
    GitHubConfig, GitHubSourceSpec, PluginUpdateStatus, UpdateCoordinator, build_github_client,
    check_updates_async, fetch_plugin_from_github, spawn_background_update_check,
};
use crate::manifest::{LoadedPlugin, PluginManifest, PluginSource};
use crate::package::{
    MAX_UNCOMPRESSED_ZIP_BYTES, PluginSourceMetadata, inspect_zip_package,
    install_extracted_package, list_backups, pack_plugin_to_zip, read_source_metadata,
    resolve_rollback_backup, rollback_plugin as fs_rollback_plugin,
};
use crate::runtime::{DEFAULT_POOL_SIZE, PoolMetrics, QuickJsPool};

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Deep-merges two JSON values (`overlay` takes precedence over `base`).
pub fn deep_merge_json(base: &Value, overlay: &Value) -> Value {
    match (base, overlay) {
        (Value::Object(base_map), Value::Object(overlay_map)) => {
            let mut merged = base_map.clone();
            for (k, v) in overlay_map {
                if let Some(existing) = merged.get(k) {
                    merged.insert(k.clone(), deep_merge_json(existing, v));
                } else {
                    merged.insert(k.clone(), v.clone());
                }
            }
            Value::Object(merged)
        }
        (_, Value::Null) => base.clone(),
        (_, other) => other.clone(),
    }
}

/// Manages loaded plugins, directory hot-reload, QuickJS pool dispatch, and [`PluginDispatcher`].
#[derive(Clone)]
pub struct PluginManager {
    plugins: Arc<RwLock<HashMap<String, LoadedPlugin>>>,
    pool: Arc<QuickJsPool>,
    config: Arc<RwLock<AppConfig>>,
    deps: BridgeDeps,
    plugins_dir: PathBuf,
    backups_dir: PathBuf,
    github_config: Arc<RwLock<GitHubConfig>>,
    update_coordinator: UpdateCoordinator,
    install_lock: Arc<tokio::sync::Mutex<()>>,
}

fn default_backups_dir(plugins_dir: &Path) -> PathBuf {
    plugins_dir
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
        .join("plugin-backups")
}

impl PluginManager {
    /// Creates a [`PluginManager`] with a default [`QuickJsPool`] (size 2), loads embedded built-ins,
    /// and scans `plugins_dir` for user plugins (which override built-ins by ID).
    pub async fn new(
        plugins_dir: PathBuf,
        config: Arc<RwLock<AppConfig>>,
        deps: BridgeDeps,
    ) -> Result<Self> {
        let pool = Arc::new(QuickJsPool::new(DEFAULT_POOL_SIZE).await?);
        Self::with_pool(plugins_dir, config, deps, pool).await
    }

    /// Creates a [`PluginManager`] backed by a caller-provided [`QuickJsPool`].
    pub async fn with_pool(
        plugins_dir: PathBuf,
        config: Arc<RwLock<AppConfig>>,
        deps: BridgeDeps,
        pool: Arc<QuickJsPool>,
    ) -> Result<Self> {
        let backups_dir = default_backups_dir(&plugins_dir);
        let manager = Self {
            plugins: Arc::new(RwLock::new(HashMap::new())),
            pool,
            config,
            deps,
            plugins_dir,
            backups_dir,
            github_config: Arc::new(RwLock::new(GitHubConfig::default())),
            update_coordinator: UpdateCoordinator::default(),
            install_lock: Arc::new(tokio::sync::Mutex::new(())),
        };
        let manager_for_reload = manager.clone();
        tokio::task::spawn_blocking(move || manager_for_reload.reload_all())
            .await
            .context("initial plugin reload task failed")??;
        Ok(manager)
    }

    /// Returns the filesystem directory scanned for user-installed plugins.
    pub fn plugins_dir(&self) -> &Path {
        &self.plugins_dir
    }

    /// Returns the filesystem directory where historical plugin backups are stored.
    pub fn backups_dir(&self) -> &Path {
        &self.backups_dir
    }

    /// Overrides the plugin backups directory (defaults to `<data_dir>/plugin-backups`).
    pub fn with_backups_dir(mut self, backups_dir: PathBuf) -> Self {
        self.backups_dir = backups_dir;
        self
    }

    /// Configures custom GitHub API/raw base URLs, timeouts, token, or proxy (builder style).
    pub fn with_github_config(self, cfg: GitHubConfig) -> Self {
        self.set_github_config(cfg);
        self
    }

    /// Replaces the active [`GitHubConfig`] (useful for tests and runtime reconfiguration).
    pub fn set_github_config(&self, cfg: GitHubConfig) {
        let mut guard = self
            .github_config
            .write()
            .unwrap_or_else(|poison| poison.into_inner());
        *guard = cfg;
    }

    /// Resolves the effective [`GitHubConfig`], falling back to [`AppConfig::github_token`] and
    /// [`AppConfig::default_proxy_url`] when not explicitly overridden.
    pub fn github_config(&self) -> GitHubConfig {
        let mut gh_cfg = self
            .github_config
            .read()
            .unwrap_or_else(|poison| poison.into_inner())
            .clone();
        if let Ok(app_cfg) = self.config.read() {
            if gh_cfg.token.is_none() {
                gh_cfg.token = app_cfg
                    .github_token
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);
            }
            if gh_cfg.proxy_url.is_none() {
                gh_cfg.proxy_url = app_cfg
                    .default_proxy_url
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);
            }
        }
        gh_cfg
    }

    /// Returns a reference to the shared host bridge dependencies.
    pub fn deps(&self) -> &BridgeDeps {
        &self.deps
    }

    /// Lists all currently loaded plugins sorted by plugin ID.
    pub fn list_plugins(&self) -> Vec<LoadedPlugin> {
        let guard = self
            .plugins
            .read()
            .unwrap_or_else(|poison| poison.into_inner());
        let mut list: Vec<LoadedPlugin> = guard.values().cloned().collect();
        list.sort_by(|a, b| a.manifest.id.cmp(&b.manifest.id));
        list
    }

    /// Fetches a loaded plugin by ID.
    pub fn get_plugin(&self, id: &str) -> Option<LoadedPlugin> {
        let guard = self
            .plugins
            .read()
            .unwrap_or_else(|poison| poison.into_inner());
        guard.get(id).cloned()
    }

    /// Registers or replaces a plugin directly in memory (useful for tests and programmatic embeds).
    pub fn register_in_memory_plugin(&self, plugin: LoadedPlugin) {
        let mut guard = self
            .plugins
            .write()
            .unwrap_or_else(|poison| poison.into_inner());
        guard.insert(plugin.manifest.id.clone(), plugin);
    }

    /// Reloads all built-in plugins and scans `plugins_dir` for user overrides and local plugins.
    pub fn reload_all(&self) -> Result<()> {
        let mut loaded: HashMap<String, LoadedPlugin> = HashMap::new();
        let mut builtin_ids: HashSet<String> = HashSet::new();

        for builtin in builtin_plugins() {
            builtin_ids.insert(builtin.manifest.id.clone());
            loaded.insert(builtin.manifest.id.clone(), builtin);
        }

        if self.plugins_dir.exists() {
            let entries = fs::read_dir(&self.plugins_dir).with_context(|| {
                format!(
                    "failed to read plugins directory {}",
                    self.plugins_dir.display()
                )
            })?;

            for entry in entries {
                let Ok(entry) = entry else {
                    continue;
                };
                let path = entry.path();
                if !path.is_dir() {
                    continue;
                }
                if path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with('.'))
                {
                    continue;
                }
                match load_plugin_from_dir(&path, &builtin_ids) {
                    Ok(plugin) => {
                        loaded.insert(plugin.manifest.id.clone(), plugin);
                    }
                    Err(err) => {
                        tracing::warn!(
                            dir = %path.display(),
                            error = %err,
                            "skipping invalid plugin directory during reload_all"
                        );
                    }
                }
            }
        }

        let mut guard = self
            .plugins
            .write()
            .unwrap_or_else(|poison| poison.into_inner());
        *guard = loaded;
        Ok(())
    }

    /// Reloads a single plugin by ID from `plugins_dir/<id>` (falling back to built-in if removed).
    pub fn reload_plugin(&self, id: &str) -> Result<()> {
        if !manifest::is_valid_plugin_id(id) {
            return Err(anyhow!(
                "invalid plugin id '{id}': must match ^[a-z0-9][a-z0-9-]{{0,63}}$"
            ));
        }

        let builtin_map: HashMap<String, LoadedPlugin> = builtin_plugins()
            .into_iter()
            .map(|p| (p.manifest.id.clone(), p))
            .collect();
        let builtin_ids: HashSet<String> = builtin_map.keys().cloned().collect();

        let dir = self.plugins_dir.join(id);
        let updated = if dir.is_dir() {
            let plugin = load_plugin_from_dir(&dir, &builtin_ids)?;
            if plugin.manifest.id != id {
                return Err(anyhow!(
                    "plugin directory '{}' contains manifest with mismatched id '{}'",
                    id,
                    plugin.manifest.id
                ));
            }
            Some(plugin)
        } else {
            builtin_map.get(id).cloned()
        };

        let mut guard = self
            .plugins
            .write()
            .unwrap_or_else(|poison| poison.into_inner());
        match updated {
            Some(plugin) => {
                guard.insert(id.to_string(), plugin);
                Ok(())
            }
            None => {
                guard.remove(id);
                Err(anyhow!("plugin '{id}' not found in plugins_dir or built-ins"))
            }
        }
    }

    /// Returns a snapshot of QuickJS worker pool metrics.
    pub fn pool_metrics(&self) -> PoolMetrics {
        self.pool.metrics()
    }

    /// Validates both the manifest schema and JS code loadability inside QuickJS.
    pub async fn validate_plugin_source(
        &self,
        manifest: &PluginManifest,
        code: &str,
    ) -> Result<()> {
        manifest.validate(VERSION)?;
        self.pool.validate_plugin_code(&manifest.id, code).await
    }

    /// Exports a currently loaded plugin into a deterministic `.zip` archive with SHA-256 checksums.
    pub fn export_plugin_zip(&self, id: &str) -> Result<Vec<u8>> {
        let plugin = self
            .get_plugin(id)
            .ok_or_else(|| anyhow!("plugin '{id}' not found"))?;
        pack_plugin_to_zip(&plugin)
    }

    /// Validates, sandbox-tests in QuickJS, atomically installs, and hot-reloads a plugin `.zip`.
    ///
    /// When `overwrite` is `false`, rejects installation if a plugin (including a built-in plugin)
    /// with the same `manifest.id` is already loaded.
    pub async fn install_from_zip(
        &self,
        zip_bytes: &[u8],
        overwrite: bool,
    ) -> Result<LoadedPlugin> {
        self.install_from_zip_owned(zip_bytes.to_vec(), overwrite)
            .await
    }

    async fn install_from_zip_owned(
        &self,
        zip_bytes: Vec<u8>,
        overwrite: bool,
    ) -> Result<LoadedPlugin> {
        let pkg = tokio::task::spawn_blocking(move || inspect_zip_package(&zip_bytes, VERSION))
            .await
            .context("ZIP inspection task failed")??;
        let _install_guard = self.install_lock.lock().await;

        if !overwrite && self.get_plugin(&pkg.manifest.id).is_some() {
            return Err(anyhow!(
                "Plugin '{}' is already installed; pass overwrite=true or use update to replace it",
                pkg.manifest.id
            ));
        }

        self.validate_plugin_source(&pkg.manifest, &pkg.code).await?;

        let manager = self.clone();
        let plugin_id = pkg.manifest.id.clone();
        tokio::task::spawn_blocking(move || -> Result<LoadedPlugin> {
            let meta = PluginSourceMetadata::local(pkg.manifest.repository.clone());
            install_extracted_package(
                &manager.plugins_dir,
                &manager.backups_dir,
                &pkg,
                Some(&meta),
            )?;
            manager.reload_plugin(&plugin_id)?;
            manager.get_plugin(&plugin_id).ok_or_else(|| {
                anyhow!("plugin '{plugin_id}' failed to load after ZIP installation")
            })
        })
        .await
        .context("ZIP installation task failed")?
    }

    /// Fetches a plugin from GitHub over pure HTTPS, validates it in QuickJS, atomically installs
    /// it (creating a backup if overwriting), and hot-reloads it live.
    ///
    /// When `overwrite` is `false`, rejects installation if a plugin (including a built-in plugin)
    /// with the same `manifest.id` is already loaded.
    pub async fn install_from_github(
        &self,
        spec: &str,
        overwrite: bool,
    ) -> Result<LoadedPlugin> {
        let parsed = GitHubSourceSpec::parse(spec)?;
        let gh_cfg = self.github_config();
        let client = build_github_client(&gh_cfg, gh_cfg.download_timeout)?;
        let pkg = fetch_plugin_from_github(&client, &gh_cfg, &parsed, VERSION).await?;

        let _install_guard = self.install_lock.lock().await;

        let repo_meta = pkg
            .manifest
            .repository
            .clone()
            .or_else(|| Some(parsed.to_repository()));

        if let Some(existing) = self.get_plugin(&pkg.manifest.id) {
            if !overwrite {
                return Err(anyhow!(
                    "Plugin '{}' is already installed; pass overwrite=true or use update to replace it",
                    pkg.manifest.id
                ));
            }
            let incoming_repo = repo_meta
                .as_ref()
                .map(|r| r.repo.as_str())
                .unwrap_or(parsed.repo.as_str());
            if let Some(existing_repo) = existing.manifest.repository.as_ref()
                && !existing_repo.repo.eq_ignore_ascii_case(incoming_repo)
            {
                tracing::warn!(
                    plugin_id = %pkg.manifest.id,
                    existing_repo = %existing_repo.repo,
                    incoming_repo = %incoming_repo,
                    existing_source = ?existing.source,
                    "overwriting installed plugin with package from a different GitHub repository"
                );
            } else if existing.source == PluginSource::BuiltIn {
                tracing::warn!(
                    plugin_id = %pkg.manifest.id,
                    incoming_repo = %incoming_repo,
                    "overwriting built-in plugin with package installed from GitHub"
                );
            }
        }

        self.validate_plugin_source(&pkg.manifest, &pkg.code).await?;

        let manager = self.clone();
        let plugin_id = pkg.manifest.id.clone();
        tokio::task::spawn_blocking(move || -> Result<LoadedPlugin> {
            let meta = PluginSourceMetadata::github(repo_meta);
            install_extracted_package(
                &manager.plugins_dir,
                &manager.backups_dir,
                &pkg,
                Some(&meta),
            )?;
            manager.reload_plugin(&plugin_id)?;
            manager.get_plugin(&plugin_id).ok_or_else(|| {
                anyhow!("plugin '{plugin_id}' failed to load after GitHub installation")
            })
        })
        .await
        .context("GitHub installation task failed")?
    }

    /// Checks all GitHub-backed plugins for updates asynchronously (awaited directly).
    ///
    /// Respects SQLite debounce cache unless `force == true`.
    pub async fn check_updates(&self, force: bool) -> Vec<PluginUpdateStatus> {
        let plugins = self.list_plugins();
        let gh_cfg = self.github_config();
        check_updates_async(
            plugins,
            self.deps.db.clone(),
            self.deps.live.clone(),
            gh_cfg,
            force,
            &self.update_coordinator,
        )
        .await
    }

    /// Non-blocking update check for UI entry: immediately returns cached snapshot and spawns
    /// background checks that stream [`firefly_core::live::LiveEvent::PluginUpdateCheck`].
    ///
    /// Deduplicates in-flight checks per plugin and enforces a global concurrency cap across
    /// overlapping calls.
    pub fn trigger_background_update_check(&self, force: bool) -> Vec<PluginUpdateStatus> {
        let plugins = self.list_plugins();
        let gh_cfg = self.github_config();
        spawn_background_update_check(
            plugins,
            self.deps.db.clone(),
            self.deps.live.clone(),
            gh_cfg,
            force,
            &self.update_coordinator,
        )
    }

    /// Updates an installed or built-in plugin from its declared GitHub `manifest.repository`,
    /// atomically backing up the previous version and hot-reloading the updated plugin live.
    pub async fn update_plugin_from_github(&self, id: &str) -> Result<LoadedPlugin> {
        let existing = self
            .get_plugin(id)
            .ok_or_else(|| anyhow!("plugin '{id}' is not installed"))?;
        let repo = existing.manifest.repository.as_ref().ok_or_else(|| {
            anyhow!("plugin '{id}' does not declare a GitHub repository in manifest.json")
        })?;
        let spec = GitHubSourceSpec::from_repository(repo)?;

        let gh_cfg = self.github_config();
        let client = build_github_client(&gh_cfg, gh_cfg.download_timeout)?;
        let pkg = fetch_plugin_from_github(&client, &gh_cfg, &spec, VERSION).await?;

        if pkg.manifest.id != id {
            return Err(anyhow!(
                "update aborted: upstream package id '{}' does not match target plugin '{}'",
                pkg.manifest.id,
                id
            ));
        }

        let _install_guard = self.install_lock.lock().await;

        self.validate_plugin_source(&pkg.manifest, &pkg.code).await?;

        let repo_meta = pkg
            .manifest
            .repository
            .clone()
            .or_else(|| Some(repo.clone()));
        let manager = self.clone();
        let id_owned = id.to_string();
        tokio::task::spawn_blocking(move || -> Result<LoadedPlugin> {
            let meta = PluginSourceMetadata::github(repo_meta);
            install_extracted_package(
                &manager.plugins_dir,
                &manager.backups_dir,
                &pkg,
                Some(&meta),
            )?;
            manager.reload_plugin(&id_owned)?;
            manager
                .get_plugin(&id_owned)
                .ok_or_else(|| anyhow!("plugin '{id_owned}' failed to load after GitHub update"))
        })
        .await
        .context("GitHub update task failed")?
    }

    /// Lists available backup versions for `id`, sorted newest SemVer first.
    pub fn list_plugin_backups(&self, id: &str) -> Result<Vec<String>> {
        list_backups(&self.backups_dir, id)
    }

    /// Atomically restores a backup version (or latest backup when `version` is `None`) for `id`
    /// and hot-reloads the restored plugin live.
    pub async fn rollback_plugin(
        &self,
        id: &str,
        version: Option<&str>,
    ) -> Result<LoadedPlugin> {
        let _install_guard = self.install_lock.lock().await;

        let backups_dir = self.backups_dir.clone();
        let id_owned = id.to_string();
        let version_owned = version.map(str::to_string);
        let (resolved_ver, manifest, code) = tokio::task::spawn_blocking(
            move || -> Result<(String, PluginManifest, String)> {
                let (resolved_ver, backup_dir) =
                    resolve_rollback_backup(&backups_dir, &id_owned, version_owned.as_deref())?;

                // Validate backup integrity before modifying live plugins_dir.
                let manifest_raw = fs::read_to_string(backup_dir.join("manifest.json"))
                    .with_context(|| {
                        format!("failed to read backup manifest for '{id_owned}@{resolved_ver}'")
                    })?;
                let manifest: PluginManifest = serde_json::from_str(&manifest_raw)
                    .with_context(|| {
                        format!("failed to parse backup manifest for '{id_owned}@{resolved_ver}'")
                    })?;
                if manifest.id != id_owned {
                    return Err(anyhow!(
                        "backup '{resolved_ver}' has mismatched plugin id '{}'",
                        manifest.id
                    ));
                }
                let code = fs::read_to_string(backup_dir.join("index.js")).with_context(|| {
                    format!("failed to read backup index.js for '{id_owned}@{resolved_ver}'")
                })?;
                Ok((resolved_ver, manifest, code))
            },
        )
        .await
        .context("rollback inspection task failed")??;

        self.validate_plugin_source(&manifest, &code).await?;

        let manager = self.clone();
        let id_restore = id.to_string();
        tokio::task::spawn_blocking(move || -> Result<LoadedPlugin> {
            let _restored = fs_rollback_plugin(
                &manager.plugins_dir,
                &manager.backups_dir,
                &id_restore,
                Some(&resolved_ver),
            )?;
            manager.reload_plugin(&id_restore)?;
            manager.get_plugin(&id_restore).ok_or_else(|| {
                anyhow!("plugin '{id_restore}' failed to load after rollback to '{resolved_ver}'")
            })
        })
        .await
        .context("rollback restore task failed")?
    }

    /// Resolves enabled plugins and merged configs for `site` in exact configured binding order.
    fn resolve_active_chain(&self, site: &SiteConfig) -> Vec<(LoadedPlugin, Value)> {
        let (disabled_plugins, global_plugin_configs) = {
            let cfg = self
                .config
                .read()
                .unwrap_or_else(|poison| poison.into_inner());
            (cfg.disabled_plugins.clone(), cfg.plugin_configs.clone())
        };
        let disabled: HashSet<&str> = disabled_plugins.iter().map(String::as_str).collect();

        let plugins_guard = self
            .plugins
            .read()
            .unwrap_or_else(|poison| poison.into_inner());

        let mut chain = Vec::new();
        for binding in &site.plugins {
            if !binding.enabled || disabled.contains(binding.plugin_id.as_str()) {
                continue;
            }
            let Some(plugin) = plugins_guard.get(&binding.plugin_id) else {
                continue;
            };
            let merged = merge_plugin_config(
                &plugin.manifest.default_config,
                global_plugin_configs.get(&binding.plugin_id),
                &binding.config,
            );
            chain.push((plugin.clone(), merged));
        }

        chain
    }

    fn make_bridge_state(&self, plugin: &LoadedPlugin, ctx: &HookContextInfo) -> HookBridgeState {
        let mut deps = self.deps.clone();
        if let Ok(cfg) = self.config.read() {
            deps.global_proxy = cfg.default_proxy_url.clone();
        }
        HookBridgeState {
            plugin_id: plugin.manifest.id.clone(),
            permissions: plugin.manifest.permissions.iter().cloned().collect(),
            site: ctx.site.clone(),
            request_id: ctx.request_id.clone(),
            protocol: ctx.protocol,
            cancel: ctx.cancel.clone(),
            deps,
        }
    }
}

fn merge_plugin_config(default_cfg: &Value, global_cfg: Option<&Value>, site_cfg: &Value) -> Value {
    let base = if default_cfg.is_null() {
        Value::Object(Map::new())
    } else {
        default_cfg.clone()
    };
    let with_global = match global_cfg {
        Some(g) => deep_merge_json(&base, g),
        None => base,
    };
    deep_merge_json(&with_global, site_cfg)
}

fn load_plugin_from_dir(dir: &Path, builtin_ids: &HashSet<String>) -> Result<LoadedPlugin> {
    let manifest_path = dir.join("manifest.json");
    let code_path = dir.join("index.js");

    let manifest_raw = fs::read_to_string(&manifest_path)
        .with_context(|| format!("failed to read {}", manifest_path.display()))?;
    let mut manifest: PluginManifest = serde_json::from_str(&manifest_raw)
        .with_context(|| format!("failed to parse {}", manifest_path.display()))?;
    manifest.validate(VERSION)?;

    let code = fs::read_to_string(&code_path)
        .with_context(|| format!("failed to read {}", code_path.display()))?;

    let readme = fs::read_to_string(dir.join("README.md"))
        .or_else(|_| fs::read_to_string(dir.join("readme.md")))
        .ok();

    let source = if let Some(meta) = read_source_metadata(dir) {
        manifest.repository = manifest.repository.or(meta.repository);
        if meta.source.eq_ignore_ascii_case("github") {
            PluginSource::GitHub
        } else {
            PluginSource::Local
        }
    } else if dir.join(".firefly-github-source").exists() {
        PluginSource::GitHub
    } else {
        PluginSource::Local
    };

    let builtin_override = builtin_ids.contains(&manifest.id);

    Ok(LoadedPlugin {
        manifest,
        source,
        code,
        readme,
        dir_path: Some(dir.to_path_buf()),
        builtin_override,
    })
}

fn elapsed_ms(started: Instant) -> u64 {
    u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX)
}

fn parse_string_map(val: Option<&Value>) -> HashMap<String, String> {
    let mut out = HashMap::new();
    let Some(obj) = val.and_then(Value::as_object) else {
        return out;
    };
    for (k, v) in obj {
        let s = match v {
            Value::String(s) => s.clone(),
            Value::Null => continue,
            other => other.to_string(),
        };
        out.insert(k.to_ascii_lowercase(), s);
    }
    out
}

fn parse_sse_events(val: Option<&Value>) -> Option<Vec<SynthesizedSseEvent>> {
    let arr = val?.as_array()?;
    let mut events = Vec::with_capacity(arr.len());
    for item in arr {
        let Some(obj) = item.as_object() else {
            continue;
        };
        let event = obj
            .get("event")
            .or_else(|| obj.get("eventType"))
            .and_then(Value::as_str)
            .map(str::to_string);
        let data = match obj.get("data") {
            Some(Value::String(s)) => s.clone(),
            Some(Value::Null) | None => String::new(),
            Some(other) => other.to_string(),
        };
        events.push(SynthesizedSseEvent { event, data });
    }
    Some(events)
}

fn parse_body_from_obj(obj: &Map<String, Value>) -> Option<(Bytes, bool)> {
    if let Some(body_json) = obj.get("bodyJson").or_else(|| obj.get("body_json"))
        && !body_json.is_null()
        && let Ok(serialized) = serde_json::to_vec(body_json)
    {
        return Some((Bytes::from(serialized), true));
    }
    if let Some(body_text) = obj
        .get("bodyText")
        .or_else(|| obj.get("body_text"))
        .and_then(Value::as_str)
    {
        return Some((Bytes::from(body_text.to_string()), false));
    }
    if let Some(body_val) = obj.get("body") {
        match body_val {
            Value::Null => {}
            Value::String(s) => return Some((Bytes::from(s.clone()), false)),
            other => {
                if let Ok(serialized) = serde_json::to_vec(other) {
                    return Some((Bytes::from(serialized), true));
                }
            }
        }
    }
    None
}

fn opt_str(obj: &Map<String, Value>, k1: &str, k2: &str) -> Option<String> {
    obj.get(k1)
        .or_else(|| obj.get(k2))
        .and_then(Value::as_str)
        .map(str::to_string)
}

fn opt_u64(obj: &Map<String, Value>, k1: &str, k2: &str) -> Option<u64> {
    let v = obj.get(k1).or_else(|| obj.get(k2))?;
    v.as_u64().or_else(|| {
        v.as_f64()
            .filter(|f| f.is_finite() && *f >= 0.0)
            .map(|f| f.round() as u64)
    })
}

fn opt_u32(obj: &Map<String, Value>, k1: &str, k2: &str) -> Option<u32> {
    opt_u64(obj, k1, k2).and_then(|v| u32::try_from(v).ok())
}

#[async_trait]
impl PluginDispatcher for PluginManager {
    async fn on_request(
        &self,
        ctx: &HookContextInfo,
        input: &RequestHookInput,
    ) -> HookResult<RequestHookAction> {
        let chain = self.resolve_active_chain(&ctx.site);
        let mut executions = Vec::new();

        let mut current_path = input.path.clone();
        let mut current_query = input.query.clone();
        let mut current_headers = input.headers.clone();
        let mut current_body = input.body.clone();
        let mut current_body_compressed = input.body_is_compressed;
        let mut current_protocol = ctx.protocol;

        let mut path_changed = false;
        let mut query_changed = false;
        let mut headers_changed = false;
        let mut body_changed = false;

        for (plugin, merged_config) in chain {
            if !plugin.manifest.has_hook("onRequest")
                || !plugin
                    .manifest
                    .matches_request(current_protocol, &input.method, &current_path)
            {
                continue;
            }

            let body_text = String::from_utf8_lossy(&current_body).into_owned();
            let body_json = if current_body_compressed || current_body.is_empty() {
                Value::Null
            } else {
                serde_json::from_slice::<Value>(&current_body).unwrap_or(Value::Null)
            };

            let js_input = json!({
                "method": input.method,
                "path": current_path,
                "query": current_query,
                "headers": current_headers,
                "bodyText": body_text,
                "bodyJson": body_json,
                "bodyIsCompressed": current_body_compressed,
            });

            let mut eff_ctx = ctx.clone();
            eff_ctx.protocol = current_protocol;
            eff_ctx.path = current_path.clone();
            eff_ctx.query = current_query.clone();
            let bridge_state = self.make_bridge_state(&plugin, &eff_ctx);

            let started = Instant::now();
            match self
                .pool
                .invoke_hook(
                    &plugin,
                    "onRequest",
                    js_input,
                    merged_config,
                    &eff_ctx,
                    bridge_state,
                )
                .await
            {
                Ok(Some(Value::Object(obj))) => {
                    let action = obj
                        .get("action")
                        .and_then(Value::as_str)
                        .unwrap_or("pass");
                    match action {
                        "respond" => {
                            let status = obj
                                .get("status")
                                .and_then(Value::as_u64)
                                .and_then(|s| u16::try_from(s).ok())
                                .unwrap_or(200);
                            let mut headers = parse_string_map(obj.get("headers"));
                            let sse_events =
                                parse_sse_events(obj.get("sseEvents").or_else(|| obj.get("sse_events")));
                            let body = if let Some((b, is_json)) = parse_body_from_obj(&obj) {
                                if is_json {
                                    headers
                                        .entry("content-type".to_string())
                                        .or_insert_with(|| "application/json".to_string());
                                }
                                Some(b)
                            } else {
                                None
                            };

                            executions.push(PluginExecutionRecord {
                                plugin_id: plugin.manifest.id.clone(),
                                hook: "onRequest".to_string(),
                                duration_ms: elapsed_ms(started),
                                action: "respond".to_string(),
                                error: None,
                            });

                            return HookResult {
                                value: RequestHookAction::Respond {
                                    status,
                                    headers,
                                    body,
                                    sse_events,
                                },
                                executions,
                            };
                        }
                        "rewrite" => {
                            if let Some(p) = obj.get("path").and_then(Value::as_str) {
                                current_path = p.to_string();
                                current_protocol = detect_protocol(&current_path);
                                path_changed = true;
                            }
                            if let Some(q_val) = obj.get("query") {
                                match q_val {
                                    Value::Null => {
                                        current_query = None;
                                        query_changed = true;
                                    }
                                    Value::String(q) => {
                                        current_query = if q.is_empty() {
                                            None
                                        } else {
                                            Some(q.clone())
                                        };
                                        query_changed = true;
                                    }
                                    _ => {}
                                }
                            }
                            if let Some(hdr_val) = obj.get("headers")
                                && hdr_val.is_object()
                            {
                                for (k, v) in parse_string_map(Some(hdr_val)) {
                                    current_headers.insert(k, v);
                                }
                                headers_changed = true;
                            }
                            if let Some((b, _)) = parse_body_from_obj(&obj) {
                                current_body = b;
                                current_body_compressed = false;
                                body_changed = true;
                            }
                            executions.push(PluginExecutionRecord {
                                plugin_id: plugin.manifest.id.clone(),
                                hook: "onRequest".to_string(),
                                duration_ms: elapsed_ms(started),
                                action: "rewrite".to_string(),
                                error: None,
                            });
                        }
                        _ => {
                            executions.push(PluginExecutionRecord {
                                plugin_id: plugin.manifest.id.clone(),
                                hook: "onRequest".to_string(),
                                duration_ms: elapsed_ms(started),
                                action: "pass".to_string(),
                                error: None,
                            });
                        }
                    }
                }
                Ok(_) => {
                    executions.push(PluginExecutionRecord {
                        plugin_id: plugin.manifest.id.clone(),
                        hook: "onRequest".to_string(),
                        duration_ms: elapsed_ms(started),
                        action: "pass".to_string(),
                        error: None,
                    });
                }
                Err(err) => {
                    tracing::error!(
                        plugin_id = %plugin.manifest.id,
                        request_id = %ctx.request_id,
                        hook = "onRequest",
                        error = %err,
                        "plugin hook failed; failing safe to pass"
                    );
                    executions.push(PluginExecutionRecord {
                        plugin_id: plugin.manifest.id.clone(),
                        hook: "onRequest".to_string(),
                        duration_ms: elapsed_ms(started),
                        action: "error".to_string(),
                        error: Some(err.to_string()),
                    });
                }
            }
        }

        let value = if path_changed || query_changed || headers_changed || body_changed {
            RequestHookAction::Rewrite {
                path: path_changed.then_some(current_path),
                query: query_changed.then(|| current_query.unwrap_or_default()),
                headers: headers_changed.then_some(current_headers),
                body: body_changed.then_some(current_body),
            }
        } else {
            RequestHookAction::Pass
        };

        HookResult { value, executions }
    }

    async fn classify_attempt(
        &self,
        ctx: &HookContextInfo,
        input: &AttemptFailureInput,
    ) -> HookResult<AttemptDecision> {
        let chain = self.resolve_active_chain(&ctx.site);
        let mut executions = Vec::new();

        for (plugin, merged_config) in chain {
            if !plugin.manifest.has_hook("classifyAttempt")
                || !plugin
                    .manifest
                    .matches_request(ctx.protocol, &ctx.method, &ctx.path)
            {
                continue;
            }

            let body_json = input
                .body_text
                .as_deref()
                .and_then(|t| serde_json::from_str::<Value>(t).ok())
                .unwrap_or(Value::Null);

            let sse_event_json = input.sse_event.as_ref().map(|frame| {
                json!({
                    "event": frame.event_type,
                    "eventType": frame.event_type,
                    "data": frame.data,
                    "json": frame.json,
                })
            });

            let js_input = json!({
                "stage": input.stage,
                "status": input.status,
                "headers": input.headers,
                "bodyText": input.body_text,
                "bodyJson": body_json,
                "sseEvent": sse_event_json,
                "connectErrorCode": input.connect_error_code,
                "isPreConnect": input.is_pre_connect,
                "consecutiveConnectRetries": input.consecutive_connect_retries,
                "outputCommitted": input.output_committed,
                "hasResponseOutput": input.has_response_output,
            });

            let bridge_state = self.make_bridge_state(&plugin, ctx);
            let started = Instant::now();
            match self
                .pool
                .invoke_hook(
                    &plugin,
                    "classifyAttempt",
                    js_input,
                    merged_config,
                    ctx,
                    bridge_state,
                )
                .await
            {
                Ok(Some(Value::Object(obj))) => {
                    let action = obj
                        .get("action")
                        .and_then(Value::as_str)
                        .unwrap_or("pass");
                    match action {
                        "retry" => {
                            let decision = AttemptDecision::Retry {
                                bucket: opt_str(&obj, "bucket", "bucket")
                                    .unwrap_or_else(|| "default".to_string()),
                                delay_ms: opt_u64(&obj, "delayMs", "delay_ms").unwrap_or(1_000),
                                max_bucket_retries: opt_u32(
                                    &obj,
                                    "maxBucketRetries",
                                    "max_bucket_retries",
                                ),
                                max_total_retries: opt_u32(
                                    &obj,
                                    "maxTotalRetries",
                                    "max_total_retries",
                                ),
                                reason: opt_str(&obj, "reason", "reason")
                                    .unwrap_or_else(|| "retry".to_string()),
                                rate_limit_kind: opt_str(
                                    &obj,
                                    "rateLimitKind",
                                    "rate_limit_kind",
                                ),
                                message: opt_str(&obj, "message", "message"),
                                heartbeat_interval_ms: opt_u64(
                                    &obj,
                                    "heartbeatIntervalMs",
                                    "heartbeat_interval_ms",
                                ),
                                upstream_idle_timeout_ms: opt_u64(
                                    &obj,
                                    "upstreamIdleTimeoutMs",
                                    "upstream_idle_timeout_ms",
                                ),
                            };
                            executions.push(PluginExecutionRecord {
                                plugin_id: plugin.manifest.id.clone(),
                                hook: "classifyAttempt".to_string(),
                                duration_ms: elapsed_ms(started),
                                action: "retry".to_string(),
                                error: None,
                            });
                            return HookResult {
                                value: decision,
                                executions,
                            };
                        }
                        "fail" => {
                            let decision = AttemptDecision::Fail {
                                stop_reason: opt_str(&obj, "stopReason", "stop_reason"),
                                rate_limit_kind: opt_str(
                                    &obj,
                                    "rateLimitKind",
                                    "rate_limit_kind",
                                ),
                                error_code: opt_str(&obj, "errorCode", "error_code"),
                                error_type: opt_str(&obj, "errorType", "error_type"),
                            };
                            executions.push(PluginExecutionRecord {
                                plugin_id: plugin.manifest.id.clone(),
                                hook: "classifyAttempt".to_string(),
                                duration_ms: elapsed_ms(started),
                                action: "fail".to_string(),
                                error: None,
                            });
                            return HookResult {
                                value: decision,
                                executions,
                            };
                        }
                        _ => {
                            executions.push(PluginExecutionRecord {
                                plugin_id: plugin.manifest.id.clone(),
                                hook: "classifyAttempt".to_string(),
                                duration_ms: elapsed_ms(started),
                                action: "pass".to_string(),
                                error: None,
                            });
                        }
                    }
                }
                Ok(_) => {
                    executions.push(PluginExecutionRecord {
                        plugin_id: plugin.manifest.id.clone(),
                        hook: "classifyAttempt".to_string(),
                        duration_ms: elapsed_ms(started),
                        action: "pass".to_string(),
                        error: None,
                    });
                }
                Err(err) => {
                    tracing::error!(
                        plugin_id = %plugin.manifest.id,
                        request_id = %ctx.request_id,
                        hook = "classifyAttempt",
                        error = %err,
                        "plugin hook failed; failing safe to pass"
                    );
                    executions.push(PluginExecutionRecord {
                        plugin_id: plugin.manifest.id.clone(),
                        hook: "classifyAttempt".to_string(),
                        duration_ms: elapsed_ms(started),
                        action: "error".to_string(),
                        error: Some(err.to_string()),
                    });
                }
            }
        }

        HookResult {
            value: AttemptDecision::Pass,
            executions,
        }
    }

    async fn on_response_headers(
        &self,
        ctx: &HookContextInfo,
        status: u16,
        headers: &HashMap<String, String>,
    ) -> HookResult<ResponseHeadersAction> {
        let chain = self.resolve_active_chain(&ctx.site);
        let mut executions = Vec::new();
        let mut current_headers = headers.clone();
        let mut overrides = HashMap::new();
        let mut modified = false;

        for (plugin, merged_config) in chain {
            if !plugin.manifest.has_hook("onResponseHeaders")
                || !plugin
                    .manifest
                    .matches_request(ctx.protocol, &ctx.method, &ctx.path)
            {
                continue;
            }

            let js_input = json!({
                "status": status,
                "headers": current_headers,
            });
            let bridge_state = self.make_bridge_state(&plugin, ctx);
            let started = Instant::now();

            match self
                .pool
                .invoke_hook(
                    &plugin,
                    "onResponseHeaders",
                    js_input,
                    merged_config,
                    ctx,
                    bridge_state,
                )
                .await
            {
                Ok(Some(Value::Object(obj))) => {
                    let action = obj
                        .get("action")
                        .and_then(Value::as_str)
                        .unwrap_or("pass");
                    match action {
                        "protocol_error" | "protocolError" => {
                            let err_status = obj
                                .get("status")
                                .and_then(Value::as_u64)
                                .and_then(|s| u16::try_from(s).ok())
                                .unwrap_or(502);
                            let code = opt_str(&obj, "code", "errorCode")
                                .unwrap_or_else(|| "protocol_error".to_string());
                            let message = opt_str(&obj, "message", "message")
                                .unwrap_or_else(|| "Upstream protocol error".to_string());
                            executions.push(PluginExecutionRecord {
                                plugin_id: plugin.manifest.id.clone(),
                                hook: "onResponseHeaders".to_string(),
                                duration_ms: elapsed_ms(started),
                                action: "protocol_error".to_string(),
                                error: None,
                            });
                            return HookResult {
                                value: ResponseHeadersAction::ProtocolError {
                                    status: err_status,
                                    code,
                                    message,
                                },
                                executions,
                            };
                        }
                        "modify_headers" | "modifyHeaders" => {
                            let patch = parse_string_map(obj.get("headers"));
                            for (k, v) in patch {
                                current_headers.insert(k.clone(), v.clone());
                                overrides.insert(k, v);
                                modified = true;
                            }
                            executions.push(PluginExecutionRecord {
                                plugin_id: plugin.manifest.id.clone(),
                                hook: "onResponseHeaders".to_string(),
                                duration_ms: elapsed_ms(started),
                                action: "modify_headers".to_string(),
                                error: None,
                            });
                        }
                        _ => {
                            executions.push(PluginExecutionRecord {
                                plugin_id: plugin.manifest.id.clone(),
                                hook: "onResponseHeaders".to_string(),
                                duration_ms: elapsed_ms(started),
                                action: "pass".to_string(),
                                error: None,
                            });
                        }
                    }
                }
                Ok(_) => {
                    executions.push(PluginExecutionRecord {
                        plugin_id: plugin.manifest.id.clone(),
                        hook: "onResponseHeaders".to_string(),
                        duration_ms: elapsed_ms(started),
                        action: "pass".to_string(),
                        error: None,
                    });
                }
                Err(err) => {
                    tracing::error!(
                        plugin_id = %plugin.manifest.id,
                        request_id = %ctx.request_id,
                        hook = "onResponseHeaders",
                        error = %err,
                        "plugin hook failed; failing safe to pass"
                    );
                    executions.push(PluginExecutionRecord {
                        plugin_id: plugin.manifest.id.clone(),
                        hook: "onResponseHeaders".to_string(),
                        duration_ms: elapsed_ms(started),
                        action: "error".to_string(),
                        error: Some(err.to_string()),
                    });
                }
            }
        }

        let value = if modified {
            ResponseHeadersAction::ModifyHeaders(overrides)
        } else {
            ResponseHeadersAction::Pass
        };
        HookResult { value, executions }
    }

    async fn on_sse_event(
        &self,
        ctx: &HookContextInfo,
        frame: &SseFrame,
        heartbeat_opened: bool,
    ) -> HookResult<SseEventAction> {
        let chain = self.resolve_active_chain(&ctx.site);
        let mut executions = Vec::new();

        for (plugin, merged_config) in chain {
            if !plugin.manifest.has_hook("onSseEvent")
                || !plugin
                    .manifest
                    .matches_request(ctx.protocol, &ctx.method, &ctx.path)
            {
                continue;
            }

            let js_input = json!({
                "event": frame.event_type,
                "eventType": frame.event_type,
                "data": frame.data,
                "json": frame.json,
                "heartbeatOpened": heartbeat_opened,
            });
            let bridge_state = self.make_bridge_state(&plugin, ctx);
            let started = Instant::now();

            match self
                .pool
                .invoke_hook(
                    &plugin,
                    "onSseEvent",
                    js_input,
                    merged_config,
                    ctx,
                    bridge_state,
                )
                .await
            {
                Ok(Some(Value::Object(obj))) => {
                    let action = obj
                        .get("action")
                        .and_then(Value::as_str)
                        .unwrap_or("pass");
                    match action {
                        "drop" => {
                            executions.push(PluginExecutionRecord {
                                plugin_id: plugin.manifest.id.clone(),
                                hook: "onSseEvent".to_string(),
                                duration_ms: elapsed_ms(started),
                                action: "drop".to_string(),
                                error: None,
                            });
                            return HookResult {
                                value: SseEventAction::Drop,
                                executions,
                            };
                        }
                        "replace" => {
                            let mut chunks: Vec<Bytes> = Vec::new();
                            if let Some(arr) = obj
                                .get("events")
                                .or_else(|| obj.get("sseEvents"))
                                .or_else(|| obj.get("sse_events"))
                                .and_then(Value::as_array)
                            {
                                for item in arr {
                                    match item {
                                        Value::String(raw) => chunks.push(Bytes::from(raw.clone())),
                                        Value::Object(ev_obj) => {
                                            let event = ev_obj
                                                .get("event")
                                                .or_else(|| ev_obj.get("eventType"))
                                                .and_then(Value::as_str)
                                                .map(str::to_string);
                                            let data = match ev_obj.get("data") {
                                                Some(Value::String(s)) => s.clone(),
                                                Some(Value::Null) | None => String::new(),
                                                Some(other) => other.to_string(),
                                            };
                                            let wire = SynthesizedSseEvent { event, data }
                                                .to_wire_bytes();
                                            if !wire.is_empty() {
                                                chunks.push(wire);
                                            }
                                        }
                                        _ => {}
                                    }
                                }
                            } else if let Some(raw) = obj.get("raw").and_then(Value::as_str) {
                                chunks.push(Bytes::from(raw.to_string()));
                            } else if obj.contains_key("data") || obj.contains_key("event") {
                                let event = obj
                                    .get("event")
                                    .or_else(|| obj.get("eventType"))
                                    .and_then(Value::as_str)
                                    .map(str::to_string);
                                let data = match obj.get("data") {
                                    Some(Value::String(s)) => s.clone(),
                                    Some(Value::Null) | None => String::new(),
                                    Some(other) => other.to_string(),
                                };
                                let wire = SynthesizedSseEvent { event, data }.to_wire_bytes();
                                if !wire.is_empty() {
                                    chunks.push(wire);
                                }
                            }

                            executions.push(PluginExecutionRecord {
                                plugin_id: plugin.manifest.id.clone(),
                                hook: "onSseEvent".to_string(),
                                duration_ms: elapsed_ms(started),
                                action: "replace".to_string(),
                                error: None,
                            });
                            return HookResult {
                                value: SseEventAction::Replace(chunks),
                                executions,
                            };
                        }
                        _ => {
                            executions.push(PluginExecutionRecord {
                                plugin_id: plugin.manifest.id.clone(),
                                hook: "onSseEvent".to_string(),
                                duration_ms: elapsed_ms(started),
                                action: "pass".to_string(),
                                error: None,
                            });
                        }
                    }
                }
                Ok(_) => {
                    executions.push(PluginExecutionRecord {
                        plugin_id: plugin.manifest.id.clone(),
                        hook: "onSseEvent".to_string(),
                        duration_ms: elapsed_ms(started),
                        action: "pass".to_string(),
                        error: None,
                    });
                }
                Err(err) => {
                    tracing::error!(
                        plugin_id = %plugin.manifest.id,
                        request_id = %ctx.request_id,
                        hook = "onSseEvent",
                        error = %err,
                        "plugin hook failed; failing safe to pass"
                    );
                    executions.push(PluginExecutionRecord {
                        plugin_id: plugin.manifest.id.clone(),
                        hook: "onSseEvent".to_string(),
                        duration_ms: elapsed_ms(started),
                        action: "error".to_string(),
                        error: Some(err.to_string()),
                    });
                }
            }
        }

        HookResult {
            value: SseEventAction::Pass,
            executions,
        }
    }

    async fn on_response_body(
        &self,
        ctx: &HookContextInfo,
        status: u16,
        content_type: &str,
        body: &Bytes,
        heartbeat_opened: bool,
    ) -> HookResult<ResponseBodyAction> {
        let chain = self.resolve_active_chain(&ctx.site);
        let mut executions = Vec::new();
        let mut current_body = body.clone();
        let mut replaced = false;

        for (plugin, merged_config) in chain {
            if !plugin.manifest.has_hook("onResponseBody")
                || !plugin
                    .manifest
                    .matches_request(ctx.protocol, &ctx.method, &ctx.path)
            {
                continue;
            }

            let body_text = String::from_utf8_lossy(&current_body).into_owned();
            let body_json = if current_body.is_empty() {
                Value::Null
            } else {
                serde_json::from_slice::<Value>(&current_body).unwrap_or(Value::Null)
            };

            let js_input = json!({
                "status": status,
                "contentType": content_type,
                "bodyText": body_text,
                "bodyJson": body_json,
                "heartbeatOpened": heartbeat_opened,
            });
            let bridge_state = self.make_bridge_state(&plugin, ctx);
            let started = Instant::now();

            match self
                .pool
                .invoke_hook(
                    &plugin,
                    "onResponseBody",
                    js_input,
                    merged_config,
                    ctx,
                    bridge_state,
                )
                .await
            {
                Ok(Some(Value::Object(obj))) => {
                    let action = obj
                        .get("action")
                        .and_then(Value::as_str)
                        .unwrap_or("pass");
                    match action {
                        "sse_events" | "sseEvents" => {
                            if let Some(events) = parse_sse_events(
                                obj.get("events")
                                    .or_else(|| obj.get("sseEvents"))
                                    .or_else(|| obj.get("sse_events")),
                            ) {
                                executions.push(PluginExecutionRecord {
                                    plugin_id: plugin.manifest.id.clone(),
                                    hook: "onResponseBody".to_string(),
                                    duration_ms: elapsed_ms(started),
                                    action: "sse_events".to_string(),
                                    error: None,
                                });
                                return HookResult {
                                    value: ResponseBodyAction::SseEvents(events),
                                    executions,
                                };
                            }
                            tracing::warn!(
                                plugin_id = %plugin.manifest.id,
                                request_id = %ctx.request_id,
                                hook = "onResponseBody",
                                "plugin returned sse_events without valid events array; failing safe to pass"
                            );
                            executions.push(PluginExecutionRecord {
                                plugin_id: plugin.manifest.id.clone(),
                                hook: "onResponseBody".to_string(),
                                duration_ms: elapsed_ms(started),
                                action: "pass".to_string(),
                                error: Some(
                                    "invalid sse_events payload: missing events array".to_string(),
                                ),
                            });
                        }
                        "replace" => {
                            if let Some((new_body, _)) = parse_body_from_obj(&obj) {
                                current_body = new_body;
                                replaced = true;
                            }
                            executions.push(PluginExecutionRecord {
                                plugin_id: plugin.manifest.id.clone(),
                                hook: "onResponseBody".to_string(),
                                duration_ms: elapsed_ms(started),
                                action: "replace".to_string(),
                                error: None,
                            });
                        }
                        _ => {
                            executions.push(PluginExecutionRecord {
                                plugin_id: plugin.manifest.id.clone(),
                                hook: "onResponseBody".to_string(),
                                duration_ms: elapsed_ms(started),
                                action: "pass".to_string(),
                                error: None,
                            });
                        }
                    }
                }
                Ok(_) => {
                    executions.push(PluginExecutionRecord {
                        plugin_id: plugin.manifest.id.clone(),
                        hook: "onResponseBody".to_string(),
                        duration_ms: elapsed_ms(started),
                        action: "pass".to_string(),
                        error: None,
                    });
                }
                Err(err) => {
                    tracing::error!(
                        plugin_id = %plugin.manifest.id,
                        request_id = %ctx.request_id,
                        hook = "onResponseBody",
                        error = %err,
                        "plugin hook failed; failing safe to pass"
                    );
                    executions.push(PluginExecutionRecord {
                        plugin_id: plugin.manifest.id.clone(),
                        hook: "onResponseBody".to_string(),
                        duration_ms: elapsed_ms(started),
                        action: "error".to_string(),
                        error: Some(err.to_string()),
                    });
                }
            }
        }

        let value = if replaced {
            ResponseBodyAction::Replace(current_body)
        } else {
            ResponseBodyAction::Pass
        };
        HookResult { value, executions }
    }

    async fn on_enrich_diagnostics(
        &self,
        ctx: &HookContextInfo,
        input: &DiagnosticsInput,
    ) -> HookResult<DiagnosticsEnrichment> {
        let chain = self.resolve_active_chain(&ctx.site);
        let mut executions = Vec::new();
        let mut enrichment = DiagnosticsEnrichment::default();

        for (plugin, merged_config) in chain {
            if !plugin.manifest.has_hook("onEnrichDiagnostics")
                || !plugin
                    .manifest
                    .matches_request(ctx.protocol, &ctx.method, &ctx.path)
            {
                continue;
            }

            let req_body_text = input
                .request_body
                .as_ref()
                .map(|b| String::from_utf8_lossy(b).into_owned());
            let req_body_json = input
                .request_body
                .as_ref()
                .and_then(|b| serde_json::from_slice::<Value>(b).ok())
                .unwrap_or(Value::Null);

            let js_input = json!({
                "requestHeaders": input.request_headers,
                "requestBodyText": req_body_text,
                "requestBodyJson": req_body_json,
                "responseHeaders": input.response_headers,
                "status": input.status,
                "responseStatus": input.response_status,
                "attempts": input.attempts,
                "retries": input.retries,
                "errorCode": input.error_code,
                "errorType": input.error_type,
            });
            let bridge_state = self.make_bridge_state(&plugin, ctx);
            let started = Instant::now();

            match self
                .pool
                .invoke_hook(
                    &plugin,
                    "onEnrichDiagnostics",
                    js_input,
                    merged_config,
                    ctx,
                    bridge_state,
                )
                .await
            {
                Ok(Some(Value::Object(obj))) => {
                    if let Some(sid) = opt_str(&obj, "sessionId", "session_id")
                        && !sid.trim().is_empty()
                    {
                        enrichment.session_id = Some(sid);
                    }
                    if let Some(title) = opt_str(&obj, "sessionTitle", "session_title")
                        && !title.trim().is_empty()
                    {
                        enrichment.session_title = Some(title);
                    }
                    if let Some(extra) = obj.get("extra").and_then(Value::as_object) {
                        for (k, v) in extra {
                            enrichment.extra.insert(k.clone(), v.clone());
                        }
                    }
                    executions.push(PluginExecutionRecord {
                        plugin_id: plugin.manifest.id.clone(),
                        hook: "onEnrichDiagnostics".to_string(),
                        duration_ms: elapsed_ms(started),
                        action: "enrich".to_string(),
                        error: None,
                    });
                }
                Ok(_) => {
                    executions.push(PluginExecutionRecord {
                        plugin_id: plugin.manifest.id.clone(),
                        hook: "onEnrichDiagnostics".to_string(),
                        duration_ms: elapsed_ms(started),
                        action: "pass".to_string(),
                        error: None,
                    });
                }
                Err(err) => {
                    tracing::error!(
                        plugin_id = %plugin.manifest.id,
                        request_id = %ctx.request_id,
                        hook = "onEnrichDiagnostics",
                        error = %err,
                        "plugin hook failed; failing safe to pass"
                    );
                    executions.push(PluginExecutionRecord {
                        plugin_id: plugin.manifest.id.clone(),
                        hook: "onEnrichDiagnostics".to_string(),
                        duration_ms: elapsed_ms(started),
                        action: "error".to_string(),
                        error: Some(err.to_string()),
                    });
                }
            }
        }

        HookResult {
            value: enrichment,
            executions,
        }
    }

    fn site_timeouts(&self, site: &SiteConfig) -> (u64, u64) {
        let mut heartbeat_ms = DEFAULT_HEARTBEAT_INTERVAL_MS;
        let mut idle_timeout_ms = DEFAULT_UPSTREAM_IDLE_TIMEOUT_MS;

        let (disabled_plugins, global_plugin_configs) = {
            let cfg = self
                .config
                .read()
                .unwrap_or_else(|poison| poison.into_inner());
            (cfg.disabled_plugins.clone(), cfg.plugin_configs.clone())
        };
        let disabled: HashSet<&str> = disabled_plugins.iter().map(String::as_str).collect();
        let plugins_guard = self
            .plugins
            .read()
            .unwrap_or_else(|poison| poison.into_inner());

        for binding in &site.plugins {
            if !binding.enabled || disabled.contains(binding.plugin_id.as_str()) {
                continue;
            }
            if binding.plugin_id != "auto-retry" && binding.plugin_id != "codex-compat" {
                continue;
            }
            let default_cfg = plugins_guard
                .get(&binding.plugin_id)
                .map(|p| &p.manifest.default_config)
                .cloned()
                .unwrap_or_else(|| Value::Object(Map::new()));
            let merged = merge_plugin_config(
                &default_cfg,
                global_plugin_configs.get(&binding.plugin_id),
                &binding.config,
            );
            if let Some(obj) = merged.as_object() {
                if let Some(hb) = opt_u64(obj, "heartbeatIntervalMs", "heartbeat_interval_ms")
                    && hb > 0
                {
                    heartbeat_ms = hb;
                }
                if let Some(idle) = opt_u64(obj, "upstreamIdleTimeoutMs", "upstream_idle_timeout_ms")
                    && idle > 0
                {
                    idle_timeout_ms = idle;
                }
            }
        }

        (heartbeat_ms, idle_timeout_ms)
    }
}

fn plugin_source_label(source: PluginSource) -> &'static str {
    match source {
        PluginSource::BuiltIn => "builtin",
        PluginSource::Local => "local",
        PluginSource::GitHub => "github",
    }
}

fn is_semver_newer(current: &str, latest: &str) -> bool {
    let parse_clean = |s: &str| {
        let trimmed = s.trim();
        let stripped = trimmed
            .strip_prefix('v')
            .or_else(|| trimmed.strip_prefix('V'))
            .unwrap_or(trimmed);
        semver::Version::parse(stripped).ok()
    };
    match (parse_clean(current), parse_clean(latest)) {
        (Some(cur), Some(lat)) => lat > cur,
        _ => false,
    }
}

fn update_status_to_dto(status: PluginUpdateStatus) -> PluginUpdateStatusDto {
    PluginUpdateStatusDto {
        plugin_id: status.plugin_id,
        current_version: status.current_version,
        latest_version: status.latest_version,
        has_update: status.has_update,
        checking: status.checking,
        checked_at: status.checked_at,
        download_url: status.download_url,
        error: status.error,
    }
}

struct PreparedPluginValidation {
    manifest: Option<PluginManifest>,
    code: Option<String>,
    errors: Vec<String>,
    warnings: Vec<String>,
    validate_manifest_with_source: bool,
}

fn prepare_plugin_validation_blocking(path: &Path) -> Result<PreparedPluginValidation> {
    if !path.exists() {
        return Ok(PreparedPluginValidation {
            manifest: None,
            code: None,
            errors: vec![format!("Path does not exist: {}", path.display())],
            warnings: Vec::new(),
            validate_manifest_with_source: false,
        });
    }

    if path.is_file() {
        let meta = fs::metadata(path)
            .with_context(|| format!("failed to inspect file {}", path.display()))?;
        if meta.len() > MAX_UNCOMPRESSED_ZIP_BYTES {
            return Ok(PreparedPluginValidation {
                manifest: None,
                code: None,
                errors: vec![format!(
                    "ZIP file exceeds maximum allowed size of {MAX_UNCOMPRESSED_ZIP_BYTES} bytes"
                )],
                warnings: Vec::new(),
                validate_manifest_with_source: false,
            });
        }
        let bytes = fs::read(path)
            .with_context(|| format!("failed to read ZIP file {}", path.display()))?;
        let pkg = match inspect_zip_package(&bytes, VERSION) {
            Ok(pkg) => pkg,
            Err(err) => {
                return Ok(PreparedPluginValidation {
                    manifest: None,
                    code: None,
                    errors: vec![format!("{err:#}")],
                    warnings: Vec::new(),
                    validate_manifest_with_source: false,
                });
            }
        };

        let mut warnings = Vec::new();
        if pkg.readme.is_none() {
            warnings.push("README.md is missing from plugin package".to_string());
        }
        if pkg.manifest.hooks.is_empty() {
            warnings.push(
                "manifest.hooks is empty; plugin will not be invoked for any lifecycle hook"
                    .to_string(),
            );
        }

        return Ok(PreparedPluginValidation {
            manifest: Some(pkg.manifest),
            code: Some(pkg.code),
            errors: Vec::new(),
            warnings,
            validate_manifest_with_source: true,
        });
    }

    if !path.is_dir() {
        return Ok(PreparedPluginValidation {
            manifest: None,
            code: None,
            errors: vec![format!(
                "Path is neither a directory nor a ZIP file: {}",
                path.display()
            )],
            warnings: Vec::new(),
            validate_manifest_with_source: false,
        });
    }

    let mut errors = Vec::new();
    let mut warnings = Vec::new();

    let manifest_path = path.join("manifest.json");
    let parsed_manifest: Option<PluginManifest> = match fs::read_to_string(&manifest_path) {
        Ok(raw) => match serde_json::from_str::<PluginManifest>(&raw) {
            Ok(m) => {
                if let Err(err) = m.validate(VERSION) {
                    errors.push(format!("{err:#}"));
                }
                Some(m)
            }
            Err(err) => {
                errors.push(format!("Failed to parse manifest.json: {err}"));
                None
            }
        },
        Err(err) => {
            errors.push(format!(
                "Missing or unreadable {}: {err}",
                manifest_path.display()
            ));
            None
        }
    };

    let dist_index = path.join("dist").join("index.js");
    let root_index = path.join("index.js");
    let code_path = if dist_index.is_file() {
        Some(dist_index)
    } else if root_index.is_file() {
        Some(root_index)
    } else {
        errors.push("Missing plugin bundle: expected dist/index.js or index.js".to_string());
        None
    };

    let code = match code_path {
        Some(ref p) => match fs::read_to_string(p) {
            Ok(c) if c.trim().is_empty() => {
                errors.push(format!("Plugin bundle {} is empty", p.display()));
                None
            }
            Ok(c) => Some(c),
            Err(err) => {
                errors.push(format!("Failed to read {}: {err}", p.display()));
                None
            }
        },
        None => None,
    };

    if !path.join("README.md").is_file() && !path.join("readme.md").is_file() {
        warnings.push("README.md is missing from plugin directory".to_string());
    }

    if let Some(ref manifest) = parsed_manifest {
        if manifest.hooks.is_empty() {
            warnings.push(
                "manifest.hooks is empty; plugin will not be invoked for any lifecycle hook"
                    .to_string(),
            );
        }
        if let Some(dir_name) = path.file_name().and_then(|n| n.to_str())
            && dir_name != manifest.id
        {
            warnings.push(format!(
                "Directory name '{}' differs from manifest.id '{}'",
                dir_name, manifest.id
            ));
        }
    }

    Ok(PreparedPluginValidation {
        manifest: parsed_manifest,
        code,
        errors,
        warnings,
        validate_manifest_with_source: false,
    })
}

impl PluginManager {
    fn to_summary_dto_with_cache(
        &self,
        plugin: &LoadedPlugin,
        cached_row: Option<UpdateCacheRow>,
    ) -> PluginSummaryDto {
        let id = &plugin.manifest.id;
        let (enabled, global_config) = {
            let cfg = self
                .config
                .read()
                .unwrap_or_else(|poison| poison.into_inner());
            let enabled = !cfg.disabled_plugins.iter().any(|p| p == id);
            let global_config = cfg.plugin_configs.get(id).cloned();
            (enabled, global_config)
        };

        let backups = self.list_plugin_backups(id).unwrap_or_default();
        let checking = self.update_coordinator.is_in_flight(id);
        let update_status = match cached_row {
            Some(row) => {
                let has_update = row
                    .latest_version
                    .as_deref()
                    .is_some_and(|lat| is_semver_newer(&plugin.manifest.version, lat));
                Some(PluginUpdateStatusDto {
                    plugin_id: id.clone(),
                    current_version: plugin.manifest.version.clone(),
                    latest_version: row.latest_version,
                    has_update,
                    checking,
                    checked_at: Some(row.checked_at),
                    download_url: row.download_url,
                    error: row.error,
                })
            }
            None if checking => Some(PluginUpdateStatusDto {
                plugin_id: id.clone(),
                current_version: plugin.manifest.version.clone(),
                latest_version: None,
                has_update: false,
                checking: true,
                checked_at: None,
                download_url: None,
                error: None,
            }),
            None => None,
        };

        let repository = plugin.manifest.repository.as_ref().map(|r| PluginRepositoryDto {
            repo_type: r.repo_type.clone(),
            repo: r.repo.clone(),
            subdir: r.subdir.clone(),
        });

        PluginSummaryDto {
            id: plugin.manifest.id.clone(),
            version: plugin.manifest.version.clone(),
            name: plugin.manifest.name.clone(),
            display_name: plugin.manifest.display_name.clone(),
            description: plugin.manifest.description.clone(),
            author: plugin.manifest.author.clone(),
            tags: plugin.manifest.tags.clone(),
            protocols: plugin.manifest.protocols.clone(),
            hooks: plugin.manifest.hooks.clone(),
            permissions: plugin.manifest.permissions.clone(),
            source: plugin_source_label(plugin.source).to_string(),
            builtin_override: plugin.builtin_override,
            enabled,
            repository,
            config_schema: plugin.manifest.config_schema.clone(),
            default_config: plugin.manifest.default_config.clone(),
            global_config,
            has_readme: plugin.readme.is_some(),
            backups,
            update_status,
        }
    }

    fn to_summary_dto(&self, plugin: &LoadedPlugin) -> PluginSummaryDto {
        let cached_row = self
            .deps
            .db
            .get_update_cache(&plugin.manifest.id)
            .ok()
            .flatten();
        self.to_summary_dto_with_cache(plugin, cached_row)
    }

    async fn to_summary_dto_async(&self, plugin: LoadedPlugin) -> Result<PluginSummaryDto> {
        let manager = self.clone();
        tokio::task::spawn_blocking(move || manager.to_summary_dto(&plugin))
            .await
            .context("build plugin summary task failed")
    }

    fn to_detail_dto(&self, plugin: &LoadedPlugin) -> PluginDetailDto {
        PluginDetailDto {
            summary: self.to_summary_dto(plugin),
            readme: plugin.readme.clone(),
        }
    }

    async fn validate_plugin_path(&self, path: &Path) -> Result<PluginValidationDto> {
        let path_buf = path.to_path_buf();
        let mut prepared =
            tokio::task::spawn_blocking(move || prepare_plugin_validation_blocking(&path_buf))
                .await
                .context("plugin validation inspection task failed")??;

        if let (Some(manifest), Some(code)) = (&prepared.manifest, &prepared.code) {
            if prepared.validate_manifest_with_source {
                if let Err(err) = self.validate_plugin_source(manifest, code).await {
                    prepared.errors.push(format!("{err:#}"));
                }
            } else if let Err(err) = self.pool.validate_plugin_code(&manifest.id, code).await {
                prepared
                    .errors
                    .push(format!("QuickJS sandbox validation failed: {err:#}"));
            }
        }

        Ok(PluginValidationDto {
            valid: prepared.errors.is_empty(),
            manifest: prepared
                .manifest
                .as_ref()
                .and_then(|m| serde_json::to_value(m).ok()),
            errors: prepared.errors,
            warnings: prepared.warnings,
        })
    }
}

#[async_trait]
impl PluginAdmin for PluginManager {
    fn list_plugins(&self) -> Vec<PluginSummaryDto> {
        let loaded = PluginManager::list_plugins(self);
        let mut cache_map: HashMap<String, UpdateCacheRow> = self
            .deps
            .db
            .list_update_cache()
            .unwrap_or_default()
            .into_iter()
            .map(|row| (row.plugin_id.clone(), row))
            .collect();
        loaded
            .iter()
            .map(|p| {
                let cached = cache_map.remove(&p.manifest.id);
                self.to_summary_dto_with_cache(p, cached)
            })
            .collect()
    }

    fn get_plugin(&self, id: &str) -> Option<PluginDetailDto> {
        PluginManager::get_plugin(self, id).map(|p| self.to_detail_dto(&p))
    }

    fn pool_metrics(&self) -> PoolMetricsDto {
        let m = PluginManager::pool_metrics(self);
        PoolMetricsDto {
            pool_size: m.pool_size,
            active_workers: m.active_workers,
            total_invocations: m.total_invocations,
            rotations: m.rotations,
            timeouts: m.timeouts,
            errors: m.errors,
        }
    }

    async fn reload_all(&self) -> Result<usize> {
        let manager = self.clone();
        tokio::task::spawn_blocking(move || -> Result<usize> {
            PluginManager::reload_all(&manager)?;
            Ok(PluginManager::list_plugins(&manager).len())
        })
        .await
        .context("reload_all task failed")?
    }

    async fn reload_plugin(&self, id: &str) -> Result<PluginSummaryDto> {
        let manager = self.clone();
        let id_owned = id.to_string();
        tokio::task::spawn_blocking(move || -> Result<PluginSummaryDto> {
            PluginManager::reload_plugin(&manager, &id_owned)?;
            let loaded = PluginManager::get_plugin(&manager, &id_owned)
                .ok_or_else(|| anyhow!("plugin '{id_owned}' not found after reload"))?;
            Ok(manager.to_summary_dto(&loaded))
        })
        .await
        .context("reload_plugin task failed")?
    }

    async fn export_plugin_zip(&self, id: &str) -> Result<(String, Vec<u8>)> {
        let manager = self.clone();
        let id_owned = id.to_string();
        tokio::task::spawn_blocking(move || -> Result<(String, Vec<u8>)> {
            let plugin = PluginManager::get_plugin(&manager, &id_owned)
                .ok_or_else(|| anyhow!("plugin '{id_owned}' not found"))?;
            let bytes = pack_plugin_to_zip(&plugin)?;
            let filename = format!("{}-{}.zip", plugin.manifest.id, plugin.manifest.version);
            Ok((filename, bytes))
        })
        .await
        .context("export_plugin_zip task failed")?
    }

    async fn install_from_zip(
        &self,
        zip_bytes: Vec<u8>,
        overwrite: bool,
    ) -> Result<PluginSummaryDto> {
        let loaded = self.install_from_zip_owned(zip_bytes, overwrite).await?;
        self.to_summary_dto_async(loaded).await
    }

    async fn install_from_github(
        &self,
        spec: &str,
        overwrite: bool,
    ) -> Result<PluginSummaryDto> {
        let loaded = PluginManager::install_from_github(self, spec, overwrite).await?;
        self.to_summary_dto_async(loaded).await
    }

    async fn check_updates(&self, force: bool, blocking: bool) -> Vec<PluginUpdateStatusDto> {
        let statuses = if blocking {
            PluginManager::check_updates(self, force).await
        } else {
            let manager = self.clone();
            tokio::task::spawn_blocking(move || manager.trigger_background_update_check(force))
                .await
                .unwrap_or_default()
        };
        statuses.into_iter().map(update_status_to_dto).collect()
    }

    async fn update_plugin(&self, id: &str) -> Result<PluginSummaryDto> {
        let loaded = self.update_plugin_from_github(id).await?;
        self.to_summary_dto_async(loaded).await
    }

    async fn rollback_plugin(
        &self,
        id: &str,
        version: Option<&str>,
    ) -> Result<PluginSummaryDto> {
        let loaded = PluginManager::rollback_plugin(self, id, version).await?;
        self.to_summary_dto_async(loaded).await
    }

    async fn validate_plugin_dir_or_zip(&self, path: &Path) -> Result<PluginValidationDto> {
        self.validate_plugin_path(path).await
    }

    fn sdk_overview(&self) -> Value {
        builtin_sdk_overview()
    }

    fn sdk_types(&self) -> String {
        SDK_TYPES_DTS.to_string()
    }

    fn sdk_manifest_schema(&self) -> Value {
        builtin_sdk_manifest_schema()
    }

    fn sdk_examples(&self) -> Vec<SdkExampleDto> {
        builtin_sdk_examples()
    }

    fn sdk_example(&self, id: &str) -> Option<SdkExampleDto> {
        builtin_sdk_example(id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rquickjs::{AsyncContext, AsyncRuntime};

    #[tokio::test]
    async fn rquickjs_async_runtime_smoke_test() {
        assert_eq!(VERSION, firefly_core::VERSION);
        let runtime = AsyncRuntime::new().expect("create QuickJS AsyncRuntime");
        let context = AsyncContext::full(&runtime)
            .await
            .expect("create QuickJS AsyncContext");
        let sum: i32 = context
            .with(|ctx| ctx.eval::<i32, _>("1 + 1"))
            .await
            .expect("evaluate JS expression");
        assert_eq!(sum, 2);
    }
}
