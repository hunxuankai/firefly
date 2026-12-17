//! Deterministic ZIP packaging, ZipSlip & bomb-safe inspection, SHA-256 verification,
//! atomic directory installation with rolling version backups, and atomic rollback.

use std::collections::BTreeMap;
use std::fs;
use std::io::{Cursor, ErrorKind, Read, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail};
use firefly_core::db::now_utc_timestamp;
use semver::Version;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, DateTime as ZipDateTime, ZipArchive, ZipWriter};

use crate::manifest::{LoadedPlugin, PluginManifest, PluginRepository, is_valid_plugin_id};

/// Maximum total uncompressed bytes allowed when inspecting a plugin ZIP package (10 MiB).
pub const MAX_UNCOMPRESSED_ZIP_BYTES: u64 = 10 * 1024 * 1024;

/// Maximum number of entries allowed inside a plugin ZIP package (zip-bomb protection).
pub const MAX_ZIP_ENTRIES: usize = 128;

/// Maximum number of historical version backups retained per plugin.
pub const MAX_PLUGIN_BACKUPS: usize = 5;

/// Metadata filename written inside an installed plugin directory to record its origin.
pub const SOURCE_METADATA_FILE: &str = ".source.json";

/// Checksum manifest stored as `checksums.json` inside exported plugin `.zip` archives.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChecksumsManifest {
    pub algorithm: String,
    pub files: BTreeMap<String, String>,
}

/// Validated, in-memory plugin package extracted from a ZIP archive or GitHub source.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExtractedPluginPackage {
    pub manifest: PluginManifest,
    pub code: String,
    pub readme: Option<String>,
}

/// Origin metadata written to `<plugins_dir>/<id>/.source.json` upon installation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginSourceMetadata {
    pub source: String,
    pub installed_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repository: Option<PluginRepository>,
}

impl PluginSourceMetadata {
    /// Creates metadata for a local/ZIP plugin installation.
    pub fn local(repository: Option<PluginRepository>) -> Self {
        Self {
            source: "local".to_string(),
            installed_at: now_utc_timestamp(),
            repository,
        }
    }

    /// Creates metadata for a GitHub plugin installation.
    pub fn github(repository: Option<PluginRepository>) -> Self {
        Self {
            source: "github".to_string(),
            installed_at: now_utc_timestamp(),
            repository,
        }
    }
}

/// Computes a lowercase hexadecimal SHA-256 digest of `bytes`.
pub fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

/// Packs a [`LoadedPlugin`] into a deterministic `.zip` archive containing
/// `manifest.json`, `index.js`, optional `README.md`, and `checksums.json` (SHA-256).
pub fn pack_plugin_to_zip(plugin: &LoadedPlugin) -> Result<Vec<u8>> {
    let manifest_json = serde_json::to_string_pretty(&plugin.manifest)
        .context("failed to serialize plugin manifest.json")?;
    let manifest_bytes = manifest_json.as_bytes();
    let code_bytes = plugin.code.as_bytes();

    let mut files: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    files.insert("manifest.json".to_string(), manifest_bytes.to_vec());
    files.insert("index.js".to_string(), code_bytes.to_vec());
    if let Some(readme) = &plugin.readme {
        files.insert("README.md".to_string(), readme.as_bytes().to_vec());
    }

    let mut checksum_map = BTreeMap::new();
    for (name, data) in &files {
        checksum_map.insert(name.clone(), sha256_hex(data));
    }

    let checksums = ChecksumsManifest {
        algorithm: "sha256".to_string(),
        files: checksum_map,
    };
    let checksums_json = serde_json::to_string_pretty(&checksums)
        .context("failed to serialize checksums.json")?;
    files.insert("checksums.json".to_string(), checksums_json.into_bytes());

    let mut cursor = Cursor::new(Vec::new());
    {
        let mut writer = ZipWriter::new(&mut cursor);
        let options = SimpleFileOptions::default()
            .compression_method(CompressionMethod::Deflated)
            .last_modified_time(ZipDateTime::default())
            .unix_permissions(0o644);

        for (name, data) in &files {
            writer
                .start_file(name, options)
                .with_context(|| format!("failed to start zip entry '{name}'"))?;
            writer
                .write_all(data)
                .with_context(|| format!("failed to write zip entry '{name}'"))?;
        }
        writer.finish().context("failed to finalize plugin zip")?;
    }

    Ok(cursor.into_inner())
}

/// Validates a raw ZIP entry path against ZipSlip, drive prefixes, leading slashes, and null bytes.
///
/// Returns the normalized `/`-separated relative path (without trailing `/`), or `None` for an
/// empty directory entry after validation.
fn validate_and_normalize_zip_entry(raw_name: &str, is_dir: bool) -> Result<Option<String>> {
    if raw_name.is_empty() {
        bail!("invalid zip entry: empty path");
    }
    if raw_name.contains('\0') {
        bail!("invalid zip entry '{raw_name}': contains null byte");
    }
    if raw_name.starts_with('/') || raw_name.starts_with('\\') {
        bail!("unsafe zip entry '{raw_name}': absolute path not allowed");
    }
    if raw_name.contains(':') {
        bail!("unsafe zip entry '{raw_name}': drive letter or colon not allowed");
    }

    let mut parts = Vec::new();
    for segment in raw_name.split(['/', '\\']) {
        if segment.is_empty() {
            continue;
        }
        if segment == ".." {
            bail!("unsafe zip entry '{raw_name}': parent traversal '..' not allowed");
        }
        if segment == "." {
            continue;
        }
        parts.push(segment);
    }

    if parts.is_empty() {
        if is_dir {
            return Ok(None);
        }
        bail!("invalid zip entry '{raw_name}': resolves to empty path");
    }

    if is_dir {
        return Ok(None);
    }

    Ok(Some(parts.join("/")))
}

/// Safely inspects and validates a plugin `.zip` package buffer.
///
/// Enforces:
/// - Total uncompressed size cap of 10 MiB (ZIP bomb protection)
/// - Strict ZipSlip rejection (`..`, leading `/` or `\`, drive letters `:`, null bytes)
/// - Support for both flat root layout (`manifest.json`, `index.js`) and single top-level folder
///   (`<plugin-id>/manifest.json`, `<plugin-id>/index.js`)
/// - `PluginManifest::validate(host_version)`
/// - Strict SHA-256 verification of all entries in `checksums.json` when present
pub fn inspect_zip_package(
    zip_bytes: &[u8],
    host_version: &str,
) -> Result<ExtractedPluginPackage> {
    if zip_bytes.is_empty() {
        bail!("plugin zip package is empty");
    }

    let cursor = Cursor::new(zip_bytes);
    let mut archive = ZipArchive::new(cursor).context("failed to open plugin zip archive")?;

    if archive.len() > MAX_ZIP_ENTRIES {
        bail!(
            "plugin zip archive contains too many entries ({} > {MAX_ZIP_ENTRIES})",
            archive.len()
        );
    }

    let mut raw_files: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    let mut total_uncompressed: u64 = 0;

    for i in 0..archive.len() {
        let entry = archive
            .by_index(i)
            .with_context(|| format!("failed to read zip entry at index {i}"))?;

        let raw_name = entry.name().to_string();
        let is_dir = entry.is_dir() || raw_name.ends_with('/') || raw_name.ends_with('\\');
        let Some(normalized) = validate_and_normalize_zip_entry(&raw_name, is_dir)? else {
            continue;
        };

        if entry.size() > MAX_UNCOMPRESSED_ZIP_BYTES {
            bail!(
                "zip entry '{normalized}' exceeds 10 MiB uncompressed limit ({} bytes)",
                entry.size()
            );
        }

        let remaining = MAX_UNCOMPRESSED_ZIP_BYTES.saturating_sub(total_uncompressed);
        let mut buf = Vec::new();
        entry
            .take(remaining.saturating_add(1))
            .read_to_end(&mut buf)
            .with_context(|| format!("failed to decompress zip entry '{normalized}'"))?;

        total_uncompressed = total_uncompressed.saturating_add(buf.len() as u64);
        if total_uncompressed > MAX_UNCOMPRESSED_ZIP_BYTES {
            bail!("plugin zip exceeds maximum total uncompressed size of 10 MiB");
        }

        if raw_files.insert(normalized.clone(), buf).is_some() {
            bail!("duplicate zip entry '{normalized}'");
        }
    }

    if raw_files.is_empty() {
        bail!("plugin zip archive contains no files");
    }

    // Determine layout: flat root vs single top-level folder.
    let files = resolve_package_root(raw_files)?;

    // Resolve JS entry (`index.js` preferred, fallback to `dist/index.js`).
    let code_key = if files.contains_key("index.js") {
        "index.js"
    } else if files.contains_key("dist/index.js") {
        "dist/index.js"
    } else {
        bail!("plugin zip is missing required 'index.js' (or 'dist/index.js')");
    };

    if !files.contains_key("manifest.json") {
        bail!("plugin zip is missing required 'manifest.json'");
    }

    // Verify checksums.json if present.
    if let Some(checksums_bytes) = files.get("checksums.json") {
        let checksums_str = std::str::from_utf8(checksums_bytes)
            .context("checksums.json is not valid UTF-8")?;
        let checksums: ChecksumsManifest = serde_json::from_str(checksums_str)
            .context("failed to parse checksums.json")?;

        if !checksums.algorithm.eq_ignore_ascii_case("sha256") {
            bail!(
                "unsupported checksums.json algorithm '{}': expected 'sha256'",
                checksums.algorithm
            );
        }

        for required in ["manifest.json", code_key] {
            if !checksums.files.contains_key(required) {
                bail!("checksums.json is missing required entry '{required}'");
            }
        }

        for (rel_path, expected_hex) in &checksums.files {
            let clean_path = validate_and_normalize_zip_entry(rel_path, false)?
                .ok_or_else(|| anyhow!("invalid checksums.json entry '{rel_path}'"))?;
            let data = files.get(&clean_path).ok_or_else(|| {
                anyhow!("checksums.json references missing file '{clean_path}'")
            })?;
            let actual_hex = sha256_hex(data);
            if !actual_hex.eq_ignore_ascii_case(expected_hex.trim()) {
                bail!(
                    "SHA-256 checksum mismatch for '{clean_path}': expected {}, got {actual_hex}",
                    expected_hex.trim()
                );
            }
        }
    }

    let manifest_bytes = files
        .get("manifest.json")
        .ok_or_else(|| anyhow!("plugin zip is missing required 'manifest.json'"))?;
    let manifest_str =
        std::str::from_utf8(manifest_bytes).context("manifest.json is not valid UTF-8")?;
    let manifest: PluginManifest =
        serde_json::from_str(manifest_str).context("failed to parse manifest.json")?;
    manifest.validate(host_version)?;

    let code_bytes = files
        .get(code_key)
        .ok_or_else(|| anyhow!("plugin zip is missing required '{code_key}'"))?;
    let code = String::from_utf8(code_bytes.clone())
        .with_context(|| format!("{code_key} is not valid UTF-8"))?;
    if code.trim().is_empty() {
        bail!("plugin '{code_key}' must not be empty");
    }

    let readme = match files.get("README.md").or_else(|| files.get("readme.md")) {
        Some(bytes) => Some(
            String::from_utf8(bytes.clone()).context("README.md is not valid UTF-8")?,
        ),
        None => None,
    };

    Ok(ExtractedPluginPackage {
        manifest,
        code,
        readme,
    })
}

fn resolve_package_root(
    raw_files: BTreeMap<String, Vec<u8>>,
) -> Result<BTreeMap<String, Vec<u8>>> {
    if raw_files.contains_key("manifest.json") {
        return Ok(raw_files);
    }

    // Check if all entries live under a single top-level directory containing `manifest.json`.
    let mut top_dir: Option<&str> = None;
    for key in raw_files.keys() {
        let Some((prefix, _rest)) = key.split_once('/') else {
            bail!("plugin zip must place manifest.json at archive root or inside a single top-level folder");
        };
        match top_dir {
            None => top_dir = Some(prefix),
            Some(existing) if existing == prefix => {}
            Some(_) => {
                bail!("plugin zip contains multiple top-level folders without a root manifest.json");
            }
        }
    }

    let prefix = top_dir.ok_or_else(|| anyhow!("plugin zip is missing manifest.json"))?;
    let prefix_with_slash = format!("{prefix}/");
    let mut stripped = BTreeMap::new();
    for (key, val) in raw_files {
        if let Some(rest) = key.strip_prefix(&prefix_with_slash)
            && !rest.is_empty()
        {
            stripped.insert(rest.to_string(), val);
        }
    }

    if !stripped.contains_key("manifest.json") {
        bail!("plugin zip is missing required 'manifest.json'");
    }

    Ok(stripped)
}

/// Validates that a version string is safe as a single backup directory name (no path traversal).
fn validate_version_segment(version: &str) -> Result<()> {
    let trimmed = version.trim();
    if trimmed.is_empty() || trimmed != version {
        bail!("invalid plugin version '{version}': must be non-empty without surrounding whitespace");
    }
    if trimmed == "."
        || trimmed == ".."
        || trimmed.starts_with('.')
        || trimmed.contains('/')
        || trimmed.contains('\\')
        || trimmed.contains(':')
        || trimmed.contains('\0')
        || trimmed.contains("..")
    {
        bail!("unsafe plugin version '{version}': contains invalid path characters");
    }
    if !trimmed
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_' | b'+'))
    {
        bail!("invalid plugin version '{version}': contains unsupported characters");
    }
    Ok(())
}

/// Atomically installs an [`ExtractedPluginPackage`] into `plugins_dir/<id>`.
///
/// Steps:
/// 1. Writes files to a unique staging directory `plugins_dir/.staging-<id>-<uuid>/`.
/// 2. If `plugins_dir/<id>` already exists, copies the existing version into
///    `backups_dir/<id>/<old_version>/` and prunes old backups to keep at most 5.
/// 3. Atomically swaps staging directory into `plugins_dir/<id>` (Windows-safe: moves existing
///    target to `.old-<id>-<uuid>`, renames staging into place, and restores `.old` on failure).
pub fn install_extracted_package(
    plugins_dir: &Path,
    backups_dir: &Path,
    pkg: &ExtractedPluginPackage,
    source_meta: Option<&PluginSourceMetadata>,
) -> Result<PathBuf> {
    let plugin_id = &pkg.manifest.id;
    if !is_valid_plugin_id(plugin_id) {
        bail!("invalid plugin id '{plugin_id}'");
    }

    fs::create_dir_all(plugins_dir).with_context(|| {
        format!(
            "failed to create plugins directory {}",
            plugins_dir.display()
        )
    })?;

    let staging_dir = plugins_dir.join(format!(".staging-{plugin_id}-{}", Uuid::new_v4()));
    let write_res: Result<()> = (|| {
        fs::create_dir_all(&staging_dir).with_context(|| {
            format!(
                "failed to create staging directory {}",
                staging_dir.display()
            )
        })?;

        let manifest_json = serde_json::to_string_pretty(&pkg.manifest)
            .context("failed to serialize manifest.json")?;
        fs::write(staging_dir.join("manifest.json"), manifest_json)
            .context("failed to write staged manifest.json")?;
        fs::write(staging_dir.join("index.js"), &pkg.code)
            .context("failed to write staged index.js")?;

        if let Some(readme) = &pkg.readme {
            fs::write(staging_dir.join("README.md"), readme)
                .context("failed to write staged README.md")?;
        }

        if let Some(meta) = source_meta {
            let meta_json = serde_json::to_string_pretty(meta)
                .context("failed to serialize .source.json")?;
            fs::write(staging_dir.join(SOURCE_METADATA_FILE), meta_json)
                .context("failed to write staged .source.json")?;
        }

        Ok(())
    })();

    if let Err(err) = write_res {
        let _ = fs::remove_dir_all(&staging_dir);
        return Err(err);
    }

    let dest_dir = plugins_dir.join(plugin_id);

    // Back up existing installed plugin version before swapping.
    if dest_dir.is_dir()
        && let Err(err) = backup_existing_plugin(&dest_dir, backups_dir, plugin_id)
    {
        let _ = fs::remove_dir_all(&staging_dir);
        return Err(err);
    }

    if let Err(err) = atomic_swap_dir(&staging_dir, &dest_dir) {
        let _ = fs::remove_dir_all(&staging_dir);
        return Err(err);
    }

    Ok(dest_dir)
}

fn backup_existing_plugin(existing_dir: &Path, backups_dir: &Path, plugin_id: &str) -> Result<()> {
    let old_version = read_dir_version(existing_dir)
        .unwrap_or_else(|| format!("unknown-{}", chrono::Utc::now().timestamp()));
    validate_version_segment(&old_version)?;

    let plugin_backups_root = backups_dir.join(plugin_id);
    fs::create_dir_all(&plugin_backups_root).with_context(|| {
        format!(
            "failed to create plugin backups directory {}",
            plugin_backups_root.display()
        )
    })?;

    let backup_staging =
        plugin_backups_root.join(format!(".staging-backup-{}", Uuid::new_v4()));
    if let Err(err) = copy_dir_recursive(existing_dir, &backup_staging) {
        let _ = fs::remove_dir_all(&backup_staging);
        return Err(err);
    }

    let backup_dest = plugin_backups_root.join(&old_version);
    if let Err(err) = atomic_swap_dir(&backup_staging, &backup_dest) {
        let _ = fs::remove_dir_all(&backup_staging);
        return Err(err);
    }

    prune_plugin_backups(backups_dir, plugin_id, MAX_PLUGIN_BACKUPS)?;
    Ok(())
}

fn read_dir_version(dir: &Path) -> Option<String> {
    let raw = fs::read_to_string(dir.join("manifest.json")).ok()?;
    let manifest: PluginManifest = serde_json::from_str(&raw).ok()?;
    Some(manifest.version)
}

fn prune_plugin_backups(backups_dir: &Path, plugin_id: &str, max_keep: usize) -> Result<()> {
    let versions = list_backups(backups_dir, plugin_id)?;
    if versions.len() <= max_keep {
        return Ok(());
    }
    let root = backups_dir.join(plugin_id);
    for old_ver in versions.into_iter().skip(max_keep) {
        let old_dir = root.join(&old_ver);
        if let Err(err) = fs::remove_dir_all(&old_dir)
            && err.kind() != ErrorKind::NotFound
        {
            return Err(err).with_context(|| {
                format!("failed to remove pruned backup {}", old_dir.display())
            });
        }
    }
    Ok(())
}

/// Lists available backup versions for `plugin_id`, sorted newest SemVer first.
pub fn list_backups(backups_dir: &Path, plugin_id: &str) -> Result<Vec<String>> {
    if !is_valid_plugin_id(plugin_id) {
        bail!("invalid plugin id '{plugin_id}'");
    }

    let plugin_backups_root = backups_dir.join(plugin_id);
    if !plugin_backups_root.is_dir() {
        return Ok(Vec::new());
    }

    let mut versions = Vec::new();
    for entry in fs::read_dir(&plugin_backups_root).with_context(|| {
        format!(
            "failed to read plugin backups directory {}",
            plugin_backups_root.display()
        )
    })? {
        let entry = entry?;
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if name.starts_with('.') {
            continue;
        }
        if path.join("manifest.json").is_file() && path.join("index.js").is_file() {
            versions.push(name.to_string());
        }
    }

    versions.sort_by(|a, b| compare_versions_desc(a, b));
    Ok(versions)
}

fn compare_versions_desc(a: &str, b: &str) -> std::cmp::Ordering {
    match (Version::parse(a), Version::parse(b)) {
        (Ok(va), Ok(vb)) => vb.cmp(&va),
        (Ok(_), Err(_)) => std::cmp::Ordering::Less,
        (Err(_), Ok(_)) => std::cmp::Ordering::Greater,
        (Err(_), Err(_)) => b.cmp(a),
    }
}

/// Resolves the backup directory and version string for a rollback without mutating `plugins_dir`.
pub fn resolve_rollback_backup(
    backups_dir: &Path,
    plugin_id: &str,
    target_version: Option<&str>,
) -> Result<(String, PathBuf)> {
    if !is_valid_plugin_id(plugin_id) {
        bail!("invalid plugin id '{plugin_id}'");
    }

    let version = match target_version {
        Some(ver) => {
            validate_version_segment(ver)?;
            ver.to_string()
        }
        None => {
            let backups = list_backups(backups_dir, plugin_id)?;
            backups.into_iter().next().ok_or_else(|| {
                anyhow!("no backups available for plugin '{plugin_id}'")
            })?
        }
    };

    let backup_dir = backups_dir.join(plugin_id).join(&version);
    if !backup_dir.is_dir()
        || !backup_dir.join("manifest.json").is_file()
        || !backup_dir.join("index.js").is_file()
    {
        bail!("backup version '{version}' not found for plugin '{plugin_id}'");
    }

    Ok((version, backup_dir))
}

/// Atomically restores the specified (or latest SemVer) backup of `plugin_id` into `plugins_dir/<id>`,
/// returning the restored version string.
pub fn rollback_plugin(
    plugins_dir: &Path,
    backups_dir: &Path,
    plugin_id: &str,
    target_version: Option<&str>,
) -> Result<String> {
    let (version, backup_dir) = resolve_rollback_backup(backups_dir, plugin_id, target_version)?;

    fs::create_dir_all(plugins_dir).with_context(|| {
        format!(
            "failed to create plugins directory {}",
            plugins_dir.display()
        )
    })?;

    let staging_dir =
        plugins_dir.join(format!(".staging-rollback-{plugin_id}-{}", Uuid::new_v4()));
    if let Err(err) = copy_dir_recursive(&backup_dir, &staging_dir) {
        let _ = fs::remove_dir_all(&staging_dir);
        return Err(err);
    }

    let dest_dir = plugins_dir.join(plugin_id);
    if let Err(err) = atomic_swap_dir(&staging_dir, &dest_dir) {
        let _ = fs::remove_dir_all(&staging_dir);
        return Err(err);
    }

    Ok(version)
}

/// Reads `.source.json` inside `dir` if present and valid.
pub fn read_source_metadata(dir: &Path) -> Option<PluginSourceMetadata> {
    let raw = fs::read_to_string(dir.join(SOURCE_METADATA_FILE)).ok()?;
    serde_json::from_str(&raw).ok()
}

fn copy_dir_recursive(src: &Path, dst: &Path) -> Result<()> {
    fs::create_dir_all(dst)
        .with_context(|| format!("failed to create directory {}", dst.display()))?;
    for entry in fs::read_dir(src)
        .with_context(|| format!("failed to read directory {}", src.display()))?
    {
        let entry = entry?;
        let file_type = entry.file_type()?;
        let src_path = entry.path();
        let dst_path = dst.join(entry.file_name());
        if file_type.is_dir() {
            copy_dir_recursive(&src_path, &dst_path)?;
        } else if file_type.is_file() {
            fs::copy(&src_path, &dst_path).with_context(|| {
                format!(
                    "failed to copy {} to {}",
                    src_path.display(),
                    dst_path.display()
                )
            })?;
        }
    }
    Ok(())
}

/// Atomically swaps `staging` into `dest`, safe across POSIX and Windows.
///
/// If `dest` exists, moves `dest` to a sibling `.old-<uuid>`, renames `staging` -> `dest`,
/// and removes `.old-<uuid>` on success (or restores `.old-<uuid>` -> `dest` if rename fails).
fn atomic_swap_dir(staging: &Path, dest: &Path) -> Result<()> {
    if !dest.exists() {
        return rename_dir_with_retry(staging, dest).with_context(|| {
            format!(
                "failed to move staging dir {} to {}",
                staging.display(),
                dest.display()
            )
        });
    }

    let parent = dest
        .parent()
        .ok_or_else(|| anyhow!("destination {} has no parent directory", dest.display()))?;
    let old_tmp = parent.join(format!(".old-{}", Uuid::new_v4()));

    rename_dir_with_retry(dest, &old_tmp).with_context(|| {
        format!(
            "failed to move existing plugin dir {} to temporary backup {}",
            dest.display(),
            old_tmp.display()
        )
    })?;

    if let Err(swap_err) = rename_dir_with_retry(staging, dest) {
        // Attempt rollback of original directory so the existing install stays intact.
        if let Err(rb_err) = rename_dir_with_retry(&old_tmp, dest) {
            tracing::error!(
                old = %old_tmp.display(),
                dest = %dest.display(),
                error = %rb_err,
                "failed to restore previous plugin directory after swap failure"
            );
        }
        return Err(swap_err).with_context(|| {
            format!(
                "failed to swap staged plugin dir {} into {}",
                staging.display(),
                dest.display()
            )
        });
    }

    if let Err(err) = fs::remove_dir_all(&old_tmp) {
        tracing::warn!(
            path = %old_tmp.display(),
            error = %err,
            "failed to clean up previous temporary plugin directory"
        );
    }

    Ok(())
}

#[cfg(windows)]
fn rename_dir_with_retry(from: &Path, to: &Path) -> std::io::Result<()> {
    let mut last_err = match fs::rename(from, to) {
        Ok(()) => return Ok(()),
        Err(err) => err,
    };

    for delay_ms in [10u64, 20, 40, 80, 160] {
        std::thread::sleep(std::time::Duration::from_millis(delay_ms));
        match fs::rename(from, to) {
            Ok(()) => return Ok(()),
            Err(err) => last_err = err,
        }
    }

    Err(last_err)
}

#[cfg(not(windows))]
fn rename_dir_with_retry(from: &Path, to: &Path) -> std::io::Result<()> {
    fs::rename(from, to)
}
