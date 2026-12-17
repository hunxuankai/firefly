//! Pure-HTTPS GitHub plugin installer (Releases ZIP + Raw subdir fallback) and
//! non-blocking async update checker with SQLite debounce cache and LiveEvent streaming.
//!
//! Never spawns the `gh` CLI or any external subprocess.

use std::collections::HashSet;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use chrono::{DateTime, Utc};
use firefly_core::db::{Database, UpdateCacheRow, now_utc_timestamp};
use firefly_core::live::{LiveEvent, LiveStateManager};
use futures::StreamExt;
use reqwest::header::{ACCEPT, AUTHORIZATION, HeaderMap, HeaderValue};
use semver::Version;
use serde::{Deserialize, Serialize};
use tokio::sync::Semaphore;
use url::Url;

use crate::manifest::{LoadedPlugin, PluginManifest, PluginRepository};
use crate::package::{
    ExtractedPluginPackage, MAX_UNCOMPRESSED_ZIP_BYTES, inspect_zip_package,
};

/// Default GitHub REST API base URL.
pub const DEFAULT_GITHUB_API_BASE_URL: &str = "https://api.github.com";

/// Default GitHub raw content base URL.
pub const DEFAULT_GITHUB_RAW_BASE_URL: &str = "https://raw.githubusercontent.com";

/// HTTP `User-Agent` sent on all GitHub requests.
pub const GITHUB_USER_AGENT: &str = "firefly-plugin-manager/0.1";

/// Default per-request timeout for update checks (8 seconds).
pub const DEFAULT_UPDATE_CHECK_TIMEOUT: Duration = Duration::from_secs(8);

/// Default timeout for plugin archive / file downloads (30 seconds).
pub const DEFAULT_DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(30);

/// Default update check debounce cache TTL (10 minutes = 600 seconds).
pub const DEFAULT_CACHE_TTL_SECS: i64 = 600;

/// Maximum concurrent remote update check requests.
pub const MAX_CONCURRENT_UPDATE_CHECKS: usize = 4;

/// Maximum raw file size downloaded during raw fallback (4 MiB).
const MAX_RAW_FILE_BYTES: u64 = 4 * 1024 * 1024;

/// Coordinates concurrent plugin update checks across calls:
/// - Deduplicates in-flight background checks per `plugin_id` so overlapping triggers never double-fetch.
/// - Enforces a global concurrency cap ([`MAX_CONCURRENT_UPDATE_CHECKS`] = 4) via a shared [`Semaphore`].
#[derive(Clone, Debug)]
pub struct UpdateCoordinator {
    in_flight: Arc<Mutex<HashSet<String>>>,
    semaphore: Arc<Semaphore>,
}

impl Default for UpdateCoordinator {
    fn default() -> Self {
        Self::new(MAX_CONCURRENT_UPDATE_CHECKS)
    }
}

impl UpdateCoordinator {
    /// Creates a new [`UpdateCoordinator`] with the given maximum concurrency limit.
    pub fn new(max_concurrency: usize) -> Self {
        Self {
            in_flight: Arc::new(Mutex::new(HashSet::new())),
            semaphore: Arc::new(Semaphore::new(max_concurrency.max(1))),
        }
    }

    /// Returns `true` if an update check for `plugin_id` is currently in flight.
    pub fn is_in_flight(&self, plugin_id: &str) -> bool {
        self.in_flight
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .contains(plugin_id)
    }

    /// Atomically claims `plugin_id` as in-flight if not already running.
    fn try_claim(&self, plugin_id: &str) -> Option<InFlightGuard> {
        let mut set = self
            .in_flight
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        if set.insert(plugin_id.to_string()) {
            Some(InFlightGuard {
                plugin_id: plugin_id.to_string(),
                in_flight: self.in_flight.clone(),
            })
        } else {
            None
        }
    }

    /// Returns a cloned handle to the shared concurrency semaphore.
    pub fn semaphore(&self) -> Arc<Semaphore> {
        self.semaphore.clone()
    }
}

struct InFlightGuard {
    plugin_id: String,
    in_flight: Arc<Mutex<HashSet<String>>>,
}

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        let mut set = self
            .in_flight
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        set.remove(&self.plugin_id);
    }
}

/// Configuration for pure-HTTPS GitHub installation and update checks.
#[derive(Debug, Clone)]
pub struct GitHubConfig {
    pub api_base_url: String,
    pub raw_base_url: String,
    pub proxy_url: Option<String>,
    pub token: Option<String>,
    /// Per-source timeout used for update checks (default: 8s).
    pub request_timeout: Duration,
    /// Timeout used for archive and file downloads (default: 30s).
    pub download_timeout: Duration,
    /// SQLite update-cache debounce TTL in seconds (default: 600 = 10 min).
    pub cache_ttl_secs: i64,
}

impl Default for GitHubConfig {
    fn default() -> Self {
        Self {
            api_base_url: DEFAULT_GITHUB_API_BASE_URL.to_string(),
            raw_base_url: DEFAULT_GITHUB_RAW_BASE_URL.to_string(),
            proxy_url: None,
            token: None,
            request_timeout: DEFAULT_UPDATE_CHECK_TIMEOUT,
            download_timeout: DEFAULT_DOWNLOAD_TIMEOUT,
            cache_ttl_secs: DEFAULT_CACHE_TTL_SECS,
        }
    }
}

/// Parsed and strictly validated GitHub plugin source specification.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitHubSourceSpec {
    pub owner: String,
    pub repo_name: String,
    /// Canonical `"owner/repo"` identifier.
    pub repo: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subdir: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tag: Option<String>,
}

impl GitHubSourceSpec {
    /// Parses a user-supplied GitHub plugin source specification.
    ///
    /// Accepted formats:
    /// - `owner/repo`
    /// - `owner/repo/plugins/foo`
    /// - `owner/repo:plugins/foo`
    /// - `https://github.com/owner/repo`
    /// - `https://github.com/owner/repo/tree/<ref>/<subdir>`
    /// - `https://github.com/owner/repo/releases/tag/<tag>`
    pub fn parse(input: &str) -> Result<Self> {
        let trimmed = input.trim();
        if trimmed.is_empty() {
            bail!("GitHub source specification must not be empty");
        }

        if trimmed.starts_with("https://") || trimmed.starts_with("http://") {
            return Self::parse_url(trimmed);
        }

        // Handle `owner/repo:subdir` syntax.
        if let Some((repo_part, subdir_part)) = trimmed.split_once(':') {
            let mut segments = repo_part.split('/');
            let owner = segments
                .next()
                .ok_or_else(|| anyhow!("invalid GitHub spec '{trimmed}': missing owner"))?;
            let repo_name = segments
                .next()
                .ok_or_else(|| anyhow!("invalid GitHub spec '{trimmed}': missing repo"))?;
            if segments.next().is_some() {
                bail!("invalid GitHub spec '{trimmed}': unexpected extra path before ':'");
            }
            let subdir = normalize_and_validate_subdir(subdir_part)?;
            return Self::build(owner, repo_name, Some(subdir), None);
        }

        // Handle `owner/repo` or `owner/repo/sub/dir`.
        let parts: Vec<&str> = trimmed.trim_end_matches('/').split('/').collect();
        if parts.len() < 2 {
            bail!(
                "invalid GitHub spec '{trimmed}': expected 'owner/repo', 'owner/repo/subdir', or a https://github.com/... URL"
            );
        }

        let owner = parts[0];
        let repo_name = parts[1].strip_suffix(".git").unwrap_or(parts[1]);
        let subdir = if parts.len() > 2 {
            Some(normalize_and_validate_subdir(&parts[2..].join("/"))?)
        } else {
            None
        };

        Self::build(owner, repo_name, subdir, None)
    }

    /// Builds a [`GitHubSourceSpec`] from a plugin manifest's [`PluginRepository`].
    pub fn from_repository(repo: &PluginRepository) -> Result<Self> {
        if repo.repo_type != "github" {
            bail!(
                "unsupported repository type '{}': expected 'github'",
                repo.repo_type
            );
        }
        let mut spec = Self::parse(&repo.repo)?;
        if let Some(sub) = repo
            .subdir
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            spec.subdir = Some(normalize_and_validate_subdir(sub)?);
        }
        Ok(spec)
    }

    /// Converts this spec into a [`PluginRepository`] metadata record.
    pub fn to_repository(&self) -> PluginRepository {
        PluginRepository {
            repo_type: "github".to_string(),
            repo: self.repo.clone(),
            subdir: self.subdir.clone(),
        }
    }

    fn parse_url(raw_url: &str) -> Result<Self> {
        if raw_url.contains('%')
            || raw_url.contains('\\')
            || raw_url.chars().any(char::is_whitespace)
        {
            bail!("invalid GitHub URL '{raw_url}': contains disallowed characters");
        }
        // Reject raw dot-segments before WHATWG URL normalization can collapse them.
        if let Some(after_scheme) = raw_url.split("://").nth(1)
            && let Some((_, raw_path)) = after_scheme.split_once('/')
            && raw_path
                .split(['/', '?', '#'])
                .any(|seg| seg == "." || seg == "..")
        {
            bail!("invalid GitHub URL '{raw_url}': dot path segments are not allowed");
        }

        let parsed = Url::parse(raw_url)
            .with_context(|| format!("invalid GitHub URL '{raw_url}'"))?;
        if parsed.scheme() != "https" {
            bail!(
                "GitHub URL must use HTTPS scheme, got '{}'",
                parsed.scheme()
            );
        }
        if parsed.query().is_some() || parsed.fragment().is_some() {
            bail!(
                "invalid GitHub URL '{raw_url}': query parameters and fragments are not allowed"
            );
        }
        let host = parsed.host_str().unwrap_or("");
        if !host.eq_ignore_ascii_case("github.com") && !host.eq_ignore_ascii_case("www.github.com")
        {
            bail!("unsupported GitHub URL host '{host}': expected 'github.com'");
        }

        let segments: Vec<&str> = parsed
            .path_segments()
            .map(|s| s.filter(|seg| !seg.is_empty()).collect())
            .unwrap_or_default();

        if segments.len() < 2 {
            bail!("GitHub URL '{raw_url}' must contain at least '/<owner>/<repo>'");
        }

        let owner = segments[0];
        let repo_name = segments[1].strip_suffix(".git").unwrap_or(segments[1]);

        if segments.len() == 2 {
            return Self::build(owner, repo_name, None, None);
        }

        match segments[2] {
            "tree" => {
                if segments.len() < 4 {
                    bail!("GitHub tree URL '{raw_url}' is missing branch/ref name");
                }
                let tag = validate_ref_segment(segments[3])?;
                let subdir = if segments.len() > 4 {
                    Some(normalize_and_validate_subdir(&segments[4..].join("/"))?)
                } else {
                    None
                };
                Self::build(owner, repo_name, subdir, Some(tag))
            }
            "releases" => {
                if segments.len() == 5 && segments[3] == "tag" {
                    let tag = validate_ref_segment(segments[4])?;
                    Self::build(owner, repo_name, None, Some(tag))
                } else if segments.len() == 3
                    || (segments.len() == 4 && segments[3] == "latest")
                {
                    Self::build(owner, repo_name, None, None)
                } else {
                    bail!("unsupported GitHub releases URL format '{raw_url}'");
                }
            }
            _ => {
                let subdir = normalize_and_validate_subdir(&segments[2..].join("/"))?;
                Self::build(owner, repo_name, Some(subdir), None)
            }
        }
    }

    fn build(
        owner: &str,
        repo_name: &str,
        subdir: Option<String>,
        tag: Option<String>,
    ) -> Result<Self> {
        validate_github_ident(owner, "owner")?;
        validate_github_ident(repo_name, "repo")?;
        if let Some(ref t) = tag {
            validate_ref_segment(t)?;
        }
        Ok(Self {
            owner: owner.to_string(),
            repo_name: repo_name.to_string(),
            repo: format!("{owner}/{repo_name}"),
            subdir,
            tag,
        })
    }
}

fn validate_github_ident(ident: &str, field: &str) -> Result<()> {
    if ident.is_empty() || ident == "." || ident == ".." {
        bail!("invalid GitHub {field} '{ident}'");
    }
    if !ident
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
    {
        bail!("invalid GitHub {field} '{ident}': must match ^[A-Za-z0-9_.-]+$");
    }
    Ok(())
}

fn is_safe_segment_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-')
}

fn normalize_and_validate_subdir(raw: &str) -> Result<String> {
    if raw.is_empty() {
        bail!("GitHub subdir must not be empty");
    }
    if raw.starts_with('/') || raw.starts_with('\\') {
        bail!("invalid GitHub subdir '{raw}': must not start with '/' or '\\'");
    }
    if raw.contains('%')
        || raw.contains('?')
        || raw.contains('#')
        || raw.contains('\\')
        || raw.contains(':')
        || raw.contains('\0')
        || raw.chars().any(char::is_whitespace)
    {
        bail!("invalid GitHub subdir '{raw}': contains disallowed characters");
    }

    let trimmed = raw.trim_end_matches('/');
    if trimmed.is_empty() {
        bail!("GitHub subdir must not be empty");
    }

    let mut clean_parts = Vec::new();
    for seg in trimmed.split('/') {
        if seg.is_empty() || seg == "." {
            bail!("invalid GitHub subdir '{raw}': contains empty or '.' segment");
        }
        if seg == ".." {
            bail!("invalid GitHub subdir '{raw}': parent traversal '..' is not allowed");
        }
        if !seg.bytes().all(is_safe_segment_byte) {
            bail!(
                "invalid GitHub subdir '{raw}': segment '{seg}' must match ^[A-Za-z0-9._-]+$"
            );
        }
        clean_parts.push(seg);
    }

    Ok(clean_parts.join("/"))
}

fn validate_ref_segment(raw: &str) -> Result<String> {
    if raw.is_empty()
        || raw == "."
        || raw == ".."
        || raw.contains("..")
        || raw.contains('%')
        || raw.contains('?')
        || raw.contains('#')
        || raw.contains('/')
        || raw.contains('\\')
        || raw.contains('\0')
        || raw.chars().any(char::is_whitespace)
        || !raw.bytes().all(is_safe_segment_byte)
    {
        bail!("invalid GitHub tag/ref '{raw}': must match ^[A-Za-z0-9._-]+$");
    }
    Ok(raw.to_string())
}

fn build_url_with_segments(base_url: &str, segments: &[&str]) -> Result<Url> {
    let mut url = Url::parse(base_url.trim())
        .with_context(|| format!("invalid GitHub base URL '{base_url}'"))?;
    {
        let mut path = url
            .path_segments_mut()
            .map_err(|()| anyhow!("GitHub base URL '{base_url}' cannot be a base"))?;
        path.pop_if_empty();
        for seg in segments {
            path.push(seg);
        }
    }
    Ok(url)
}

fn build_raw_file_url(
    raw_base_url: &str,
    spec: &GitHubSourceSpec,
    git_ref: &str,
    file_segments: &[&str],
) -> Result<Url> {
    let mut segments: Vec<&str> = vec![spec.owner.as_str(), spec.repo_name.as_str(), git_ref];
    if let Some(sub) = spec.subdir.as_deref() {
        segments.extend(sub.split('/'));
    }
    segments.extend_from_slice(file_segments);
    build_url_with_segments(raw_base_url, &segments)
}

/// Builds a pure-HTTPS `reqwest::Client` configured for GitHub requests.
///
/// Enforces a custom redirect policy that caps redirects at 5, allows only `http`/`https`,
/// and refuses any HTTPS -> HTTP scheme downgrade.
pub fn build_github_client(gh_cfg: &GitHubConfig, timeout: Duration) -> Result<reqwest::Client> {
    let redirect_policy = reqwest::redirect::Policy::custom(|attempt| {
        if attempt.previous().len() > 5 {
            return attempt.error("too many redirects");
        }
        let target_scheme = attempt.url().scheme();
        if !target_scheme.eq_ignore_ascii_case("https")
            && !target_scheme.eq_ignore_ascii_case("http")
        {
            let msg = format!("unsupported redirect scheme '{target_scheme}'");
            return attempt.error(msg);
        }
        let downgraded_from_https = attempt
            .previous()
            .iter()
            .any(|prev| prev.scheme().eq_ignore_ascii_case("https"))
            && !target_scheme.eq_ignore_ascii_case("https");
        if downgraded_from_https {
            return attempt.error("refusing HTTPS to HTTP redirect downgrade");
        }
        attempt.follow()
    });

    let mut builder = reqwest::Client::builder()
        .user_agent(GITHUB_USER_AGENT)
        .timeout(timeout)
        .redirect(redirect_policy);

    if let Some(proxy_url) = gh_cfg
        .proxy_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let proxy = reqwest::Proxy::all(proxy_url)
            .with_context(|| format!("invalid GitHub proxy URL '{proxy_url}'"))?;
        builder = builder.proxy(proxy);
    }

    builder.build().context("failed to build GitHub HTTP client")
}

#[derive(Debug, Deserialize)]
struct GitHubReleaseResponse {
    tag_name: String,
    #[serde(default)]
    html_url: Option<String>,
    #[serde(default)]
    assets: Vec<GitHubReleaseAsset>,
}

#[derive(Debug, Deserialize)]
struct GitHubReleaseAsset {
    name: String,
    browser_download_url: String,
    #[serde(default, rename = "url")]
    api_url: Option<String>,
}

#[derive(Debug, Deserialize)]
struct GitHubRepoInfo {
    #[serde(default)]
    default_branch: Option<String>,
}

/// Fetches a plugin package from GitHub over pure HTTPS (no `gh` CLI).
///
/// - **Strategy 1 (Releases ZIP asset)**: queries `/repos/<owner>/<repo>/releases/latest` (or
///   `/releases/tags/<tag>` when a tag is specified), downloads a matching `.zip` asset (capped at
///   10 MiB), and validates it with [`inspect_zip_package`].
/// - **Strategy 2 (Raw file fallback)**: when no release or matching ZIP asset exists (or for
///   monorepo subdirectories), fetches `manifest.json`, `dist/index.js` (or `index.js`), and
///   optional `README.md` directly from `raw_base_url`.
pub async fn fetch_plugin_from_github(
    client: &reqwest::Client,
    gh_cfg: &GitHubConfig,
    spec: &GitHubSourceSpec,
    host_version: &str,
) -> Result<ExtractedPluginPackage> {
    let mut strategy1_err: Option<anyhow::Error> = None;

    // Strategy 1: Try GitHub Releases ZIP asset.
    match try_fetch_release_zip(client, gh_cfg, spec, host_version).await {
        Ok(Some(pkg)) => return Ok(pkg),
        Ok(None) => {}
        Err(err) => {
            tracing::debug!(
                repo = %spec.repo,
                subdir = ?spec.subdir,
                error = %err,
                "GitHub Releases ZIP strategy did not yield a package; trying raw fallback"
            );
            strategy1_err = Some(err);
        }
    }

    // Strategy 2: Raw file fallback.
    match try_fetch_raw_plugin(client, gh_cfg, spec, host_version).await {
        Ok(pkg) => Ok(pkg),
        Err(raw_err) => {
            if let Some(rel_err) = strategy1_err {
                Err(anyhow!(
                    "failed to fetch GitHub plugin '{}' (release strategy: {}; raw fallback: {})",
                    spec.repo,
                    rel_err,
                    raw_err
                ))
            } else {
                Err(raw_err)
            }
        }
    }
}

async fn try_fetch_release_zip(
    client: &reqwest::Client,
    gh_cfg: &GitHubConfig,
    spec: &GitHubSourceSpec,
    host_version: &str,
) -> Result<Option<ExtractedPluginPackage>> {
    let release_url = match &spec.tag {
        Some(tag) => build_url_with_segments(
            &gh_cfg.api_base_url,
            &[
                "repos",
                &spec.owner,
                &spec.repo_name,
                "releases",
                "tags",
                tag,
            ],
        )?,
        None => build_url_with_segments(
            &gh_cfg.api_base_url,
            &["repos", &spec.owner, &spec.repo_name, "releases", "latest"],
        )?,
    };

    let resp = send_github_request(client, release_url.as_str(), gh_cfg, true).await?;
    if resp.status() == reqwest::StatusCode::NOT_FOUND {
        return Ok(None);
    }
    if !resp.status().is_success() {
        bail!(
            "GitHub release API returned HTTP {} for {}",
            resp.status(),
            release_url
        );
    }

    let body = read_response_bytes_bounded(resp, MAX_RAW_FILE_BYTES).await?;
    let release: GitHubReleaseResponse = serde_json::from_slice(&body)
        .context("failed to parse GitHub release JSON response")?;

    let Some(asset) = select_release_zip_asset(&release.assets, spec) else {
        return Ok(None);
    };

    let has_token = gh_cfg
        .token
        .as_deref()
        .map(str::trim)
        .is_some_and(|s| !s.is_empty());

    // For GitHub private repositories, `browser_download_url` lives on `github.com` (different
    // origin from `api.github.com`) and requires web cookies; use the asset's REST API `url`
    // with `Accept: application/octet-stream` and `Authorization: Bearer` instead.
    let use_asset_api_url = has_token
        && !is_same_origin(&asset.browser_download_url, &gh_cfg.api_base_url)
        && asset
            .api_url
            .as_deref()
            .is_some_and(|u| is_same_origin(u, &gh_cfg.api_base_url));

    let (download_url, accept_octet_stream, attach_auth) = if use_asset_api_url {
        (
            asset
                .api_url
                .as_deref()
                .expect("checked api_url is Some above"),
            true,
            true,
        )
    } else {
        let same_origin = is_same_origin(&asset.browser_download_url, &gh_cfg.api_base_url)
            || is_same_origin(&asset.browser_download_url, &gh_cfg.raw_base_url);
        (asset.browser_download_url.as_str(), false, same_origin)
    };

    validate_download_url(download_url, gh_cfg)?;

    let dl_resp = send_download_request(
        client,
        download_url,
        gh_cfg,
        attach_auth,
        accept_octet_stream,
    )
    .await
    .with_context(|| format!("failed to download release asset '{}'", asset.name))?;

    if !dl_resp.status().is_success() {
        bail!(
            "failed to download release asset '{}': HTTP {}",
            asset.name,
            dl_resp.status()
        );
    }

    let zip_bytes = read_response_bytes_bounded(dl_resp, MAX_UNCOMPRESSED_ZIP_BYTES)
        .await
        .with_context(|| format!("failed reading release asset '{}'", asset.name))?;

    let pkg = inspect_zip_package(&zip_bytes, host_version)?;
    Ok(Some(pkg))
}

fn select_release_zip_asset<'a>(
    assets: &'a [GitHubReleaseAsset],
    spec: &GitHubSourceSpec,
) -> Option<&'a GitHubReleaseAsset> {
    let zip_assets: Vec<&GitHubReleaseAsset> = assets
        .iter()
        .filter(|a| a.name.to_ascii_lowercase().ends_with(".zip"))
        .collect();
    if zip_assets.is_empty() {
        return None;
    }

    if let Some(subdir) = &spec.subdir {
        let plugin_name = subdir
            .rsplit('/')
            .next()
            .unwrap_or(subdir)
            .to_ascii_lowercase();
        let exact = format!("{plugin_name}.zip");
        let prefixed = format!("{plugin_name}-");
        return zip_assets
            .iter()
            .copied()
            .find(|a| {
                let lower = a.name.to_ascii_lowercase();
                lower == exact || lower.starts_with(&prefixed)
            });
    }

    let repo_lower = spec.repo_name.to_ascii_lowercase();
    let exact = format!("{repo_lower}.zip");
    let prefixed = format!("{repo_lower}-");
    if let Some(matched) = zip_assets.iter().copied().find(|a| {
        let lower = a.name.to_ascii_lowercase();
        lower == exact || lower.starts_with(&prefixed)
    }) {
        return Some(matched);
    }

    if zip_assets.len() == 1 {
        return Some(zip_assets[0]);
    }

    zip_assets.first().copied()
}

async fn try_fetch_raw_plugin(
    client: &reqwest::Client,
    gh_cfg: &GitHubConfig,
    spec: &GitHubSourceSpec,
    host_version: &str,
) -> Result<ExtractedPluginPackage> {
    let refs = resolve_candidate_refs(client, gh_cfg, spec).await;

    let mut last_err: Option<anyhow::Error> = None;

    for git_ref in refs {
        let manifest_url = build_raw_file_url(
            &gh_cfg.raw_base_url,
            spec,
            &git_ref,
            &["manifest.json"],
        )?;
        let manifest_bytes =
            match fetch_optional_raw_bytes(client, manifest_url.as_str(), gh_cfg).await {
                Ok(Some(bytes)) => bytes,
                Ok(None) => {
                    last_err = Some(anyhow!("manifest.json not found at {manifest_url}"));
                    continue;
                }
                Err(err) => {
                    last_err = Some(err);
                    continue;
                }
            };

        let manifest: PluginManifest = serde_json::from_slice(&manifest_bytes)
            .with_context(|| format!("failed to parse manifest.json from {manifest_url}"))?;
        manifest.validate(host_version)?;

        let dist_js_url = build_raw_file_url(
            &gh_cfg.raw_base_url,
            spec,
            &git_ref,
            &["dist", "index.js"],
        )?;
        let root_js_url = build_raw_file_url(
            &gh_cfg.raw_base_url,
            spec,
            &git_ref,
            &["index.js"],
        )?;
        let code_bytes =
            match fetch_optional_raw_bytes(client, dist_js_url.as_str(), gh_cfg).await? {
                Some(bytes) => bytes,
                None => fetch_optional_raw_bytes(client, root_js_url.as_str(), gh_cfg)
                    .await?
                    .ok_or_else(|| {
                        anyhow!(
                            "neither dist/index.js nor index.js found for '{}' at ref '{git_ref}'",
                            spec.repo
                        )
                    })?,
            };
        let code = String::from_utf8(code_bytes).with_context(|| {
            format!(
                "plugin JS entry for '{}' at ref '{git_ref}' is not valid UTF-8",
                spec.repo
            )
        })?;
        if code.trim().is_empty() {
            bail!(
                "plugin JS entry for '{}' at ref '{git_ref}' is empty",
                spec.repo
            );
        }

        let readme_url = build_raw_file_url(
            &gh_cfg.raw_base_url,
            spec,
            &git_ref,
            &["README.md"],
        )?;
        let readme = match fetch_optional_raw_bytes(client, readme_url.as_str(), gh_cfg).await {
            Ok(Some(bytes)) => String::from_utf8(bytes).ok(),
            _ => None,
        };

        return Ok(ExtractedPluginPackage {
            manifest,
            code,
            readme,
        });
    }

    Err(last_err.unwrap_or_else(|| {
        anyhow!(
            "failed to locate manifest.json for GitHub plugin '{}'",
            spec.repo
        )
    }))
}

async fn resolve_candidate_refs(
    client: &reqwest::Client,
    gh_cfg: &GitHubConfig,
    spec: &GitHubSourceSpec,
) -> Vec<String> {
    if let Some(tag) = &spec.tag {
        return vec![tag.clone()];
    }

    let mut refs = Vec::new();

    // Best-effort lookup of repo default_branch from GitHub API.
    if let Ok(repo_url) = build_url_with_segments(
        &gh_cfg.api_base_url,
        &["repos", &spec.owner, &spec.repo_name],
    ) && let Ok(resp) = send_github_request(client, repo_url.as_str(), gh_cfg, true).await
        && resp.status().is_success()
        && let Ok(bytes) = read_response_bytes_bounded(resp, MAX_RAW_FILE_BYTES).await
        && let Ok(info) = serde_json::from_slice::<GitHubRepoInfo>(&bytes)
        && let Some(branch) = info
            .default_branch
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        && validate_ref_segment(branch).is_ok()
    {
        refs.push(branch.to_string());
    }

    for fallback in ["main", "master"] {
        if !refs.iter().any(|r| r == fallback) {
            refs.push(fallback.to_string());
        }
    }
    refs
}

async fn fetch_optional_raw_bytes(
    client: &reqwest::Client,
    url: &str,
    gh_cfg: &GitHubConfig,
) -> Result<Option<Vec<u8>>> {
    let resp = send_github_request(client, url, gh_cfg, false).await?;
    if resp.status() == reqwest::StatusCode::NOT_FOUND {
        return Ok(None);
    }
    if !resp.status().is_success() {
        bail!("GitHub raw fetch returned HTTP {} for {url}", resp.status());
    }
    let bytes = read_response_bytes_bounded(resp, MAX_RAW_FILE_BYTES).await?;
    Ok(Some(bytes))
}

async fn send_github_request(
    client: &reqwest::Client,
    url: &str,
    gh_cfg: &GitHubConfig,
    is_api: bool,
) -> Result<reqwest::Response> {
    let mut headers = HeaderMap::new();
    if is_api {
        headers.insert(
            ACCEPT,
            HeaderValue::from_static("application/vnd.github+json"),
        );
    }
    if let Some(token) = gh_cfg
        .token
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let value = HeaderValue::from_str(&format!("Bearer {token}"))
            .context("invalid GitHub token header value")?;
        headers.insert(AUTHORIZATION, value);
    }

    client
        .get(url)
        .headers(headers)
        .send()
        .await
        .with_context(|| format!("GitHub HTTP request failed for {url}"))
}

async fn send_download_request(
    client: &reqwest::Client,
    url: &str,
    gh_cfg: &GitHubConfig,
    attach_auth: bool,
    accept_octet_stream: bool,
) -> Result<reqwest::Response> {
    let mut req = client.get(url);
    if accept_octet_stream {
        req = req.header(ACCEPT, HeaderValue::from_static("application/octet-stream"));
    }
    if attach_auth
        && let Some(token) = gh_cfg
            .token
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
    {
        let value = HeaderValue::from_str(&format!("Bearer {token}"))
            .context("invalid GitHub token header value")?;
        req = req.header(AUTHORIZATION, value);
    }
    req.send()
        .await
        .with_context(|| format!("GitHub download request failed for {url}"))
}

fn validate_download_url(download_url: &str, gh_cfg: &GitHubConfig) -> Result<()> {
    let parsed = Url::parse(download_url)
        .with_context(|| format!("invalid release download URL '{download_url}'"))?;
    let api_is_https = gh_cfg
        .api_base_url
        .trim()
        .to_ascii_lowercase()
        .starts_with("https://");
    match parsed.scheme() {
        "https" => Ok(()),
        "http" if !api_is_https => Ok(()),
        other => bail!("unsupported release download URL scheme '{other}'"),
    }
}

fn is_same_origin(url_a: &str, url_b: &str) -> bool {
    match (Url::parse(url_a), Url::parse(url_b)) {
        (Ok(a), Ok(b)) => a.origin() == b.origin(),
        _ => false,
    }
}

async fn read_response_bytes_bounded(resp: reqwest::Response, max_bytes: u64) -> Result<Vec<u8>> {
    if let Some(len) = resp.content_length()
        && len > max_bytes
    {
        bail!(
            "remote response exceeds size limit ({len} bytes > {max_bytes} bytes)"
        );
    }

    let mut buf = Vec::new();
    let mut stream = resp.bytes_stream();
    while let Some(chunk_res) = stream.next().await {
        let chunk = chunk_res.context("failed while streaming HTTP response body")?;
        if (buf.len() as u64).saturating_add(chunk.len() as u64) > max_bytes {
            bail!("remote response body exceeded {max_bytes} bytes limit");
        }
        buf.extend_from_slice(&chunk);
    }
    Ok(buf)
}

/// Result of checking a single plugin for available upstream GitHub updates.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginUpdateStatus {
    pub plugin_id: String,
    pub current_version: String,
    pub latest_version: Option<String>,
    pub has_update: bool,
    pub download_url: Option<String>,
    pub checked_at: Option<String>,
    pub from_cache: bool,
    pub checking: bool,
    pub error: Option<String>,
}

/// Checks all GitHub-backed plugins for updates asynchronously (awaited directly by tests/CLI).
///
/// - Uses SQLite `update_cache` debounce (`cache_ttl_secs`, default 10 minutes) when `!force`.
/// - Runs uncached/forced checks concurrently via the shared `coordinator` semaphore (`Semaphore(4)`)
///   with per-source `request_timeout`.
/// - Persists results to SQLite and emits [`LiveEvent::PluginUpdateCheck`] for each completed check.
pub async fn check_updates_async(
    plugins: Vec<LoadedPlugin>,
    db: Database,
    live: LiveStateManager,
    gh_cfg: GitHubConfig,
    force: bool,
    coordinator: &UpdateCoordinator,
) -> Vec<PluginUpdateStatus> {
    let mut results = Vec::new();
    let mut to_check: Vec<(LoadedPlugin, Option<InFlightGuard>)> = Vec::new();

    for plugin in plugins {
        let Some(repo) = &plugin.manifest.repository else {
            continue;
        };
        if repo.repo_type != "github" {
            continue;
        }

        if !force
            && let Ok(Some(cached)) = db.get_update_cache(&plugin.manifest.id)
            && is_cache_fresh(&cached.checked_at, gh_cfg.cache_ttl_secs)
        {
            results.push(status_from_cache(
                &plugin.manifest.id,
                &plugin.manifest.version,
                cached,
                false,
            ));
            continue;
        }

        let guard = coordinator.try_claim(&plugin.manifest.id);
        to_check.push((plugin, guard));
    }

    if !to_check.is_empty() {
        let fetched = run_concurrent_update_checks(
            to_check,
            db,
            live,
            gh_cfg,
            coordinator.semaphore(),
        )
        .await;
        results.extend(fetched);
    }

    results.sort_by(|a, b| a.plugin_id.cmp(&b.plugin_id));
    results
}

/// Non-blocking update check entry point for UI page loads.
///
/// Immediately returns a snapshot built from SQLite `update_cache` (marking stale, uncached, or
/// already in-flight entries with `checking = true`) and spawns a background Tokio task to refresh
/// newly claimed stale entries with bounded global concurrency (`Semaphore(4)`), emitting
/// [`LiveEvent::PluginUpdateCheck`] as each plugin check completes.
pub fn spawn_background_update_check(
    plugins: Vec<LoadedPlugin>,
    db: Database,
    live: LiveStateManager,
    gh_cfg: GitHubConfig,
    force: bool,
    coordinator: &UpdateCoordinator,
) -> Vec<PluginUpdateStatus> {
    let mut snapshot = Vec::new();
    let mut to_check: Vec<(LoadedPlugin, Option<InFlightGuard>)> = Vec::new();

    for plugin in plugins {
        let Some(repo) = &plugin.manifest.repository else {
            continue;
        };
        if repo.repo_type != "github" {
            continue;
        }

        let cached_opt = db.get_update_cache(&plugin.manifest.id).ok().flatten();

        // If a check for this plugin is already in flight, report `checking = true` and skip spawning a duplicate.
        if coordinator.is_in_flight(&plugin.manifest.id) {
            snapshot.push(snapshot_checking_status(&plugin, cached_opt));
            continue;
        }

        if !force
            && let Some(ref cached) = cached_opt
            && is_cache_fresh(&cached.checked_at, gh_cfg.cache_ttl_secs)
        {
            snapshot.push(status_from_cache(
                &plugin.manifest.id,
                &plugin.manifest.version,
                cached.clone(),
                false,
            ));
            continue;
        }

        // Atomically claim the plugin; if another thread claimed it concurrently, skip scheduling.
        snapshot.push(snapshot_checking_status(&plugin, cached_opt));
        if let Some(guard) = coordinator.try_claim(&plugin.manifest.id) {
            to_check.push((plugin, Some(guard)));
        }
    }

    snapshot.sort_by(|a, b| a.plugin_id.cmp(&b.plugin_id));

    if !to_check.is_empty() {
        let semaphore = coordinator.semaphore();
        tokio::spawn(async move {
            let _ = run_concurrent_update_checks(to_check, db, live, gh_cfg, semaphore).await;
        });
    }

    snapshot
}

fn snapshot_checking_status(
    plugin: &LoadedPlugin,
    cached_opt: Option<UpdateCacheRow>,
) -> PluginUpdateStatus {
    match cached_opt {
        Some(cached) => status_from_cache(
            &plugin.manifest.id,
            &plugin.manifest.version,
            cached,
            true,
        ),
        None => PluginUpdateStatus {
            plugin_id: plugin.manifest.id.clone(),
            current_version: plugin.manifest.version.clone(),
            latest_version: None,
            has_update: false,
            download_url: None,
            checked_at: None,
            from_cache: false,
            checking: true,
            error: None,
        },
    }
}

async fn run_concurrent_update_checks(
    plugins: Vec<(LoadedPlugin, Option<InFlightGuard>)>,
    db: Database,
    live: LiveStateManager,
    gh_cfg: GitHubConfig,
    semaphore: Arc<Semaphore>,
) -> Vec<PluginUpdateStatus> {
    let client = match build_github_client(&gh_cfg, gh_cfg.request_timeout) {
        Ok(c) => Arc::new(c),
        Err(err) => {
            let err_msg = err.to_string();
            return plugins
                .into_iter()
                .map(|(p, _guard)| {
                    let now = now_utc_timestamp();
                    let row = UpdateCacheRow {
                        plugin_id: p.manifest.id.clone(),
                        latest_version: None,
                        download_url: None,
                        checked_at: now.clone(),
                        error: Some(err_msg.clone()),
                    };
                    let _ = db.set_update_cache(&row);
                    live.emit_event(LiveEvent::PluginUpdateCheck {
                        plugin_id: p.manifest.id.clone(),
                        latest_version: None,
                        has_update: false,
                        error: Some(err_msg.clone()),
                    });
                    PluginUpdateStatus {
                        plugin_id: p.manifest.id,
                        current_version: p.manifest.version,
                        latest_version: None,
                        has_update: false,
                        download_url: None,
                        checked_at: Some(now),
                        from_cache: false,
                        checking: false,
                        error: Some(err_msg.clone()),
                    }
                })
                .collect();
        }
    };

    let gh_cfg = Arc::new(gh_cfg);
    let mut handles = Vec::with_capacity(plugins.len());

    for (plugin, guard) in plugins {
        let sem = semaphore.clone();
        let client = client.clone();
        let db = db.clone();
        let live = live.clone();
        let gh_cfg = gh_cfg.clone();

        handles.push(tokio::spawn(async move {
            let _guard = guard;
            let _permit = sem.acquire_owned().await;
            check_single_plugin(&plugin, &client, &gh_cfg, &db, &live).await
        }));
    }

    let mut statuses = Vec::with_capacity(handles.len());
    for handle in handles {
        if let Ok(status) = handle.await {
            statuses.push(status);
        }
    }
    statuses
}

async fn check_single_plugin(
    plugin: &LoadedPlugin,
    client: &reqwest::Client,
    gh_cfg: &GitHubConfig,
    db: &Database,
    live: &LiveStateManager,
) -> PluginUpdateStatus {
    let plugin_id = plugin.manifest.id.clone();
    let current_version = plugin.manifest.version.clone();

    let outcome = match plugin.manifest.repository.as_ref() {
        Some(repo) => {
            match tokio::time::timeout(
                gh_cfg.request_timeout,
                fetch_remote_latest_version(client, gh_cfg, repo),
            )
            .await
            {
                Ok(res) => res,
                Err(_) => Err(anyhow!(
                    "update check timed out after {}s",
                    gh_cfg.request_timeout.as_secs()
                )),
            }
        }
        None => Err(anyhow!("plugin has no repository configured")),
    };

    let checked_at = now_utc_timestamp();

    let (latest_version, download_url, has_update, error) = match outcome {
        Ok((latest, dl_url)) => {
            let has_upd = is_remote_newer(&current_version, &latest);
            (Some(latest), dl_url, has_upd, None)
        }
        Err(err) => (None, None, false, Some(err.to_string())),
    };

    let cache_row = UpdateCacheRow {
        plugin_id: plugin_id.clone(),
        latest_version: latest_version.clone(),
        download_url: download_url.clone(),
        checked_at: checked_at.clone(),
        error: error.clone(),
    };
    if let Err(err) = db.set_update_cache(&cache_row) {
        tracing::warn!(
            plugin_id = %plugin_id,
            error = %err,
            "failed to persist plugin update_cache row"
        );
    }

    live.emit_event(LiveEvent::PluginUpdateCheck {
        plugin_id: plugin_id.clone(),
        latest_version: latest_version.clone(),
        has_update,
        error: error.clone(),
    });

    PluginUpdateStatus {
        plugin_id,
        current_version,
        latest_version,
        has_update,
        download_url,
        checked_at: Some(checked_at),
        from_cache: false,
        checking: false,
        error,
    }
}

async fn fetch_remote_latest_version(
    client: &reqwest::Client,
    gh_cfg: &GitHubConfig,
    repo: &PluginRepository,
) -> Result<(String, Option<String>)> {
    let spec = GitHubSourceSpec::from_repository(repo)?;

    if spec.subdir.is_some() {
        // Monorepo plugins carry independent versions in their subdir manifest.json.
        if let Ok((ver, url)) = fetch_remote_manifest_version(client, gh_cfg, &spec).await {
            return Ok((ver, Some(url)));
        }
        return fetch_remote_release_version(client, gh_cfg, &spec).await;
    }

    // Standalone plugin repos: prefer GitHub Release tag, fall back to raw manifest.json.
    if let Ok(found) = fetch_remote_release_version(client, gh_cfg, &spec).await {
        return Ok(found);
    }
    let (ver, url) = fetch_remote_manifest_version(client, gh_cfg, &spec).await?;
    Ok((ver, Some(url)))
}

async fn fetch_remote_release_version(
    client: &reqwest::Client,
    gh_cfg: &GitHubConfig,
    spec: &GitHubSourceSpec,
) -> Result<(String, Option<String>)> {
    let url = build_url_with_segments(
        &gh_cfg.api_base_url,
        &["repos", &spec.owner, &spec.repo_name, "releases", "latest"],
    )?;

    let resp = send_github_request(client, url.as_str(), gh_cfg, true).await?;
    if !resp.status().is_success() {
        bail!("GitHub latest release check returned HTTP {}", resp.status());
    }

    let bytes = read_response_bytes_bounded(resp, MAX_RAW_FILE_BYTES).await?;
    let release: GitHubReleaseResponse =
        serde_json::from_slice(&bytes).context("failed to parse latest release JSON")?;

    let normalized = normalize_version_tag(&release.tag_name)
        .ok_or_else(|| anyhow!("release tag '{}' is not valid SemVer", release.tag_name))?;

    let dl_url = select_release_zip_asset(&release.assets, spec)
        .map(|a| a.browser_download_url.clone())
        .or(release.html_url);

    Ok((normalized, dl_url))
}

async fn fetch_remote_manifest_version(
    client: &reqwest::Client,
    gh_cfg: &GitHubConfig,
    spec: &GitHubSourceSpec,
) -> Result<(String, String)> {
    let refs = resolve_candidate_refs(client, gh_cfg, spec).await;
    let mut last_err: Option<anyhow::Error> = None;

    for git_ref in refs {
        let url = build_raw_file_url(
            &gh_cfg.raw_base_url,
            spec,
            &git_ref,
            &["manifest.json"],
        )?;
        let url_str = url.as_str();
        match fetch_optional_raw_bytes(client, url_str, gh_cfg).await {
            Ok(Some(bytes)) => {
                let manifest: PluginManifest = serde_json::from_slice(&bytes)
                    .with_context(|| format!("failed to parse remote manifest at {url_str}"))?;
                let ver = normalize_version_tag(&manifest.version).ok_or_else(|| {
                    anyhow!(
                        "remote manifest version '{}' is not valid SemVer",
                        manifest.version
                    )
                })?;
                return Ok((ver, url.to_string()));
            }
            Ok(None) => {
                last_err = Some(anyhow!("remote manifest.json not found at {url_str}"));
            }
            Err(err) => {
                last_err = Some(err);
            }
        }
    }

    Err(last_err.unwrap_or_else(|| {
        anyhow!("failed to fetch remote manifest.json for '{}'", spec.repo)
    }))
}

fn normalize_version_tag(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    let stripped = trimmed
        .strip_prefix('v')
        .or_else(|| trimmed.strip_prefix('V'))
        .unwrap_or(trimmed);
    let parsed = Version::parse(stripped).ok()?;
    Some(parsed.to_string())
}

fn is_remote_newer(current_version: &str, latest_version: &str) -> bool {
    let Some(cur) = normalize_version_tag(current_version).and_then(|s| Version::parse(&s).ok())
    else {
        return false;
    };
    let Some(lat) = normalize_version_tag(latest_version).and_then(|s| Version::parse(&s).ok())
    else {
        return false;
    };
    lat > cur
}

fn is_cache_fresh(checked_at: &str, ttl_secs: i64) -> bool {
    if ttl_secs <= 0 {
        return false;
    }
    let Ok(dt) = DateTime::parse_from_rfc3339(checked_at) else {
        return false;
    };
    let age_secs = (Utc::now() - dt.with_timezone(&Utc)).num_seconds();
    age_secs < ttl_secs
}

fn status_from_cache(
    plugin_id: &str,
    current_version: &str,
    cached: UpdateCacheRow,
    checking: bool,
) -> PluginUpdateStatus {
    let has_update = cached
        .latest_version
        .as_deref()
        .is_some_and(|lat| is_remote_newer(current_version, lat));
    PluginUpdateStatus {
        plugin_id: plugin_id.to_string(),
        current_version: current_version.to_string(),
        latest_version: cached.latest_version,
        has_update,
        download_url: cached.download_url,
        checked_at: Some(cached.checked_at),
        from_cache: true,
        checking,
        error: cached.error,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_valid_github_source_specs() {
        let s1 = GitHubSourceSpec::parse("acme/demo-plugin").unwrap();
        assert_eq!(s1.repo, "acme/demo-plugin");
        assert_eq!(s1.subdir, None);
        assert_eq!(s1.tag, None);

        let s2 = GitHubSourceSpec::parse("acme/plugins-repo/plugins/foo").unwrap();
        assert_eq!(s2.repo, "acme/plugins-repo");
        assert_eq!(s2.subdir.as_deref(), Some("plugins/foo"));
        assert_eq!(s2.tag, None);

        let s3 = GitHubSourceSpec::parse("acme/plugins-repo:plugins/foo").unwrap();
        assert_eq!(s3.repo, "acme/plugins-repo");
        assert_eq!(s3.subdir.as_deref(), Some("plugins/foo"));
        assert_eq!(s3.tag, None);

        let s4 = GitHubSourceSpec::parse("https://github.com/acme/demo-plugin").unwrap();
        assert_eq!(s4.repo, "acme/demo-plugin");
        assert_eq!(s4.subdir, None);
        assert_eq!(s4.tag, None);

        let s5 = GitHubSourceSpec::parse(
            "https://github.com/acme/plugins-repo/tree/main/plugins/foo",
        )
        .unwrap();
        assert_eq!(s5.repo, "acme/plugins-repo");
        assert_eq!(s5.subdir.as_deref(), Some("plugins/foo"));
        assert_eq!(s5.tag.as_deref(), Some("main"));

        let s6 = GitHubSourceSpec::parse(
            "https://github.com/acme/demo-plugin/releases/tag/v1.2.0",
        )
        .unwrap();
        assert_eq!(s6.repo, "acme/demo-plugin");
        assert_eq!(s6.subdir, None);
        assert_eq!(s6.tag.as_deref(), Some("v1.2.0"));
    }

    #[test]
    fn rejects_invalid_and_traversal_github_specs() {
        assert!(GitHubSourceSpec::parse("").is_err());
        assert!(GitHubSourceSpec::parse("only-owner").is_err());
        assert!(GitHubSourceSpec::parse("../evil/repo").is_err());
        assert!(GitHubSourceSpec::parse("owner/repo/../secret").is_err());
        assert!(GitHubSourceSpec::parse("owner/repo:/etc/passwd").is_err());
        assert!(GitHubSourceSpec::parse("owner/repo/%2e%2e/evil").is_err());
        assert!(GitHubSourceSpec::parse("owner/repo/sub?x=1").is_err());
        assert!(GitHubSourceSpec::parse("owner/repo/sub#frag").is_err());
        assert!(GitHubSourceSpec::parse("owner/repo/sub dir").is_err());
        assert!(GitHubSourceSpec::parse("http://github.com/owner/repo").is_err());
        assert!(GitHubSourceSpec::parse("https://evil.example.com/owner/repo").is_err());
        assert!(
            GitHubSourceSpec::parse("https://github.com/owner/repo/tree/main/%2e%2e/evil").is_err()
        );
        assert!(
            GitHubSourceSpec::parse("https://github.com/owner/repo/tree/main/sub?x=1").is_err()
        );
        assert!(
            GitHubSourceSpec::parse("https://github.com/owner/repo/releases/tag/v1%2f..").is_err()
        );
    }

    #[test]
    fn builds_github_urls_with_path_segments() {
        let spec = GitHubSourceSpec::parse("acme/plugins-repo/plugins/foo").unwrap();
        let api_url = build_url_with_segments(
            "https://api.github.com/",
            &["repos", &spec.owner, &spec.repo_name, "releases", "latest"],
        )
        .unwrap();
        assert_eq!(
            api_url.as_str(),
            "https://api.github.com/repos/acme/plugins-repo/releases/latest"
        );

        let raw_url = build_raw_file_url(
            "http://127.0.0.1:8080/raw",
            &spec,
            "develop",
            &["dist", "index.js"],
        )
        .unwrap();
        assert_eq!(
            raw_url.as_str(),
            "http://127.0.0.1:8080/raw/acme/plugins-repo/develop/plugins/foo/dist/index.js"
        );
    }
}
