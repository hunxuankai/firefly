//! Plugin manifest schema, validation, and zero-overhead static pre-filtering.

use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use firefly_core::protocol::Protocol;
use semver::Version;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

/// Supported plugin manifest format version.
pub const SUPPORTED_MANIFEST_VERSION: u32 = 1;

/// Valid protocol identifiers accepted in `manifest.protocols`.
pub const VALID_PROTOCOLS: &[&str] = &["openai", "anthropic", "gemini", "*"];

/// Valid plugin lifecycle hooks accepted in `manifest.hooks`.
pub const VALID_HOOKS: &[&str] = &[
    "onRequest",
    "classifyAttempt",
    "onResponseHeaders",
    "onSseEvent",
    "onResponseBody",
    "onEnrichDiagnostics",
];

/// Valid host capability permissions accepted in `manifest.permissions`.
pub const VALID_PERMISSIONS: &[&str] = &[
    "upstream_fetch",
    "site_auth_delegate",
    "storage",
    "fs_read_whitelist",
];

fn default_json_object() -> Value {
    Value::Object(Map::new())
}

/// Optional HTTP method and path-prefix match filter evaluated before entering QuickJS.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginMatchRule {
    #[serde(default)]
    pub methods: Vec<String>,
    #[serde(rename = "pathPrefixes", default)]
    pub path_prefixes: Vec<String>,
}

/// Optional upstream repository metadata for GitHub plugin distribution and update checks.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginRepository {
    #[serde(rename = "type")]
    pub repo_type: String,
    pub repo: String,
    #[serde(default)]
    pub subdir: Option<String>,
}

/// Declarative metadata and capability manifest loaded from `manifest.json`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PluginManifest {
    #[serde(rename = "manifestVersion")]
    pub manifest_version: u32,
    pub id: String,
    pub version: String,
    #[serde(rename = "minHostVersion", default)]
    pub min_host_version: Option<String>,
    pub name: String,
    #[serde(rename = "displayName")]
    pub display_name: String,
    pub description: String,
    #[serde(default)]
    pub author: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub protocols: Vec<String>,
    #[serde(rename = "match", default)]
    pub match_rule: Option<PluginMatchRule>,
    #[serde(default)]
    pub hooks: Vec<String>,
    #[serde(default)]
    pub permissions: Vec<String>,
    #[serde(default)]
    pub repository: Option<PluginRepository>,
    #[serde(rename = "configSchema", default = "default_json_object")]
    pub config_schema: Value,
    #[serde(rename = "defaultConfig", default = "default_json_object")]
    pub default_config: Value,
}

impl PluginManifest {
    /// Validates manifest schema, SemVer versions, host compatibility, hooks, and permissions.
    pub fn validate(&self, host_version: &str) -> Result<()> {
        if self.manifest_version != SUPPORTED_MANIFEST_VERSION {
            bail!(
                "unsupported manifestVersion {}: expected {}",
                self.manifest_version,
                SUPPORTED_MANIFEST_VERSION
            );
        }

        if !is_valid_plugin_id(&self.id) {
            bail!(
                "invalid plugin id '{}': must match ^[a-z0-9][a-z0-9-]{{0,63}}$",
                self.id
            );
        }

        Version::parse(&self.version)
            .with_context(|| format!("invalid plugin SemVer version '{}'", self.version))?;

        if let Some(min_ver_raw) = self.min_host_version.as_deref() {
            let min_ver = Version::parse(min_ver_raw)
                .with_context(|| format!("invalid minHostVersion '{min_ver_raw}'"))?;
            let host_ver = Version::parse(host_version)
                .with_context(|| format!("invalid host version '{host_version}'"))?;
            if host_ver < min_ver {
                bail!(
                    "plugin '{}' requires host version >= {}, but current host is {}",
                    self.id,
                    min_ver,
                    host_ver
                );
            }
        }

        if self.name.trim().is_empty() {
            bail!("plugin '{}' must have a non-empty name", self.id);
        }
        if self.display_name.trim().is_empty() {
            bail!("plugin '{}' must have a non-empty displayName", self.id);
        }
        if self.description.trim().is_empty() {
            bail!("plugin '{}' must have a non-empty description", self.id);
        }

        if self.protocols.is_empty() {
            bail!("plugin '{}' must declare at least one protocol", self.id);
        }
        for proto in &self.protocols {
            if !VALID_PROTOCOLS.contains(&proto.as_str()) {
                bail!(
                    "plugin '{}' declares unsupported protocol '{}'",
                    self.id,
                    proto
                );
            }
        }

        for hook in &self.hooks {
            if !VALID_HOOKS.contains(&hook.as_str()) {
                bail!("plugin '{}' declares unsupported hook '{}'", self.id, hook);
            }
        }

        for perm in &self.permissions {
            if !VALID_PERMISSIONS.contains(&perm.as_str()) {
                bail!(
                    "plugin '{}' declares unsupported permission '{}'",
                    self.id,
                    perm
                );
            }
        }

        if let Some(repo) = &self.repository {
            if repo.repo_type != "github" {
                bail!(
                    "plugin '{}' declares unsupported repository type '{}'",
                    self.id,
                    repo.repo_type
                );
            }
            if repo.repo.trim().is_empty() {
                bail!(
                    "plugin '{}' repository.repo must be non-empty",
                    self.id
                );
            }
        }

        Ok(())
    }

    /// Pure in-memory static pre-filter evaluated BEFORE acquiring a QuickJS worker.
    ///
    /// Returns `false` if the request does not match declared protocols, HTTP methods,
    /// or path prefixes, ensuring QuickJS is never entered on non-matching traffic.
    pub fn matches_request(&self, protocol: Protocol, method: &str, path: &str) -> bool {
        let proto_str = protocol.as_str();
        let proto_ok = self
            .protocols
            .iter()
            .any(|p| p == "*" || p.eq_ignore_ascii_case(proto_str));
        if !proto_ok {
            return false;
        }

        if let Some(rule) = &self.match_rule {
            if !rule.methods.is_empty()
                && !rule
                    .methods
                    .iter()
                    .any(|m| m.eq_ignore_ascii_case(method))
            {
                return false;
            }

            if !rule.path_prefixes.is_empty() {
                let path_only = path.split(['?', '#']).next().unwrap_or(path);
                if !rule
                    .path_prefixes
                    .iter()
                    .any(|prefix| path_only.starts_with(prefix.as_str()))
                {
                    return false;
                }
            }
        }

        true
    }

    /// Returns `true` if `hook` is declared in `manifest.hooks`.
    pub fn has_hook(&self, hook: &str) -> bool {
        self.hooks.iter().any(|h| h == hook)
    }

    /// Returns `true` if `perm` is declared in `manifest.permissions`.
    pub fn has_permission(&self, perm: &str) -> bool {
        self.permissions.iter().any(|p| p == perm)
    }
}

/// Origin of a loaded plugin.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PluginSource {
    BuiltIn,
    Local,
    GitHub,
}

/// A validated plugin loaded into memory and ready for QuickJS execution.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LoadedPlugin {
    pub manifest: PluginManifest,
    pub source: PluginSource,
    pub code: String,
    pub readme: Option<String>,
    pub dir_path: Option<PathBuf>,
    pub builtin_override: bool,
}

impl LoadedPlugin {
    /// Returns a deterministic SHA-256 hex digest identifying this plugin's loaded code revision.
    pub fn code_hash(&self) -> String {
        let mut hasher = Sha256::new();
        hasher.update(self.manifest.id.as_bytes());
        hasher.update(b"\0");
        hasher.update(self.manifest.version.as_bytes());
        hasher.update(b"\0");
        hasher.update(self.code.as_bytes());
        let digest = hasher.finalize();
        let mut out = String::with_capacity(64);
        for b in digest {
            use std::fmt::Write as _;
            let _ = write!(&mut out, "{b:02x}");
        }
        out
    }
}

/// Validates that `id` is a safe plugin slug (`^[a-z0-9][a-z0-9-]{0,63}$`).
pub fn is_valid_plugin_id(id: &str) -> bool {
    let bytes = id.as_bytes();
    if bytes.is_empty() || bytes.len() > 64 {
        return false;
    }
    let first = bytes[0];
    if !(first.is_ascii_lowercase() || first.is_ascii_digit()) {
        return false;
    }
    bytes[1..]
        .iter()
        .all(|&b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}
