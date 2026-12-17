//! Embedded built-in plugins registry and SDK self-documentation assets.

use firefly_core::control_api::{CONTROL_API_VERSION, SdkExampleDto};
use serde_json::{Value, json};

use crate::VERSION;
use crate::manifest::{
    LoadedPlugin, PluginManifest, PluginSource, VALID_HOOKS, VALID_PERMISSIONS, VALID_PROTOCOLS,
};

/// Host capability bridge API version exposed to plugins via `ctx.apiVersion`.
pub const HOST_API_VERSION: &str = "1.0";

/// Embedded `@firefly/plugin-sdk` TypeScript definitions (`packages/plugin-sdk/index.d.ts`).
pub const SDK_TYPES_DTS: &str = include_str!("../../../packages/plugin-sdk/index.d.ts");

/// Embedded plugin manifest JSON Schema (`packages/plugin-sdk/manifest.schema.json`).
pub const SDK_MANIFEST_SCHEMA_JSON: &str =
    include_str!("../../../packages/plugin-sdk/manifest.schema.json");

const AUTO_RETRY_MANIFEST: &str = include_str!("../../../plugins/auto-retry/manifest.json");
const AUTO_RETRY_CODE: &str = include_str!("../../../plugins/auto-retry/dist/index.js");
const AUTO_RETRY_SOURCE_TS: &str = include_str!("../../../plugins/auto-retry/src/index.ts");
const AUTO_RETRY_README: &str = include_str!("../../../plugins/auto-retry/README.md");

const CODEX_COMPAT_MANIFEST: &str = include_str!("../../../plugins/codex-compat/manifest.json");
const CODEX_COMPAT_CODE: &str = include_str!("../../../plugins/codex-compat/dist/index.js");
const CODEX_COMPAT_SOURCE_TS: &str = include_str!("../../../plugins/codex-compat/src/index.ts");
const CODEX_COMPAT_README: &str = include_str!("../../../plugins/codex-compat/README.md");

const ANYROUTER_WEBSEARCH_MANIFEST: &str =
    include_str!("../../../plugins/anyrouter-websearch/manifest.json");
const ANYROUTER_WEBSEARCH_CODE: &str =
    include_str!("../../../plugins/anyrouter-websearch/dist/index.js");
const ANYROUTER_WEBSEARCH_SOURCE_TS: &str =
    include_str!("../../../plugins/anyrouter-websearch/src/index.ts");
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

fn build_sdk_example(manifest_json: &str, source_ts: &str, readme: &str) -> SdkExampleDto {
    let manifest_val: Value = serde_json::from_str(manifest_json)
        .expect("embedded built-in plugin manifest.json must be valid JSON");
    let manifest: PluginManifest = serde_json::from_value(manifest_val.clone())
        .expect("embedded built-in plugin manifest.json must match PluginManifest");
    SdkExampleDto {
        id: manifest.id,
        display_name: manifest.display_name,
        description: manifest.description,
        manifest: manifest_val,
        source_ts: source_ts.to_string(),
        readme: readme.to_string(),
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

/// Returns the parsed JSON Schema for plugin `manifest.json`.
pub fn sdk_manifest_schema() -> Value {
    serde_json::from_str(SDK_MANIFEST_SCHEMA_JSON)
        .expect("embedded manifest.schema.json must be valid JSON")
}

/// Returns the embedded built-in plugin examples including original TypeScript sources.
pub fn sdk_examples() -> Vec<SdkExampleDto> {
    vec![
        build_sdk_example(AUTO_RETRY_MANIFEST, AUTO_RETRY_SOURCE_TS, AUTO_RETRY_README),
        build_sdk_example(
            CODEX_COMPAT_MANIFEST,
            CODEX_COMPAT_SOURCE_TS,
            CODEX_COMPAT_README,
        ),
        build_sdk_example(
            ANYROUTER_WEBSEARCH_MANIFEST,
            ANYROUTER_WEBSEARCH_SOURCE_TS,
            ANYROUTER_WEBSEARCH_README,
        ),
    ]
}

/// Looks up a single embedded SDK plugin example by plugin ID.
pub fn sdk_example(id: &str) -> Option<SdkExampleDto> {
    sdk_examples().into_iter().find(|ex| ex.id == id)
}

/// Returns the structured SDK self-documentation overview tailored for Agent Harnesses.
pub fn sdk_overview() -> Value {
    json!({
        "app": "firefly",
        "displayName": "萤火",
        "apiVersion": CONTROL_API_VERSION,
        "hostApiVersion": HOST_API_VERSION,
        "hostVersion": VERSION,
        "architecture": {
            "runtime": "Embedded QuickJS ES2022 worker pool (2-4 workers, 32 MiB heap / 1 MiB stack per worker)",
            "sandbox": "No Node.js or browser DOM globals (process, Buffer, fs, fetch, window, console). All host capabilities go through ctx (HostContext) and require matching manifest.permissions.",
            "staticPreFilter": "Rust host checks manifest.protocols, manifest.match.methods, and manifest.match.pathPrefixes in memory BEFORE acquiring a QuickJS worker.",
            "failSafe": "Uncaught plugin exceptions or timeouts fail safe to pass and are recorded in plugin_executions without crashing the proxy.",
            "bundleFormat": {
                "bundler": "esbuild",
                "format": "iife",
                "globalName": "__fireflyPlugin",
                "target": "es2022",
                "platform": "neutral",
                "entry": "dist/index.js (or index.js inside installed directory / ZIP)"
            }
        },
        "protocols": VALID_PROTOCOLS,
        "hooks": [
            {
                "name": "onRequest",
                "description": "Inspect, rewrite (path/query/headers/body), or short-circuit (respond with JSON/text/SSE) an incoming request before upstream dispatch.",
                "actions": ["pass", "rewrite", "respond"]
            },
            {
                "name": "classifyAttempt",
                "description": "Classify pre-output upstream failures (connect/headers/sse_probe/response_body/idle_timeout) into bounded bucketed retries or terminal failures.",
                "actions": ["pass", "retry", "fail"]
            },
            {
                "name": "onResponseHeaders",
                "description": "Inspect or modify upstream HTTP response headers, or convert invalid responses into structured protocol errors.",
                "actions": ["pass", "modify_headers", "protocol_error"]
            },
            {
                "name": "onSseEvent",
                "description": "Inspect, replace, or drop individual upstream SSE frames on streaming responses.",
                "actions": ["pass", "replace", "drop"]
            },
            {
                "name": "onResponseBody",
                "description": "Inspect or transform non-SSE upstream response bodies (e.g. convert JSON errors after SSE heartbeat into terminal SSE error frames).",
                "actions": ["pass", "replace", "sse_events"]
            },
            {
                "name": "onEnrichDiagnostics",
                "description": "Extract sanitized sessionId, sessionTitle, and extra diagnostic fields for SQLite trace logs.",
                "returns": ["sessionId", "sessionTitle", "extra"]
            }
        ],
        "validHooks": VALID_HOOKS,
        "permissions": [
            {
                "name": "upstream_fetch",
                "description": "Allows calling ctx.http.fetch(...) and raises onRequest execution timeout from 5s to 120s."
            },
            {
                "name": "site_auth_delegate",
                "description": "Allows setting useSiteAuth: true in ctx.http.fetch(...) so Rust injects site credentials on same-origin requests without exposing keys to JS."
            },
            {
                "name": "storage",
                "description": "Allows plugin-scoped SQLite KV persistence via ctx.storage.{get,set,delete}."
            },
            {
                "name": "fs_read_whitelist",
                "description": "Allows read-only text file access inside host-whitelisted directories (e.g. ~/.codex) via ctx.fs.readText(...)."
            }
        ],
        "validPermissions": VALID_PERMISSIONS,
        "hostContext": {
            "apiVersion": "string ('1.0')",
            "config": "Merged config: manifest.defaultConfig < global plugin_configs < site binding config",
            "site": "Sanitized active SiteConfig (id, name, baseUrl, protocols, authMode, hasApiKey — raw apiKey is NEVER exposed)",
            "request": "Request metadata (id, protocol, method, path, query, attempt, bucketRetries, totalRetries, elapsedMs)",
            "http": "ctx.http.fetch(url, init) — requires upstream_fetch permission; respects site/global proxy and client cancellation",
            "storage": "ctx.storage.{get,set,delete} — requires storage permission",
            "fs": "ctx.fs.readText(path, { maxBytes, timeoutMs }) — requires fs_read_whitelist permission",
            "log": "ctx.log.{debug,info,warn,error}(message, fields?)",
            "protocols": "Built-in protocol helper namespace (ctx.protocols.anthropic, openai, gemini, sse)"
        },
        "manifestRequirements": {
            "manifestVersion": 1,
            "requiredFields": [
                "manifestVersion",
                "id",
                "version",
                "name",
                "displayName",
                "description",
                "protocols"
            ],
            "localization": "displayName and description MUST be clear Chinese strings shown in the Firefly desktop UI and CLI.",
            "schemaEndpoint": "/api/v1/sdk/manifest-schema",
            "typesEndpoint": "/api/v1/sdk/types"
        },
        "workflow": [
            "1. Inspect SDK overview, types (/api/v1/sdk/types), manifest schema (/api/v1/sdk/manifest-schema), and built-in examples (/api/v1/sdk/examples).",
            "2. Scaffold a plugin project (`firefly plugin scaffold <dir> --id <id> --protocol <proto>`).",
            "3. Implement hooks using `export default definePlugin({ ... })` and bundle to `dist/index.js`.",
            "4. Validate manifest + QuickJS sandbox loadability via `POST /api/v1/debug/validate-plugin` (`firefly plugin validate <path>`).",
            "5. Install via `POST /api/v1/plugins/install/zip` or copy into `~/.firefly/plugins/<id>/` and hot-reload (`POST /api/v1/plugins/{id}/reload`).",
            "6. Test against synthetic or historical traffic via `POST /api/v1/debug/test-pipeline` and `POST /api/v1/debug/replay`."
        ],
        "endpoints": {
            "overview": "GET /api/v1/sdk/overview",
            "types": "GET /api/v1/sdk/types",
            "manifestSchema": "GET /api/v1/sdk/manifest-schema",
            "examples": "GET /api/v1/sdk/examples",
            "exampleDetail": "GET /api/v1/sdk/examples/{id}",
            "validatePlugin": "POST /api/v1/debug/validate-plugin",
            "testPipeline": "POST /api/v1/debug/test-pipeline",
            "replay": "POST /api/v1/debug/replay"
        },
        "cliCommands": [
            "firefly status [--json]",
            "firefly live [--watch] [--json]",
            "firefly logs [--site X] [--status 429] [--plugin Y] [--limit 50] [--json]",
            "firefly trace <request-id> [--json]",
            "firefly site list|show|probe|activate ...",
            "firefly plugin list|show|reload|enable|disable|install|pack|check-updates|update|rollback ...",
            "firefly plugin scaffold <dir> --id <id> --protocol <p>",
            "firefly plugin validate <path> [--json]",
            "firefly sdk overview|types|schema|examples [id] [--json]",
            "firefly debug test --site <id> --request <file.json> [--json]",
            "firefly debug replay <request-id> [--site <id>] [--json]"
        ]
    })
}
