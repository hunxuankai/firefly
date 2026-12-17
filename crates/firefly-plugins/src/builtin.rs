//! Embedded built-in plugins registry (populated in Tasks 7–9).

use crate::VERSION;
use crate::manifest::{LoadedPlugin, PluginManifest, PluginSource};

/// Host capability bridge API version exposed to plugins via `ctx.apiVersion`.
pub const HOST_API_VERSION: &str = "1.0";

const AUTO_RETRY_MANIFEST: &str = include_str!("../../../plugins/auto-retry/manifest.json");
const AUTO_RETRY_CODE: &str = include_str!("../../../plugins/auto-retry/dist/index.js");
const AUTO_RETRY_README: &str = include_str!("../../../plugins/auto-retry/README.md");

const CODEX_COMPAT_MANIFEST: &str = include_str!("../../../plugins/codex-compat/manifest.json");
const CODEX_COMPAT_CODE: &str = include_str!("../../../plugins/codex-compat/dist/index.js");
const CODEX_COMPAT_README: &str = include_str!("../../../plugins/codex-compat/README.md");

const ANYROUTER_WEBSEARCH_MANIFEST: &str =
    include_str!("../../../plugins/anyrouter-websearch/manifest.json");
const ANYROUTER_WEBSEARCH_CODE: &str =
    include_str!("../../../plugins/anyrouter-websearch/dist/index.js");
const ANYROUTER_WEBSEARCH_README: &str =
    include_str!("../../../plugins/anyrouter-websearch/README.md");

fn load_embedded_plugin(manifest_json: &str, code: &str, readme: &str) -> LoadedPlugin {
    let manifest: PluginManifest = serde_json::from_str(manifest_json)
        .expect("embedded built-in plugin manifest.json must be valid JSON");
    manifest
        .validate(VERSION)
        .expect("embedded built-in plugin manifest must pass validation");
    LoadedPlugin {
        manifest,
        source: PluginSource::BuiltIn,
        code: code.to_string(),
        readme: Some(readme.to_string()),
        dir_path: None,
        builtin_override: false,
    }
}

/// Returns the list of built-in plugins embedded into the Firefly binary.
pub fn builtin_plugins() -> Vec<LoadedPlugin> {
    vec![
        load_embedded_plugin(AUTO_RETRY_MANIFEST, AUTO_RETRY_CODE, AUTO_RETRY_README),
        load_embedded_plugin(CODEX_COMPAT_MANIFEST, CODEX_COMPAT_CODE, CODEX_COMPAT_README),
        load_embedded_plugin(
            ANYROUTER_WEBSEARCH_MANIFEST,
            ANYROUTER_WEBSEARCH_CODE,
            ANYROUTER_WEBSEARCH_README,
        ),
    ]
}
