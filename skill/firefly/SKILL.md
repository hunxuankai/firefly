---
name: firefly
description: Use when diagnosing upstream AI API relay errors (HTTP 429 rate limits, 5xx spikes, SSE stalls, Codex protocol issues, WebSearch failures) routed through Firefly (萤火), inspecting live retries or SQLite request traces, managing sites/plugins, or authoring, validating, hot-reloading, and testing Firefly QuickJS plugins via the `firefly` CLI.
---

# Firefly (萤火) Agent Harness Skill

Firefly is a local multi-site AI API proxy (`http://127.0.0.1:17890` by default) with an embedded QuickJS plugin runtime, bounded auto-retry + SSE keep-alive heartbeat, SQLite request tracing, and a local Control API (`127.0.0.1:17891`).

## Golden Rules

1. **Always pass `--json`** when invoking `firefly` programmatically so stdout emits machine-parseable JSON and errors emit `{"error": {"message": "..."}}` to stderr with a non-zero exit code.
2. **Never read, print, or exfiltrate raw API keys or GitHub tokens.** Do not inspect `~/.firefly/config.json` directly for credentials; Firefly's CLI and Control API automatically redact all secrets (`api_key_masked`, `has_api_key`).
3. **Never route Control API requests through a system HTTP proxy.** `firefly` connects directly to `127.0.0.1` (`no_proxy`), using `~/.firefly/runtime.json` (or `--data-dir` / `FIREFLY_DATA_DIR`).

---

## 1. Quick Troubleshooting Workflow

When an AI coding session (Claude Code, Codex, Gemini CLI) hits 429s, 5xx errors, stuck streams, or broken tool calls:

```bash
# 1. Verify daemon health, active site, RSS memory, and QuickJS pool metrics
firefly status --json

# 2. Inspect in-flight & currently retrying requests (countdown, reason, rateLimitKind)
firefly live --json
# Or stream live SSE events as NDJSON until Ctrl-C:
firefly live --watch --json

# 3. Query recent failing or retried requests from SQLite logs
firefly logs --status 429 --limit 20 --json
firefly logs --retried-only --limit 20 --json
firefly logs --site <site-id> --protocol anthropic --limit 20 --json

# 4. Inspect full request trace: every upstream attempt, socket reuse, last SSE event,
#    retry/stop reason, and every plugin hook execution + duration/error
firefly trace <request-id> --json

# 5. Check configured sites and probe upstream reachability
firefly site list --json
firefly site probe <site-id> --json
```

### Managing Sites & Plugins

```bash
# Add and activate a site
firefly site add \
  --id anyrouter \
  --name "AnyRouter" \
  --base-url https://anyrouter.top \
  --protocols anthropic,openai \
  --auth-mode passthrough \
  --plugins auto-retry,anyrouter-websearch \
  --json
firefly site activate anyrouter --json

# Inspect and toggle plugins
firefly plugin list --json
firefly plugin show auto-retry --json
firefly plugin enable auto-retry --json
firefly plugin disable anyrouter-websearch --json
firefly plugin config auto-retry --set '{"baseDelayMs": 2000, "maxRetries": 5}' --json
firefly plugin reload --json
```

---

## 2. End-to-End Plugin Authoring Closed Loop

Follow this exact loop to build, validate, deploy, and verify a Firefly QuickJS plugin without restarting the proxy or disrupting live sessions.

### Step 1: Discover SDK Contracts & Reference Implementations

These commands work even if the Firefly daemon is stopped (offline embedded fallback):

```bash
# Architecture, lifecycle hooks, permissions, and bundle requirements
firefly sdk overview --json

# Full @firefly/plugin-sdk TypeScript definitions (raw .d.ts)
firefly sdk types

# Official manifest.json JSON Schema
firefly sdk schema --json

# List & inspect built-in reference plugins (auto-retry, codex-compat, anyrouter-websearch)
firefly sdk examples --json
firefly sdk examples anyrouter-websearch --json
```

### Step 2: Scaffold a TypeScript Plugin Project

```bash
firefly plugin scaffold ./my-plugin \
  --id my-plugin \
  --protocol anthropic \
  --display-name "示例兼容插件" \
  --description "用于在请求前后进行协议适配的 Firefly 插件" \
  --json
```

### Step 3: Implement & Bundle for QuickJS

Key QuickJS sandbox constraints:
- **No Node.js or DOM globals** (`process`, `Buffer`, `fs`, `fetch`, `window`, `console` do not exist).
- Use `ctx` (`HostContext`) for all host capabilities: `ctx.log`, `ctx.http.fetch` (requires `upstream_fetch`), `useSiteAuth: true` (requires `site_auth_delegate`), `ctx.storage` (requires `storage`), `ctx.fs.readText` (requires `fs_read_whitelist`), and `ctx.protocols`.
- `manifest.json` must have `manifestVersion: 1`, valid kebab-case `id`, SemVer `version`, non-empty `name`, Chinese `displayName` & `description`, `protocols`, and declared `hooks`/`permissions`.
- Bundle with `esbuild` (`--bundle --format=iife --global-name=__fireflyPlugin --target=es2022 --platform=neutral`) or `pnpm build:plugins` inside the Firefly repo.

### Step 4: Validate in QuickJS Sandbox (Online or Offline)

```bash
firefly plugin validate ./my-plugin --json
```

Confirm `"valid": true` and check `"warnings"` before installing.

### Step 5: Install, Hot-Reload, Pack, Update, Rollback

```bash
# Install from a packaged .zip or a GitHub repo spec (owner/repo, owner/repo@tag, owner/repo/subdir)
firefly plugin install ./my-plugin.zip --overwrite --json
firefly plugin install owner/repo@v1.0.0 --json

# Hot-reload a single plugin or the full system
firefly plugin reload my-plugin --json

# Export a deterministic .zip with SHA-256 checksums
firefly plugin pack my-plugin --out ./my-plugin.zip --json

# Check GitHub updates, apply updates, or roll back
firefly plugin check-updates --force --json
firefly plugin update my-plugin --json
firefly plugin rollback my-plugin --json
```

### Step 6: Dry-Run Test & Replay Safely

Test plugin behavior against a synthetic request or a historical logged request **without touching live upstream traffic** (omit `--execute-upstream` for dry-run `onRequest` simulation, or pass `--execute-upstream` to run the full proxy pipeline):

```bash
# Dry-run test pipeline from a JSON file (or '-' for stdin)
firefly debug test --site anyrouter --request ./req.json --json

# Live end-to-end test through the real proxy pipeline
firefly debug test --site anyrouter --request ./req.json --execute-upstream --json

# Replay a previously logged request (dry-run by default)
firefly debug replay <request-id> --json
firefly debug replay <request-id> --site anyrouter --execute-upstream --json
```

Request file schema for `debug test`:

```json
{
  "method": "POST",
  "path": "/v1/messages",
  "query": "beta=true",
  "headers": {
    "content-type": "application/json",
    "anthropic-version": "2023-06-01"
  },
  "body": {
    "model": "claude-sonnet-4-20250514",
    "max_tokens": 128,
    "messages": [{ "role": "user", "content": "ping" }]
  }
}
```
