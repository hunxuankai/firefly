import test from "node:test";
import assert from "node:assert/strict";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import vm from "node:vm";
import { execFileSync } from "node:child_process";
import { fileURLToPath } from "node:url";

import {
  SDK_DIR,
  buildPlugins,
  typecheckPlugin,
  validateManifest,
} from "../scripts/build-plugins.mjs";

const __filename = fileURLToPath(import.meta.url);
const __dirname = path.dirname(__filename);
const BUILD_SCRIPT_PATH = path.join(SDK_DIR, "scripts", "build-plugins.mjs");
const SCHEMA_PATH = path.join(SDK_DIR, "manifest.schema.json");
const DTS_PATH = path.join(SDK_DIR, "index.d.ts");

function makeTempDir(prefix) {
  return fs.mkdtempSync(path.join(os.tmpdir(), prefix));
}

function resolveTscJsPath() {
  const candidates = [
    path.join(SDK_DIR, "node_modules", "typescript", "bin", "tsc"),
    path.resolve(SDK_DIR, "..", "..", "node_modules", "typescript", "bin", "tsc"),
  ];
  for (const candidate of candidates) {
    if (fs.existsSync(candidate)) {
      return candidate;
    }
  }
  throw new Error(`Could not locate TypeScript compiler binary in: ${candidates.join(", ")}`);
}

test("manifest.schema.json is valid JSON Schema Draft 2020-12 matching Rust manifest contract", () => {
  const raw = fs.readFileSync(SCHEMA_PATH, "utf8");
  const schema = JSON.parse(raw);

  assert.equal(schema.$schema, "https://json-schema.org/draft/2020-12/schema");
  assert.equal(schema.type, "object");
  assert.equal(schema.additionalProperties, false);

  for (const reqField of [
    "manifestVersion",
    "id",
    "version",
    "name",
    "displayName",
    "description",
    "protocols",
  ]) {
    assert.ok(
      schema.required.includes(reqField),
      `manifest.schema.json must require "${reqField}"`,
    );
  }

  for (const prop of [
    "manifestVersion",
    "id",
    "version",
    "minHostVersion",
    "name",
    "displayName",
    "description",
    "author",
    "tags",
    "protocols",
    "match",
    "hooks",
    "permissions",
    "repository",
    "configSchema",
    "defaultConfig",
  ]) {
    assert.ok(
      Object.prototype.hasOwnProperty.call(schema.properties, prop),
      `manifest.schema.json must define property "${prop}"`,
    );
  }

  assert.equal(schema.properties.manifestVersion.const, 1);
  assert.equal(schema.properties.id.pattern, "^[a-z0-9][a-z0-9-]{0,63}$");
  assert.deepEqual(schema.properties.protocols.items.enum, [
    "openai",
    "anthropic",
    "gemini",
    "*",
  ]);
  assert.deepEqual(schema.properties.hooks.items.enum, [
    "onRequest",
    "classifyAttempt",
    "onResponseHeaders",
    "onSseEvent",
    "onResponseBody",
    "onEnrichDiagnostics",
  ]);
  assert.deepEqual(schema.properties.permissions.items.enum, [
    "upstream_fetch",
    "site_auth_delegate",
    "storage",
    "fs_read_whitelist",
  ]);
  assert.equal(schema.properties.repository.properties.type.const, "github");
  assert.deepEqual(schema.properties.repository.required, ["type", "repo"]);
});

test("validateManifest accepts valid Chinese manifest and rejects invalid fields", () => {
  const validManifest = {
    manifestVersion: 1,
    id: "sample-bridge",
    version: "1.2.3-beta.1",
    minHostVersion: "0.1.0",
    name: "Sample Bridge",
    displayName: "示例桥接插件",
    description: "用于验证 SDK Manifest 校验逻辑的中文描述",
    author: "Firefly",
    tags: ["test", "sdk"],
    protocols: ["anthropic", "openai"],
    match: {
      methods: ["POST"],
      pathPrefixes: ["/v1/messages", "/v1/responses"],
    },
    hooks: [
      "onRequest",
      "classifyAttempt",
      "onResponseHeaders",
      "onSseEvent",
      "onResponseBody",
      "onEnrichDiagnostics",
    ],
    permissions: [
      "upstream_fetch",
      "site_auth_delegate",
      "storage",
      "fs_read_whitelist",
    ],
    repository: {
      type: "github",
      repo: "firefly-proxy/sample-bridge",
      subdir: "plugins/sample-bridge",
    },
    configSchema: { type: "object", properties: {} },
    defaultConfig: { enabled: true },
  };

  assert.deepEqual(validateManifest(validManifest, "sample-bridge"), []);

  // Mismatched directory name
  assert.ok(validateManifest(validManifest, "other-dir").length > 0);
  // Wrong manifestVersion
  assert.ok(validateManifest({ ...validManifest, manifestVersion: 2 }).length > 0);
  // Invalid slug
  assert.ok(validateManifest({ ...validManifest, id: "Bad_Slug!" }).length > 0);
  // Invalid SemVer
  assert.ok(validateManifest({ ...validManifest, version: "v1.0" }).length > 0);
  // Blank Chinese displayName & description
  assert.ok(validateManifest({ ...validManifest, displayName: "   " }).length > 0);
  assert.ok(validateManifest({ ...validManifest, description: "" }).length > 0);
  // Invalid protocol / hook / permission
  assert.ok(validateManifest({ ...validManifest, protocols: ["grpc"] }).length > 0);
  assert.ok(validateManifest({ ...validManifest, hooks: ["onInvalid"] }).length > 0);
  assert.ok(validateManifest({ ...validManifest, permissions: ["root_shell"] }).length > 0);
  // Invalid repository provider
  assert.ok(
    validateManifest({
      ...validManifest,
      repository: { type: "gitlab", repo: "org/repo" },
    }).length > 0,
  );
});

test("tsc --noEmit compiles a full-featured TypeScript plugin against @firefly/plugin-sdk with zero errors", () => {
  const tmpDir = makeTempDir("firefly-sdk-tsc-");
  try {
    const samplePluginTs = `
import type {
  AttemptDecisionResult,
  AttemptFailureInput,
  DiagnosticsEnrichmentResult,
  DiagnosticsInput,
  HostContext,
  PluginManifest,
  RequestHookInput,
  RequestHookResult,
  ResponseBodyInput,
  ResponseBodyResult,
  ResponseHeadersInput,
  ResponseHeadersResult,
  SseEventInput,
  SseEventResult,
} from "@firefly/plugin-sdk";

interface SampleConfig {
  maxRetries: number;
  summaryPrefix: string;
  sessionFile: string;
}

const manifestCheck: PluginManifest = {
  manifestVersion: 1,
  id: "tsc-sample",
  version: "0.1.0",
  name: "TSC Sample",
  displayName: "类型检查示例",
  description: "验证所有 6 个生命周期钩子与 HostContext 类型定义",
  protocols: ["anthropic", "openai", "gemini"],
  hooks: [
    "onRequest",
    "classifyAttempt",
    "onResponseHeaders",
    "onSseEvent",
    "onResponseBody",
    "onEnrichDiagnostics",
  ],
  permissions: [
    "upstream_fetch",
    "site_auth_delegate",
    "storage",
    "fs_read_whitelist",
  ],
};

void manifestCheck;

export default definePlugin<SampleConfig>({
  async onRequest(
    req: RequestHookInput,
    ctx: HostContext<SampleConfig>,
  ): Promise<RequestHookResult | void> {
    if (ctx.apiVersion !== "1.0" || !ctx.hasCapability("http.fetch")) {
      return { action: "pass" };
    }
    ctx.log.info("incoming request", {
      siteId: ctx.site.id,
      reqId: ctx.request.requestId,
      protocol: ctx.request.protocol,
      hasProxy: ctx.site.hasProxy,
    });
    ctx.metrics.inc("sample.requests", 1);
    await ctx.utils.sleep(1);

    const prev = ctx.storage.get("hits");
    ctx.storage.set("hits", Number(prev ?? "0") + 1);

    if (req.path === "/responses") {
      return {
        action: "rewrite",
        path: "/v1/responses",
        headers: { "x-firefly-rewritten": "1" },
      };
    }

    if (req.path === "/v1/messages" && req.bodyJson && !req.bodyIsCompressed) {
      const resp = await ctx.http.fetch({
        path: "/v1beta/models/gemini-2.5-flash:generateContent",
        method: "POST",
        useSiteBaseUrl: true,
        useSiteAuth: true,
        useSiteProxy: true,
        followRedirects: false,
        timeoutMs: 15000,
        body: { contents: [] },
      });
      if (resp.ok) {
        const parsed = JSON.parse(resp.bodyText);
        const chunks = ctx.protocols.gemini.extractGroundingChunks(parsed);
        const text = ctx.protocols.gemini.extractText(parsed);
        const events = ctx.protocols.anthropic.sse.buildWebSearchEvents({
          query: "test",
          results: chunks,
          summaryText: ctx.config.summaryPrefix + text,
        });
        return {
          action: "respond",
          status: 200,
          headers: { "content-type": "text/event-stream; charset=utf-8" },
          sseEvents: events,
        };
      }
    }
  },

  classifyAttempt(
    attempt: AttemptFailureInput,
    ctx: HostContext<SampleConfig>,
  ): AttemptDecisionResult {
    if (attempt.outputCommitted) {
      return { action: "fail", stopReason: "output_committed" };
    }
    const retryAfter = ctx.protocols.parseRetryAfter(attempt.headers);
    const kind = ctx.protocols.classifyRateLimitKind(attempt.bodyJson ?? attempt.bodyText);
    if (attempt.status === 429 && ctx.request.totalRetries < ctx.config.maxRetries) {
      ctx.state.report({
        phase: "retrying",
        attempt: ctx.request.attempt,
        retries: ctx.request.totalRetries + 1,
        retryInMs: retryAfter ?? 1000,
        rateLimitKind: kind,
        reason: "rate_limit",
        message: "waiting before retry",
      });
      return {
        action: "retry",
        bucket: "rate_limit",
        delayMs: retryAfter ?? 1000,
        maxBucketRetries: ctx.config.maxRetries,
        reason: "rate_limit",
        rateLimitKind: kind,
      };
    }
    return { action: "pass" };
  },

  onResponseHeaders(
    res: ResponseHeadersInput,
    _ctx: HostContext<SampleConfig>,
  ): ResponseHeadersResult {
    if (res.status === 200 && (res.headers["content-type"] ?? "").includes("text/html")) {
      return {
        action: "protocol_error",
        status: 502,
        code: "upstream_protocol_error",
        message: "Received HTML instead of API payload",
      };
    }
    return {
      action: "modify_headers",
      headers: { "x-firefly-sdk": "checked" },
    };
  },

  onSseEvent(
    event: SseEventInput,
    ctx: HostContext<SampleConfig>,
  ): SseEventResult {
    if (event.event === "error") {
      const failed = ctx.protocols.openai.responses.failedSseEvent(event.json);
      return { action: "replace", events: [failed] };
    }
    if (event.event === "keepalive") {
      return { action: "drop" };
    }
    return { action: "pass" };
  },

  onResponseBody(
    res: ResponseBodyInput,
    ctx: HostContext<SampleConfig>,
  ): ResponseBodyResult {
    if (res.heartbeatOpened && res.bodyJson && typeof res.bodyJson === "object") {
      const terminal = ctx.protocols.openai.responses.terminalResponseEvent(
        res.bodyJson as Record<string, unknown>,
      );
      if (terminal) {
        return { action: "sse_events", events: [terminal] };
      }
    }
    const normalized = ctx.protocols.openai.responses.normalizeErrorBody(res.bodyText);
    if (normalized !== res.bodyText) {
      return { action: "replace", bodyText: normalized };
    }
    return { action: "pass" };
  },

  async onEnrichDiagnostics(
    diag: DiagnosticsInput,
    ctx: HostContext<SampleConfig>,
  ): Promise<DiagnosticsEnrichmentResult> {
    const raw = await ctx.fs.readText(ctx.config.sessionFile, {
      tailBytes: 4096,
      maxBytes: 2048,
    });
    const title = ctx.utils.sanitizeText(raw, 80);
    return {
      sessionId: diag.requestHeaders["thread-id"] ?? ctx.utils.uuid(),
      sessionTitle: title,
      extra: {
        timestampMs: ctx.utils.nowMs(),
        attempts: diag.attempts,
        upstreamRequestId: diag.responseHeaders?.["x-request-id"] ?? null,
      },
    };
  },
});
`;

    const pluginFile = path.join(tmpDir, "sample-plugin.ts");
    const tsconfigFile = path.join(tmpDir, "tsconfig.json");
    fs.writeFileSync(pluginFile, samplePluginTs, "utf8");
    fs.writeFileSync(
      tsconfigFile,
      JSON.stringify(
        {
          compilerOptions: {
            target: "ES2022",
            module: "ESNext",
            moduleResolution: "Bundler",
            lib: ["ES2022"],
            strict: true,
            noEmit: true,
            skipLibCheck: true,
            isolatedModules: true,
            types: [],
            paths: {
              "@firefly/plugin-sdk": [DTS_PATH],
            },
          },
          files: [DTS_PATH, pluginFile],
        },
        null,
        2,
      ),
      "utf8",
    );

    const tscPath = resolveTscJsPath();
    execFileSync(process.execPath, [tscPath, "--noEmit", "-p", tsconfigFile], {
      stdio: "pipe",
      encoding: "utf8",
    });

    // Also verify build-plugins.mjs internal typecheckPlugin passes on the same file.
    typecheckPlugin(pluginFile);
  } finally {
    fs.rmSync(tmpDir, { recursive: true, force: true });
  }
});

test("build-plugins.mjs builds a fixture plugin into a QuickJS-compatible IIFE bundle attaching globalThis.__fireflyPlugin", async () => {
  const tmpRoot = makeTempDir("firefly-sdk-build-");
  try {
    const pluginsDir = path.join(tmpRoot, "plugins");
    const fixtureDir = path.join(pluginsDir, "fixture-echo");
    fs.mkdirSync(path.join(fixtureDir, "src"), { recursive: true });

    const manifest = {
      manifestVersion: 1,
      id: "fixture-echo",
      version: "0.1.0",
      minHostVersion: "0.1.0",
      name: "Fixture Echo",
      displayName: "测试回显插件",
      description: "用于验证 esbuild 打包产物与 QuickJS 加载器兼容性的测试插件",
      protocols: ["*"],
      hooks: [
        "onRequest",
        "classifyAttempt",
        "onResponseHeaders",
        "onSseEvent",
        "onResponseBody",
        "onEnrichDiagnostics",
      ],
      permissions: ["storage"],
      configSchema: { type: "object", properties: {} },
      defaultConfig: { tag: "ok" },
    };
    fs.writeFileSync(
      path.join(fixtureDir, "manifest.json"),
      JSON.stringify(manifest, null, 2),
      "utf8",
    );

    const helperTs = `
export function formatTag(prefix: string, suffix: string): string {
  return \`\${prefix}:\${suffix}\`;
}
`;
    const indexTs = `
import { definePlugin, type HostContext, type RequestHookInput } from "@firefly/plugin-sdk";
import { formatTag } from "./helper";

interface FixtureConfig {
  tag: string;
}

export default definePlugin<FixtureConfig>({
  onRequest(req: RequestHookInput, ctx: HostContext<FixtureConfig>) {
    return {
      action: "respond",
      status: 200,
      bodyJson: {
        path: req.path,
        tag: formatTag("firefly", ctx.config.tag),
      },
    };
  },
  classifyAttempt() {
    return { action: "pass" };
  },
  onResponseHeaders() {
    return { action: "pass" };
  },
  onSseEvent() {
    return { action: "pass" };
  },
  onResponseBody() {
    return { action: "pass" };
  },
  onEnrichDiagnostics() {
    return { sessionTitle: "fixture-session" };
  },
});
`;
    fs.writeFileSync(path.join(fixtureDir, "src", "helper.ts"), helperTs, "utf8");
    fs.writeFileSync(path.join(fixtureDir, "src", "index.ts"), indexTs, "utf8");

    // Run via CLI with --plugins-dir and --plugin to test CLI argument parsing & execution end-to-end.
    const cliStdout = execFileSync(
      process.execPath,
      [BUILD_SCRIPT_PATH, "--plugins-dir", pluginsDir, "--plugin", "fixture-echo"],
      { encoding: "utf8" },
    );
    assert.match(cliStdout, /Built fixture-echo@0\.1\.0/);

    const bundlePath = path.join(fixtureDir, "dist", "index.js");
    assert.ok(fs.existsSync(bundlePath), "dist/index.js should be created");
    const bundleCode = fs.readFileSync(bundlePath, "utf8");

    // Execute bundle using the EXACT loader mechanics from crates/firefly-plugins/src/protocols_js.rs!
    const sandbox = {
      definePlugin: (plugin) => plugin,
    };
    sandbox.globalThis = sandbox;
    const context = vm.createContext(sandbox);

    const loaderScript = new vm.Script(`
      (function (source) {
        "use strict";
        delete globalThis.__fireflyPlugin;
        var initialExports = {};
        var module = { exports: initialExports };
        var exports = initialExports;
        var transformed = String(source).replace(/^\\s*export\\s+default\\s+/m, "module.exports = ");
        var fn = new Function("module", "exports", "definePlugin", transformed);
        fn(module, exports, definePlugin);
        return globalThis.__fireflyPlugin;
      })
    `);
    const loadFn = loaderScript.runInContext(context);
    const loadedPlugin = loadFn(bundleCode);

    assert.ok(loadedPlugin && typeof loadedPlugin === "object", "globalThis.__fireflyPlugin must be an object");
    for (const hookName of manifest.hooks) {
      assert.equal(
        typeof loadedPlugin[hookName],
        "function",
        `expected hook "${hookName}" to be a function on loaded plugin`,
      );
    }

    const reqResult = JSON.parse(
      JSON.stringify(
        loadedPlugin.onRequest(
          {
            method: "POST",
            path: "/v1/messages",
            query: null,
            headers: {},
            bodyText: "{}",
            bodyJson: {},
            bodyIsCompressed: false,
          },
          { config: { tag: "sdk-ready" } },
        ),
      ),
    );
    assert.deepEqual(reqResult, {
      action: "respond",
      status: 200,
      bodyJson: {
        path: "/v1/messages",
        tag: "firefly:sdk-ready",
      },
    });
    assert.deepEqual(
      JSON.parse(JSON.stringify(loadedPlugin.onEnrichDiagnostics())),
      {
        sessionTitle: "fixture-session",
      },
    );

    // Also verify a plugin using global definePlugin (type-only SDK import) builds & loads identically.
    const globalPluginDir = path.join(pluginsDir, "fixture-global");
    fs.mkdirSync(path.join(globalPluginDir, "src"), { recursive: true });
    fs.writeFileSync(
      path.join(globalPluginDir, "manifest.json"),
      JSON.stringify(
        {
          ...manifest,
          id: "fixture-global",
          name: "Fixture Global",
          displayName: "全局函数测试插件",
          hooks: ["onRequest"],
        },
        null,
        2,
      ),
      "utf8",
    );
    fs.writeFileSync(
      path.join(globalPluginDir, "src", "index.ts"),
      `import type { HostContext, RequestHookInput } from "@firefly/plugin-sdk";

export default definePlugin({
  onRequest(req: RequestHookInput, _ctx: HostContext) {
    return { action: "rewrite", path: req.path + "/v2" };
  },
});
`,
      "utf8",
    );

    await buildPlugins({
      pluginsDir,
      pluginId: "fixture-global",
      logger: { log() {}, error() {} },
    });
    const globalBundle = fs.readFileSync(
      path.join(globalPluginDir, "dist", "index.js"),
      "utf8",
    );
    const loadedGlobal = loadFn(globalBundle);
    assert.equal(typeof loadedGlobal.onRequest, "function");
    assert.deepEqual(
      JSON.parse(
        JSON.stringify(
          loadedGlobal.onRequest(
            {
              method: "POST",
              path: "/responses",
              query: null,
              headers: {},
              bodyText: "",
              bodyJson: null,
              bodyIsCompressed: false,
            },
            { config: {} },
          ),
        ),
      ),
      { action: "rewrite", path: "/responses/v2" },
    );
  } finally {
    fs.rmSync(tmpRoot, { recursive: true, force: true });
  }
});

test("build-plugins.mjs handles empty and non-existent plugins directories gracefully", async () => {
  const tmpRoot = makeTempDir("firefly-sdk-empty-");
  try {
    const emptyDir = path.join(tmpRoot, "empty-plugins");
    fs.mkdirSync(emptyDir, { recursive: true });
    const missingDir = path.join(tmpRoot, "does-not-exist");

    const logs = [];
    const logger = {
      log: (msg) => logs.push(msg),
      error: (msg) => logs.push(msg),
    };

    const resEmpty = await buildPlugins({ pluginsDir: emptyDir, logger });
    assert.deepEqual(resEmpty, []);

    const resMissing = await buildPlugins({ pluginsDir: missingDir, logger });
    assert.deepEqual(resMissing, []);
    assert.equal(logs.length, 2);

    // Also verify CLI exits 0 on empty directory
    const stdout = execFileSync(
      process.execPath,
      [BUILD_SCRIPT_PATH, "--plugins-dir", emptyDir],
      { encoding: "utf8" },
    );
    assert.match(stdout, /nothing to build/i);
  } finally {
    fs.rmSync(tmpRoot, { recursive: true, force: true });
  }
});
