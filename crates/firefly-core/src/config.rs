//! Application configuration, site definitions, atomic persistence with rolling
//! backups, and runtime discovery (`runtime.json`).

use std::collections::HashMap;
use std::fs;
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::{Context, Result};
use chrono::Utc;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

const MAX_CONFIG_BACKUPS: usize = 5;
const DEFAULT_PROXY_HOST: &str = "127.0.0.1";
const DEFAULT_PROXY_PORT: u16 = 17890;
const DEFAULT_CONTROL_PORT: u16 = 17891;
const DEFAULT_LOG_RETENTION_DAYS: u32 = 7;
const DEFAULT_LOG_MAX_ROWS: usize = 20_000;
const DEFAULT_MAX_REQUEST_BODY_BYTES: usize = 32 * 1024 * 1024;

static BACKUP_SEQ: AtomicU64 = AtomicU64::new(0);

/// Returns the Firefly data directory.
///
/// Uses the `FIREFLY_DATA_DIR` environment variable when set and non-empty;
/// otherwise falls back to `<home>/.firefly` (or `./.firefly` if home cannot be determined).
pub fn default_data_dir() -> PathBuf {
    if let Ok(raw) = std::env::var("FIREFLY_DATA_DIR") {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    dirs::home_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join(".firefly")
}

/// How Firefly authenticates upstream requests for a site.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuthMode {
    /// Forward client authentication headers (`Authorization`, `x-api-key`, `x-goog-api-key`) untouched.
    #[default]
    Passthrough,
    /// Inject the site's stored `api_key` into upstream authentication headers.
    UseSiteKey,
}

fn default_true() -> bool {
    true
}

fn default_json_object() -> Value {
    Value::Object(Map::new())
}

/// Masks a secret string so the raw value is never exposed to logs or UI responses.
pub fn mask_secret(secret: &str) -> String {
    let chars: Vec<char> = secret.chars().collect();
    if chars.is_empty() {
        return String::new();
    }
    if chars.len() <= 8 {
        return "****".to_string();
    }
    let prefix: String = chars.iter().take(4).collect();
    let suffix: String = chars.iter().skip(chars.len() - 4).collect();
    format!("{prefix}****{suffix}")
}

/// Ordered plugin binding attached to a specific site.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SitePluginBinding {
    #[serde(alias = "pluginId")]
    pub plugin_id: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_json_object")]
    pub config: Value,
}

/// Upstream site configuration.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SiteConfig {
    pub id: String,
    pub name: String,
    pub base_url: String,
    #[serde(default)]
    pub protocols: Vec<String>,
    #[serde(default)]
    pub auth_mode: AuthMode,
    #[serde(default)]
    pub api_key: Option<String>,
    #[serde(default)]
    pub proxy_url: Option<String>,
    #[serde(default)]
    pub plugins: Vec<SitePluginBinding>,
}

/// Redacted view of a [`SiteConfig`] safe for logs, CLI output, and Control API responses.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SitePublicView {
    pub id: String,
    pub name: String,
    pub base_url: String,
    pub protocols: Vec<String>,
    pub auth_mode: AuthMode,
    pub has_api_key: bool,
    pub api_key_masked: Option<String>,
    pub proxy_url: Option<String>,
    pub plugins: Vec<SitePluginBinding>,
}

impl SiteConfig {
    /// Builds a sanitized public view that omits the raw `api_key`.
    pub fn public_view(&self) -> SitePublicView {
        let non_empty_key = self
            .api_key
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());

        SitePublicView {
            id: self.id.clone(),
            name: self.name.clone(),
            base_url: self.base_url.clone(),
            protocols: self.protocols.clone(),
            auth_mode: self.auth_mode,
            has_api_key: non_empty_key.is_some(),
            api_key_masked: non_empty_key.map(mask_secret),
            proxy_url: self.proxy_url.clone(),
            plugins: self.plugins.clone(),
        }
    }

    /// Serializes a sanitized JSON representation that never exposes the raw `api_key`.
    pub fn sanitized(&self) -> Value {
        serde_json::to_value(self.public_view()).unwrap_or_else(|_| Value::Object(Map::new()))
    }
}

/// Top-level Firefly application configuration persisted in `config.json`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    pub proxy_host: String,
    pub proxy_port: u16,
    pub control_port: u16,
    pub default_proxy_url: Option<String>,
    pub lightweight_tray_mode: bool,
    pub launch_at_login: bool,
    pub github_token: Option<String>,
    pub log_retention_days: u32,
    pub log_max_rows: usize,
    pub max_request_body_bytes: usize,
    pub active_site_id: Option<String>,
    pub sites: Vec<SiteConfig>,
    pub plugin_configs: HashMap<String, Value>,
    pub disabled_plugins: Vec<String>,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            proxy_host: DEFAULT_PROXY_HOST.to_string(),
            proxy_port: DEFAULT_PROXY_PORT,
            control_port: DEFAULT_CONTROL_PORT,
            default_proxy_url: None,
            lightweight_tray_mode: true,
            launch_at_login: false,
            github_token: None,
            log_retention_days: DEFAULT_LOG_RETENTION_DAYS,
            log_max_rows: DEFAULT_LOG_MAX_ROWS,
            max_request_body_bytes: DEFAULT_MAX_REQUEST_BODY_BYTES,
            active_site_id: None,
            sites: Vec::new(),
            plugin_configs: HashMap::new(),
            disabled_plugins: Vec::new(),
        }
    }
}

impl AppConfig {
    /// Returns a sanitized JSON view of the application configuration with all secrets masked.
    pub fn sanitized(&self) -> Value {
        let non_empty_gh = self
            .github_token
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());

        serde_json::json!({
            "proxy_host": self.proxy_host,
            "proxy_port": self.proxy_port,
            "control_port": self.control_port,
            "default_proxy_url": self.default_proxy_url,
            "lightweight_tray_mode": self.lightweight_tray_mode,
            "launch_at_login": self.launch_at_login,
            "has_github_token": non_empty_gh.is_some(),
            "github_token_masked": non_empty_gh.map(mask_secret),
            "log_retention_days": self.log_retention_days,
            "log_max_rows": self.log_max_rows,
            "max_request_body_bytes": self.max_request_body_bytes,
            "active_site_id": self.active_site_id,
            "sites": self.sites.iter().map(SiteConfig::public_view).collect::<Vec<_>>(),
            "plugin_configs": self.plugin_configs,
            "disabled_plugins": self.disabled_plugins,
        })
    }
}

/// Manages atomic persistence and rolling backups of `config.json`.
#[derive(Debug, Clone)]
pub struct ConfigStore {
    data_dir: PathBuf,
}

impl ConfigStore {
    pub fn new(data_dir: PathBuf) -> Self {
        Self { data_dir }
    }

    pub fn data_dir(&self) -> &Path {
        &self.data_dir
    }

    pub fn config_path(&self) -> PathBuf {
        self.data_dir.join("config.json")
    }

    pub fn backups_dir(&self) -> PathBuf {
        self.data_dir.join("backups")
    }

    /// Loads `config.json`, or returns [`AppConfig::default()`] if the file does not exist yet.
    pub fn load_or_default(&self) -> Result<AppConfig> {
        let path = self.config_path();
        match fs::read_to_string(&path) {
            Ok(content) => serde_json::from_str(&content)
                .with_context(|| format!("failed to parse config file {}", path.display())),
            Err(err) if err.kind() == ErrorKind::NotFound => Ok(AppConfig::default()),
            Err(err) => Err(err).with_context(|| format!("failed to read {}", path.display())),
        }
    }

    /// Atomically saves `cfg` to `config.json`, backing up any existing config into
    /// `backups/` and retaining at most 5 newest backups.
    pub fn save(&self, cfg: &AppConfig) -> Result<()> {
        let backups_dir = self.backups_dir();
        fs::create_dir_all(&self.data_dir).with_context(|| {
            format!(
                "failed to create data directory {}",
                self.data_dir.display()
            )
        })?;
        fs::create_dir_all(&backups_dir).with_context(|| {
            format!(
                "failed to create backups directory {}",
                backups_dir.display()
            )
        })?;

        let serialized =
            serde_json::to_string_pretty(cfg).context("failed to serialize AppConfig")?;
        let config_path = self.config_path();

        let tmp_path = write_and_sync_temp_file(&config_path, serialized.as_bytes())?;

        let backed_up = if config_path.exists() {
            let nanos = Utc::now().timestamp_nanos_opt().unwrap_or(0).max(0);
            let seq = BACKUP_SEQ.fetch_add(1, Ordering::Relaxed);
            let backup_name = format!("config-{nanos:020}-{seq:04}.json");
            let backup_path = backups_dir.join(backup_name);
            if let Err(err) = fs::copy(&config_path, &backup_path).with_context(|| {
                format!(
                    "failed to back up {} to {}",
                    config_path.display(),
                    backup_path.display()
                )
            }) {
                let _ = fs::remove_file(&tmp_path);
                return Err(err);
            }
            true
        } else {
            false
        };

        rename_temp_file(&tmp_path, &config_path)?;

        if backed_up {
            prune_backups(&backups_dir, MAX_CONFIG_BACKUPS)?;
        }

        Ok(())
    }
}

/// Active runtime metadata written to `runtime.json` for local Control API discovery.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuntimeInfo {
    pub proxy_host: String,
    pub proxy_port: u16,
    pub control_port: u16,
    pub pid: u32,
    pub token: String,
    pub started_at: String,
}

impl RuntimeInfo {
    /// Generates a new [`RuntimeInfo`] with a cryptographically random 64-char hex bearer token.
    pub fn generate(proxy_host: impl Into<String>, proxy_port: u16, control_port: u16) -> Self {
        let mut bytes = [0u8; 32];
        rand::rng().fill_bytes(&mut bytes);
        let mut token = String::with_capacity(64);
        for b in bytes {
            use std::fmt::Write as _;
            let _ = write!(&mut token, "{b:02x}");
        }

        Self {
            proxy_host: proxy_host.into(),
            proxy_port,
            control_port,
            pid: std::process::id(),
            token,
            started_at: Utc::now().to_rfc3339(),
        }
    }

    /// Convenience constructor bound to `127.0.0.1`.
    pub fn generate_local(proxy_port: u16, control_port: u16) -> Self {
        Self::generate(DEFAULT_PROXY_HOST, proxy_port, control_port)
    }

    /// Returns `<data_dir>/runtime.json`.
    pub fn path_in_dir(data_dir: &Path) -> PathBuf {
        data_dir.join("runtime.json")
    }

    /// Atomically writes `runtime.json` inside `data_dir`.
    pub fn write_to_dir(&self, data_dir: &Path) -> Result<()> {
        fs::create_dir_all(data_dir)
            .with_context(|| format!("failed to create directory {}", data_dir.display()))?;
        let serialized =
            serde_json::to_string_pretty(self).context("failed to serialize RuntimeInfo")?;
        atomic_write_file(&Self::path_in_dir(data_dir), serialized.as_bytes())
    }

    /// Reads and parses `runtime.json` from `data_dir`.
    pub fn read_from_dir(data_dir: &Path) -> Result<Self> {
        let path = Self::path_in_dir(data_dir);
        let content = fs::read_to_string(&path)
            .with_context(|| format!("failed to read runtime info {}", path.display()))?;
        serde_json::from_str(&content)
            .with_context(|| format!("failed to parse runtime info {}", path.display()))
    }

    /// Removes `runtime.json` from `data_dir`, ignoring missing files.
    pub fn remove_from_dir(data_dir: &Path) {
        let path = Self::path_in_dir(data_dir);
        if let Err(err) = fs::remove_file(&path)
            && err.kind() != ErrorKind::NotFound
        {
            tracing::warn!(path = %path.display(), error = %err, "failed to remove runtime.json");
        }
    }
}

fn prune_backups(backups_dir: &Path, max_keep: usize) -> Result<()> {
    let mut entries: Vec<(String, PathBuf)> = Vec::new();
    for entry in fs::read_dir(backups_dir)
        .with_context(|| format!("failed to list backups in {}", backups_dir.display()))?
    {
        let entry = entry?;
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if name.starts_with("config-") && name.ends_with(".json") {
            entries.push((name.to_string(), path));
        }
    }

    if entries.len() <= max_keep {
        return Ok(());
    }

    // Sort newest first by lexicographical timestamp-prefixed filename.
    entries.sort_by(|a, b| b.0.cmp(&a.0));
    for (_, old_path) in entries.into_iter().skip(max_keep) {
        if let Err(err) = fs::remove_file(&old_path)
            && err.kind() != ErrorKind::NotFound
        {
            return Err(err).with_context(|| {
                format!("failed to remove old backup {}", old_path.display())
            });
        }
    }
    Ok(())
}

/// Writes `content` to `<target>.tmp`, sets `0o600` permissions on Unix, calls
/// `sync_all()`, and closes the handle before returning the temp file path.
fn write_and_sync_temp_file(target: &Path, content: &[u8]) -> Result<PathBuf> {
    let mut tmp_os = target.as_os_str().to_os_string();
    tmp_os.push(".tmp");
    let tmp_path = PathBuf::from(tmp_os);

    let write_result: Result<()> = (|| {
        let mut opts = fs::OpenOptions::new();
        opts.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }

        let mut file = opts
            .open(&tmp_path)
            .with_context(|| format!("failed to create temp file {}", tmp_path.display()))?;

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            file.set_permissions(fs::Permissions::from_mode(0o600))
                .with_context(|| {
                    format!("failed to set 0600 permissions on {}", tmp_path.display())
                })?;
        }

        file.write_all(content)
            .with_context(|| format!("failed to write temp file {}", tmp_path.display()))?;
        file.sync_all()
            .with_context(|| format!("failed to sync temp file {}", tmp_path.display()))?;
        Ok(())
    })();

    if let Err(err) = write_result {
        let _ = fs::remove_file(&tmp_path);
        return Err(err);
    }

    Ok(tmp_path)
}

#[cfg(windows)]
fn try_rename(tmp_path: &Path, target: &Path) -> std::io::Result<()> {
    let mut last_err = match fs::rename(tmp_path, target) {
        Ok(()) => return Ok(()),
        Err(err) => err,
    };

    // On Windows, replacing an existing file can momentarily fail if an AV scanner
    // or another reader holds a handle; retry with exponential backoff without ever
    // deleting `target`.
    for delay_ms in [10u64, 20, 40, 80, 160] {
        std::thread::sleep(std::time::Duration::from_millis(delay_ms));
        match fs::rename(tmp_path, target) {
            Ok(()) => return Ok(()),
            Err(err) => last_err = err,
        }
    }

    Err(last_err)
}

#[cfg(not(windows))]
fn try_rename(tmp_path: &Path, target: &Path) -> std::io::Result<()> {
    fs::rename(tmp_path, target)
}

/// Atomically renames `tmp_path` onto `target`, cleaning up `tmp_path` on failure
/// without ever removing `target`.
fn rename_temp_file(tmp_path: &Path, target: &Path) -> Result<()> {
    if let Err(rename_err) = try_rename(tmp_path, target) {
        let _ = fs::remove_file(tmp_path);
        return Err(rename_err).with_context(|| {
            format!(
                "failed to replace {} with {}",
                target.display(),
                tmp_path.display()
            )
        });
    }
    Ok(())
}

/// Writes `content` to `<target>.tmp`, calls `sync_all()`, closes the handle,
/// and replaces `target` safely across POSIX and Windows.
pub(crate) fn atomic_write_file(target: &Path, content: &[u8]) -> Result<()> {
    let tmp_path = write_and_sync_temp_file(target, content)?;
    rename_temp_file(&tmp_path, target)
}
