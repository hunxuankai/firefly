#!/usr/bin/env node
/**
 * Firefly Plugin Build Pipeline
 *
 * Scans `plugins/*` (or a single plugin via `--plugin <id>`), validates `manifest.json`
 * against Firefly's Rust manifest contract, runs strict TypeScript type-checking against
 * `@firefly/plugin-sdk`, and bundles `src/index.ts` -> `dist/index.js` using esbuild in
 * QuickJS-compatible IIFE format.
 */

import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import * as esbuild from "esbuild";
import ts from "typescript";

const __filename = fileURLToPath(import.meta.url);
const __dirname = path.dirname(__filename);

export const SDK_DIR = path.resolve(__dirname, "..");
export const REPO_ROOT = path.resolve(SDK_DIR, "..", "..");
export const DEFAULT_PLUGINS_DIR = path.join(REPO_ROOT, "plugins");
export const SDK_TYPES_PATH = path.join(SDK_DIR, "index.d.ts");

export const SUPPORTED_MANIFEST_VERSION = 1;
export const VALID_PROTOCOLS = new Set(["openai", "anthropic", "gemini", "*"]);
export const VALID_HOOKS = new Set([
  "onRequest",
  "classifyAttempt",
  "onResponseHeaders",
  "onSseEvent",
  "onResponseBody",
  "onEnrichDiagnostics",
]);
export const VALID_PERMISSIONS = new Set([
  "upstream_fetch",
  "site_auth_delegate",
  "storage",
  "fs_read_whitelist",
]);

const PLUGIN_ID_RE = /^[a-z0-9][a-z0-9-]{0,63}$/;
const SEMVER_RE =
  /^(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)(?:-((?:0|[1-9]\d*|\d*[a-zA-Z-][0-9a-zA-Z-]*)(?:\.(?:0|[1-9]\d*|\d*[a-zA-Z-][0-9a-zA-Z-]*))*))?(?:\+([0-9a-zA-Z-]+(?:\.[0-9a-zA-Z-]+)*))?$/;

const PLUGIN_FOOTER =
  "if (typeof __fireflyPlugin !== 'undefined' && __fireflyPlugin && __fireflyPlugin.default) { globalThis.__fireflyPlugin = __fireflyPlugin.default; } else if (typeof __fireflyPlugin !== 'undefined') { globalThis.__fireflyPlugin = __fireflyPlugin; }";

function isPlainObject(val) {
  return val !== null && typeof val === "object" && !Array.isArray(val);
}

/**
 * Validates a parsed `manifest.json` object against the exact contract enforced by
 * `crates/firefly-plugins/src/manifest.rs`.
 *
 * @param {unknown} manifest
 * @param {string} [expectedDirName]
 * @returns {string[]} List of validation error messages (empty when valid).
 */
export function validateManifest(manifest, expectedDirName) {
  const errors = [];
  if (!isPlainObject(manifest)) {
    return ["manifest.json must contain a JSON object"];
  }

  if (manifest.manifestVersion !== SUPPORTED_MANIFEST_VERSION) {
    errors.push(
      `unsupported manifestVersion ${JSON.stringify(manifest.manifestVersion)}: expected ${SUPPORTED_MANIFEST_VERSION}`,
    );
  }

  if (typeof manifest.id !== "string" || !PLUGIN_ID_RE.test(manifest.id)) {
    errors.push(
      `invalid plugin id ${JSON.stringify(manifest.id)}: must match ^[a-z0-9][a-z0-9-]{0,63}$`,
    );
  } else if (expectedDirName && manifest.id !== expectedDirName) {
    errors.push(
      `plugin id "${manifest.id}" does not match directory name "${expectedDirName}"`,
    );
  }

  if (typeof manifest.version !== "string" || !SEMVER_RE.test(manifest.version)) {
    errors.push(
      `invalid plugin SemVer version ${JSON.stringify(manifest.version)}`,
    );
  }

  if (manifest.minHostVersion !== undefined) {
    if (
      typeof manifest.minHostVersion !== "string" ||
      !SEMVER_RE.test(manifest.minHostVersion)
    ) {
      errors.push(
        `invalid minHostVersion ${JSON.stringify(manifest.minHostVersion)}: must be valid SemVer`,
      );
    }
  }

  for (const field of ["name", "displayName", "description"]) {
    if (typeof manifest[field] !== "string" || manifest[field].trim().length === 0) {
      errors.push(`field "${field}" must be a non-empty string`);
    }
  }

  if (manifest.author !== undefined && typeof manifest.author !== "string") {
    errors.push('field "author" must be a string');
  }

  if (manifest.tags !== undefined) {
    if (
      !Array.isArray(manifest.tags) ||
      manifest.tags.some((t) => typeof t !== "string" || t.length === 0)
    ) {
      errors.push('field "tags" must be an array of non-empty strings');
    }
  }

  if (!Array.isArray(manifest.protocols) || manifest.protocols.length === 0) {
    errors.push('field "protocols" must be a non-empty array');
  } else {
    for (const proto of manifest.protocols) {
      if (typeof proto !== "string" || !VALID_PROTOCOLS.has(proto)) {
        errors.push(
          `unsupported protocol ${JSON.stringify(proto)}: expected one of openai, anthropic, gemini, *`,
        );
      }
    }
  }

  if (manifest.match !== undefined) {
    if (!isPlainObject(manifest.match)) {
      errors.push('field "match" must be an object');
    } else {
      if (
        manifest.match.methods !== undefined &&
        (!Array.isArray(manifest.match.methods) ||
          manifest.match.methods.some((m) => typeof m !== "string" || m.length === 0))
      ) {
        errors.push('field "match.methods" must be an array of non-empty strings');
      }
      if (
        manifest.match.pathPrefixes !== undefined &&
        (!Array.isArray(manifest.match.pathPrefixes) ||
          manifest.match.pathPrefixes.some(
            (p) => typeof p !== "string" || p.length === 0,
          ))
      ) {
        errors.push(
          'field "match.pathPrefixes" must be an array of non-empty strings',
        );
      }
    }
  }

  if (manifest.hooks !== undefined) {
    if (!Array.isArray(manifest.hooks)) {
      errors.push('field "hooks" must be an array');
    } else {
      for (const hook of manifest.hooks) {
        if (typeof hook !== "string" || !VALID_HOOKS.has(hook)) {
          errors.push(
            `unsupported hook ${JSON.stringify(hook)}: expected one of ${[...VALID_HOOKS].join(", ")}`,
          );
        }
      }
    }
  }

  if (manifest.permissions !== undefined) {
    if (!Array.isArray(manifest.permissions)) {
      errors.push('field "permissions" must be an array');
    } else {
      for (const perm of manifest.permissions) {
        if (typeof perm !== "string" || !VALID_PERMISSIONS.has(perm)) {
          errors.push(
            `unsupported permission ${JSON.stringify(perm)}: expected one of ${[...VALID_PERMISSIONS].join(", ")}`,
          );
        }
      }
    }
  }

  if (manifest.repository !== undefined) {
    if (!isPlainObject(manifest.repository)) {
      errors.push('field "repository" must be an object');
    } else {
      if (manifest.repository.type !== "github") {
        errors.push(
          `unsupported repository.type ${JSON.stringify(manifest.repository.type)}: expected "github"`,
        );
      }
      if (
        typeof manifest.repository.repo !== "string" ||
        manifest.repository.repo.trim().length === 0
      ) {
        errors.push('field "repository.repo" must be a non-empty string');
      }
      if (
        manifest.repository.subdir !== undefined &&
        (typeof manifest.repository.subdir !== "string" ||
          manifest.repository.subdir.trim().length === 0)
      ) {
        errors.push('field "repository.subdir" must be a non-empty string when provided');
      }
    }
  }

  if (manifest.configSchema !== undefined && !isPlainObject(manifest.configSchema)) {
    errors.push('field "configSchema" must be a JSON object');
  }

  if (manifest.defaultConfig !== undefined && !isPlainObject(manifest.defaultConfig)) {
    errors.push('field "defaultConfig" must be a JSON object');
  }

  return errors;
}

/**
 * Runs strict ES2022 TypeScript type-checking on a plugin's entry point against `@firefly/plugin-sdk`.
 *
 * @param {string} entryPath
 * @param {string} [sdkDir]
 */
export function typecheckPlugin(entryPath, sdkDir = SDK_DIR) {
  const sdkDts = path.join(sdkDir, "index.d.ts");
  /** @type {ts.CompilerOptions} */
  const compilerOptions = {
    target: ts.ScriptTarget.ES2022,
    module: ts.ModuleKind.ESNext,
    moduleResolution: ts.ModuleResolutionKind.Bundler,
    lib: ["lib.es2022.d.ts"],
    strict: true,
    noEmit: true,
    skipLibCheck: true,
    isolatedModules: true,
    baseUrl: sdkDir,
    paths: {
      "@firefly/plugin-sdk": ["./index.d.ts"],
    },
    types: [],
  };

  const program = ts.createProgram([sdkDts, entryPath], compilerOptions);
  const diagnostics = ts.getPreEmitDiagnostics(program);
  const errors = diagnostics.filter(
    (d) => d.category === ts.DiagnosticCategory.Error,
  );

  if (errors.length > 0) {
    const formatted = errors.map((diag) => {
      const msg = ts.flattenDiagnosticMessageText(diag.messageText, "\n");
      if (diag.file && diag.start !== undefined) {
        const { line, character } = diag.file.getLineAndCharacterOfPosition(
          diag.start,
        );
        return `${diag.file.fileName}(${line + 1},${character + 1}): error TS${diag.code}: ${msg}`;
      }
      return `error TS${diag.code}: ${msg}`;
    });
    throw new Error(`TypeScript type-check failed:\n${formatted.join("\n")}`);
  }
}

/**
 * Virtual esbuild plugin resolving runtime imports of `@firefly/plugin-sdk`
 * (e.g. `import { definePlugin } from "@firefly/plugin-sdk"`).
 */
const fireflySdkVirtualPlugin = {
  name: "firefly-plugin-sdk",
  setup(build) {
    build.onResolve({ filter: /^@firefly\/plugin-sdk$/ }, (args) => ({
      path: args.path,
      namespace: "firefly-sdk-ns",
    }));

    build.onLoad({ filter: /.*/, namespace: "firefly-sdk-ns" }, () => ({
      contents: "export function definePlugin(plugin) { return plugin; }\n",
      loader: "js",
    }));
  },
};

function formatBytes(bytes) {
  if (bytes < 1024) {
    return `${bytes} B`;
  }
  return `${(bytes / 1024).toFixed(2)} KiB`;
}

/**
 * Validates, type-checks, and bundles a single plugin directory.
 *
 * @param {string} pluginDir
 * @returns {Promise<{ id: string; version: string; displayName: string; outPath: string; sizeBytes: number }>}
 */
export async function buildPlugin(pluginDir) {
  const dirName = path.basename(pluginDir);
  const manifestPath = path.join(pluginDir, "manifest.json");
  const entryPath = path.join(pluginDir, "src", "index.ts");
  const outDir = path.join(pluginDir, "dist");
  const outPath = path.join(outDir, "index.js");

  if (!fs.existsSync(manifestPath)) {
    throw new Error(`Missing manifest.json in ${pluginDir}`);
  }
  if (!fs.existsSync(entryPath)) {
    throw new Error(`Missing src/index.ts in ${pluginDir}`);
  }

  let manifest;
  try {
    manifest = JSON.parse(fs.readFileSync(manifestPath, "utf8"));
  } catch (err) {
    throw new Error(
      `Failed to parse ${manifestPath}: ${err instanceof Error ? err.message : String(err)}`,
    );
  }

  const manifestErrors = validateManifest(manifest, dirName);
  if (manifestErrors.length > 0) {
    throw new Error(
      `Invalid manifest.json in ${pluginDir}:\n  - ${manifestErrors.join("\n  - ")}`,
    );
  }

  typecheckPlugin(entryPath);

  fs.mkdirSync(outDir, { recursive: true });

  await esbuild.build({
    entryPoints: [entryPath],
    outfile: outPath,
    bundle: true,
    format: "iife",
    globalName: "__fireflyPlugin",
    target: "es2022",
    platform: "neutral",
    charset: "utf8",
    legalComments: "none",
    footer: { js: PLUGIN_FOOTER },
    plugins: [fireflySdkVirtualPlugin],
  });

  const stat = fs.statSync(outPath);
  return {
    id: manifest.id,
    version: manifest.version,
    displayName: manifest.displayName,
    outPath,
    sizeBytes: stat.size,
  };
}

/**
 * Builds all plugins in `pluginsDir` (or a single plugin when `pluginId` is provided).
 *
 * @param {{ pluginsDir?: string; pluginId?: string | null; logger?: Pick<Console, "log" | "error"> }} [options]
 */
export async function buildPlugins(options = {}) {
  const pluginsDir = path.resolve(options.pluginsDir || DEFAULT_PLUGINS_DIR);
  const pluginId = options.pluginId || null;
  const logger = options.logger || console;

  if (!fs.existsSync(pluginsDir)) {
    if (pluginId) {
      throw new Error(
        `Plugins directory "${pluginsDir}" does not exist (requested --plugin ${pluginId})`,
      );
    }
    logger.log(
      `[build-plugins] Plugins directory "${pluginsDir}" does not exist yet — nothing to build.`,
    );
    return [];
  }

  let targetDirs = [];
  if (pluginId) {
    const dir = path.join(pluginsDir, pluginId);
    if (!fs.existsSync(dir) || !fs.statSync(dir).isDirectory()) {
      throw new Error(`Plugin "${pluginId}" not found in "${pluginsDir}"`);
    }
    targetDirs = [dir];
  } else {
    const entries = fs.readdirSync(pluginsDir, { withFileTypes: true });
    for (const entry of entries) {
      if (!entry.isDirectory() || entry.name.startsWith(".") || entry.name === "node_modules") {
        continue;
      }
      const dir = path.join(pluginsDir, entry.name);
      const hasManifest = fs.existsSync(path.join(dir, "manifest.json"));
      const hasEntry = fs.existsSync(path.join(dir, "src", "index.ts"));
      if (hasManifest || hasEntry) {
        targetDirs.push(dir);
      }
    }
    targetDirs.sort((a, b) => path.basename(a).localeCompare(path.basename(b)));
  }

  if (targetDirs.length === 0) {
    logger.log(
      `[build-plugins] No plugins found in "${pluginsDir}" — nothing to build.`,
    );
    return [];
  }

  const results = [];
  for (const dir of targetDirs) {
    const res = await buildPlugin(dir);
    results.push(res);
    logger.log(
      `[build-plugins] Built ${res.id}@${res.version} (${res.displayName}) -> ${path.relative(pluginsDir, res.outPath)} (${formatBytes(res.sizeBytes)})`,
    );
  }

  return results;
}

function parseArgs(argv) {
  let pluginId = null;
  let pluginsDir = DEFAULT_PLUGINS_DIR;
  let help = false;

  for (let i = 0; i < argv.length; i++) {
    const arg = argv[i];
    if (arg === "--help" || arg === "-h") {
      help = true;
    } else if (arg === "--plugin") {
      const next = argv[++i];
      if (!next) {
        throw new Error("--plugin requires a plugin ID argument");
      }
      pluginId = next;
    } else if (arg.startsWith("--plugin=")) {
      pluginId = arg.slice("--plugin=".length);
      if (!pluginId) {
        throw new Error("--plugin requires a non-empty plugin ID");
      }
    } else if (arg === "--plugins-dir") {
      const next = argv[++i];
      if (!next) {
        throw new Error("--plugins-dir requires a directory path");
      }
      pluginsDir = next;
    } else if (arg.startsWith("--plugins-dir=")) {
      pluginsDir = arg.slice("--plugins-dir=".length);
      if (!pluginsDir) {
        throw new Error("--plugins-dir requires a non-empty directory path");
      }
    } else {
      throw new Error(`Unknown argument: ${arg}`);
    }
  }

  return { pluginId, pluginsDir, help };
}

function isMainModule() {
  if (!process.argv[1]) {
    return false;
  }
  const argPath = path.resolve(process.argv[1]);
  if (process.platform === "win32") {
    return argPath.toLowerCase() === __filename.toLowerCase();
  }
  return argPath === __filename;
}

if (isMainModule()) {
  try {
    const { pluginId, pluginsDir, help } = parseArgs(process.argv.slice(2));
    if (help) {
      console.log(
        "Usage: node build-plugins.mjs [--plugin <id>] [--plugins-dir <dir>]",
      );
      process.exit(0);
    }
    await buildPlugins({ pluginId, pluginsDir });
  } catch (err) {
    console.error(
      `[build-plugins] ERROR: ${err instanceof Error ? err.message : String(err)}`,
    );
    process.exit(1);
  }
}
