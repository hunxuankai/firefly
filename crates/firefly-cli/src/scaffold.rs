//! Offline TypeScript plugin project scaffolder (`firefly plugin scaffold`).

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use firefly_plugins::manifest::{PluginManifest, VALID_PROTOCOLS, is_valid_plugin_id};
use serde::Serialize;
use serde_json::json;

/// Parameters for generating a new Firefly QuickJS plugin project.
#[derive(Debug, Clone)]
pub struct ScaffoldOptions {
    pub dir: PathBuf,
    pub id: String,
    pub display_name: Option<String>,
    pub description: Option<String>,
    pub protocol: String,
}

/// Summary returned after scaffolding a plugin project.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ScaffoldResult {
    pub id: String,
    pub display_name: String,
    pub description: String,
    pub protocol: String,
    pub directory: String,
    pub files: Vec<String>,
}

fn title_case_from_slug(slug: &str) -> String {
    slug.split('-')
        .filter(|part| !part.is_empty())
        .map(|part| {
            let mut chars = part.chars();
            match chars.next() {
                Some(first) => format!("{}{}", first.to_ascii_uppercase(), chars.as_str()),
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn build_manifest_json(
    id: &str,
    name: &str,
    display_name: &str,
    description: &str,
    protocol: &str,
) -> Result<String> {
    let tags: Vec<String> = if protocol == "*" {
        vec!["custom".to_string()]
    } else {
        vec![protocol.to_string(), "custom".to_string()]
    };

    let value = json!({
        "manifestVersion": 1,
        "id": id,
        "version": "0.1.0",
        "minHostVersion": "0.1.0",
        "name": name,
        "displayName": display_name,
        "description": description,
        "author": "Firefly Developer",
        "tags": tags,
        "protocols": [protocol],
        "hooks": ["onRequest"],
        "permissions": [],
        "configSchema": {
            "type": "object",
            "additionalProperties": false,
            "properties": {
                "enabled": {
                    "type": "boolean",
                    "title": "启用插件逻辑",
                    "description": "控制该插件是否在请求链路中生效。",
                    "default": true
                }
            }
        },
        "defaultConfig": {
            "enabled": true
        }
    });

    // Self-check against Firefly's Rust manifest contract before writing to disk.
    let parsed: PluginManifest =
        serde_json::from_value(value.clone()).context("internal scaffold manifest error")?;
    parsed
        .validate(firefly_plugins::VERSION)
        .context("scaffolded manifest failed validation")?;

    let mut formatted =
        serde_json::to_string_pretty(&value).context("failed to serialize manifest.json")?;
    formatted.push('\n');
    Ok(formatted)
}

fn build_src_index_ts(id: &str, display_name: &str) -> String {
    format!(
        r#"import type {{
  HostContext,
  RequestHookInput,
  RequestHookResult,
}} from "@firefly/plugin-sdk";

export interface PluginConfig {{
  enabled: boolean;
}}

/**
 * {display_name} ({id})
 *
 * Runs inside Firefly's embedded QuickJS ES2022 sandbox.
 * All host capabilities must go through `ctx` (no Node.js or DOM globals).
 */
export default definePlugin<PluginConfig>({{
  async onRequest(
    req: RequestHookInput,
    ctx: HostContext<PluginConfig>,
  ): Promise<RequestHookResult | void> {{
    if (ctx.config?.enabled === false) {{
      return {{ action: "pass" }};
    }}

    ctx.log.debug("{id} inspecting request", {{
      method: req.method,
      path: req.path,
      protocol: ctx.request.protocol,
    }});

    return {{ action: "pass" }};
  }},
}});
"#
    )
}

fn build_dist_index_js(id: &str) -> String {
    // QuickJS-compatible IIFE bundle matching `packages/plugin-sdk/scripts/build-plugins.mjs`.
    format!(
        r#"var __fireflyPlugin = (() => {{
  function definePlugin(plugin) {{
    return plugin;
  }}

  var plugin = definePlugin({{
    async onRequest(req, ctx) {{
      if (ctx.config && ctx.config.enabled === false) {{
        return {{ action: "pass" }};
      }}
      if (ctx.log && typeof ctx.log.debug === "function") {{
        ctx.log.debug("{id} inspecting request", {{
          method: req.method,
          path: req.path,
          protocol: ctx.request ? ctx.request.protocol : undefined,
        }});
      }}
      return {{ action: "pass" }};
    }},
  }});

  return {{ default: plugin }};
}})();
if (typeof __fireflyPlugin !== "undefined" && __fireflyPlugin && __fireflyPlugin.default) {{
  globalThis.__fireflyPlugin = __fireflyPlugin.default;
}} else if (typeof __fireflyPlugin !== "undefined") {{
  globalThis.__fireflyPlugin = __fireflyPlugin;
}}
"#
    )
}

fn build_package_json(id: &str, description: &str) -> Result<String> {
    let footer = "if (typeof __fireflyPlugin !== 'undefined' && __fireflyPlugin && __fireflyPlugin.default) { globalThis.__fireflyPlugin = __fireflyPlugin.default; } else if (typeof __fireflyPlugin !== 'undefined') { globalThis.__fireflyPlugin = __fireflyPlugin; }";
    let build_cmd = format!(
        "esbuild src/index.ts --bundle --format=iife --global-name=__fireflyPlugin --target=es2022 --platform=neutral --outfile=dist/index.js --footer:js=\"{footer}\" && node -e \"require('fs').copyFileSync('dist/index.js','index.js')\""
    );

    let pkg = json!({
        "name": format!("@firefly-plugin/{id}"),
        "version": "0.1.0",
        "private": true,
        "type": "module",
        "description": description,
        "scripts": {
            "build": build_cmd,
            "typecheck": "tsc --noEmit -p tsconfig.json"
        },
        "devDependencies": {
            "esbuild": "^0.25.0",
            "typescript": "^5.8.0"
        }
    });

    let mut formatted =
        serde_json::to_string_pretty(&pkg).context("failed to serialize package.json")?;
    formatted.push('\n');
    Ok(formatted)
}

fn build_tsconfig_json() -> String {
    r#"{
  "compilerOptions": {
    "target": "ES2022",
    "module": "ESNext",
    "moduleResolution": "Bundler",
    "lib": ["ES2022"],
    "baseUrl": ".",
    "paths": {
      "@firefly/plugin-sdk": ["./firefly-plugin-sdk.d.ts"]
    },
    "strict": true,
    "noEmit": true,
    "skipLibCheck": true,
    "isolatedModules": true,
    "types": []
  },
  "include": ["src/**/*.ts", "firefly-plugin-sdk.d.ts"]
}
"#
    .to_string()
}

fn build_readme_md(id: &str, display_name: &str, description: &str, protocol: &str) -> String {
    format!(
        r#"# {display_name} (`{id}`)

{description}

## Metadata

- **Plugin ID**: `{id}`
- **Protocol**: `{protocol}`
- **Hooks**: `onRequest`

## Development Workflow

```bash
# 1. Inspect Firefly Plugin SDK types & overview
firefly sdk overview --json
firefly sdk types > firefly-plugin-sdk.d.ts

# 2. Build TypeScript into QuickJS-ready IIFE bundle (dist/index.js & index.js)
npm run build

# 3. Validate manifest + QuickJS sandbox loadability
firefly plugin validate . --json

# 4. Pack or install & hot-reload into Firefly
firefly plugin reload {id} --json
```
"#
    )
}

fn write_file(path: &Path, content: &str) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("failed to create directory {}", parent.display()))?;
    }
    fs::write(path, content).with_context(|| format!("failed to write {}", path.display()))
}

/// Generates a complete, immediately QuickJS-valid TypeScript Firefly plugin project in `opts.dir`.
pub fn scaffold_plugin(opts: &ScaffoldOptions) -> Result<ScaffoldResult> {
    let id = opts.id.trim();
    if !is_valid_plugin_id(id) {
        bail!("invalid plugin id '{id}': must match ^[a-z0-9][a-z0-9-]{{0,63}}$");
    }

    let protocol = opts.protocol.trim();
    if !VALID_PROTOCOLS.contains(&protocol) {
        bail!(
            "invalid protocol '{protocol}': expected one of {}",
            VALID_PROTOCOLS.join(", ")
        );
    }

    let name = title_case_from_slug(id);
    let display_name = opts
        .display_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| name.clone());
    let description = opts
        .description
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| format!("{display_name} Firefly 协议适配插件"));

    fs::create_dir_all(&opts.dir)
        .with_context(|| format!("failed to create plugin directory {}", opts.dir.display()))?;

    let manifest_content = build_manifest_json(id, &name, &display_name, &description, protocol)?;
    let src_index_content = build_src_index_ts(id, &display_name);
    let dist_index_content = build_dist_index_js(id);
    let package_json_content = build_package_json(id, &description)?;
    let tsconfig_content = build_tsconfig_json();
    let readme_content = build_readme_md(id, &display_name, &description, protocol);

    let file_specs: Vec<(&str, String)> = vec![
        ("manifest.json", manifest_content),
        ("src/index.ts", src_index_content),
        ("dist/index.js", dist_index_content.clone()),
        ("index.js", dist_index_content),
        ("firefly-plugin-sdk.d.ts", firefly_plugins::builtin::SDK_TYPES_DTS.to_string()),
        ("package.json", package_json_content),
        ("tsconfig.json", tsconfig_content),
        ("README.md", readme_content),
    ];

    let mut created_files = Vec::with_capacity(file_specs.len());
    for (rel, content) in file_specs {
        let full_path = opts.dir.join(rel);
        write_file(&full_path, &content)?;
        created_files.push(rel.to_string());
    }

    let dir_display = crate::client::normalize_display_path(&opts.dir)
        .display()
        .to_string();

    Ok(ScaffoldResult {
        id: id.to_string(),
        display_name,
        description,
        protocol: protocol.to_string(),
        directory: dir_display,
        files: created_files,
    })
}
