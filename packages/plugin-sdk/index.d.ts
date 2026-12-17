/**
 * @firefly/plugin-sdk — Firefly QuickJS Plugin SDK Type Definitions (Host API v1.0)
 *
 * Firefly plugins run inside a bounded, sandboxed QuickJS ES2022 runtime embedded in Rust.
 * There are NO Node.js or browser DOM globals (`process`, `Buffer`, `fs`, `fetch`, `window`,
 * `console`). All host interactions MUST go through the `ctx` (`HostContext`) parameter passed
 * to each lifecycle hook, and require matching permissions declared in `manifest.json`.
 *
 * ## Quickstart
 *
 * ```ts
 * import type { HostContext, RequestHookInput, RequestHookResult } from "@firefly/plugin-sdk";
 *
 * interface MyPluginConfig {
 *   enabled: boolean;
 * }
 *
 * export default definePlugin<MyPluginConfig>({
 *   async onRequest(
 *     req: RequestHookInput,
 *     ctx: HostContext<MyPluginConfig>,
 *   ): Promise<RequestHookResult | void> {
 *     if (!ctx.config.enabled) return { action: "pass" };
 *     ctx.log.info("Inspecting request", { path: req.path });
 *     return { action: "pass" };
 *   },
 * });
 * ```
 *
 * Plugins are bundled with `pnpm build:plugins` (`esbuild`, format `"iife"`,
 * `globalName: "__fireflyPlugin"`, target `"es2022"`, platform `"neutral"`) into `dist/index.js`.
 */

/** Value or Promise resolving to that value. */
export type MaybePromise<T> = T | Promise<T>;

// ============================================================================
// Manifest & Static Capability Types
// ============================================================================

/**
 * Protocol identifiers accepted in `manifest.json#protocols`.
 * `"*"` matches all traffic regardless of detected protocol.
 */
export type PluginProtocol = "openai" | "anthropic" | "gemini" | "*";

/**
 * Concrete protocol detected by Firefly's router from the upstream request path
 * and exposed on `ctx.request.protocol`.
 */
export type DetectedProtocol = "openai" | "anthropic" | "gemini" | "unknown";

/**
 * Lifecycle hooks supported by Firefly's plugin dispatcher (`manifest.json#hooks`).
 * Only hooks declared in `manifest.hooks` are invoked by the Rust host.
 */
export type PluginHookName =
  | "onRequest"
  | "classifyAttempt"
  | "onResponseHeaders"
  | "onSseEvent"
  | "onResponseBody"
  | "onEnrichDiagnostics";

/**
 * Host capability permissions accepted in `manifest.json#permissions`.
 *
 * - `"upstream_fetch"`: Allows calling `ctx.http.fetch(...)` and extends `onRequest` timeout to 120s.
 * - `"site_auth_delegate"`: Allows setting `useSiteAuth: true` in `ctx.http.fetch(...)` so the Rust
 *   host injects the active site's API key on same-origin requests without exposing it to JS.
 * - `"storage"`: Allows synchronous SQLite-backed KV access via `ctx.storage.{get,set,delete}`.
 * - `"fs_read_whitelist"`: Allows read-only text file reads inside host-whitelisted directories
 *   (default `[~/.codex]`) via `ctx.fs.readText(...)`.
 */
export type PluginPermission =
  | "upstream_fetch"
  | "site_auth_delegate"
  | "storage"
  | "fs_read_whitelist";

/**
 * Capability identifiers accepted by `ctx.hasCapability(name)`.
 */
export type HostCapability =
  | "http.fetch"
  | "protocols.anthropic"
  | "protocols.openai"
  | "protocols.gemini"
  | "state.report"
  | "storage"
  | "fs.readText"
  | "log"
  | "metrics"
  | "utils";

/**
 * Canonical rate-limit categories returned by `ctx.protocols.classifyRateLimitKind(...)`
 * and reported in retry decisions / live state patches.
 */
export type RateLimitKind =
  | "quota"
  | "concurrency"
  | "tokens"
  | "requests"
  | "unknown";

/**
 * Pure in-memory static pre-filter evaluated in Rust BEFORE acquiring a QuickJS worker.
 * Non-matching requests never enter QuickJS.
 */
export interface PluginMatchRule {
  /** Case-insensitive HTTP methods to match (e.g. `["POST"]`). Empty means all methods. */
  methods?: string[];
  /** Path prefixes matched against the request path without query/fragment (e.g. `["/v1/messages"]`). Empty means all paths. */
  pathPrefixes?: string[];
}

/**
 * Optional upstream GitHub repository metadata used for distribution and update checks.
 */
export interface PluginRepository {
  /** Distribution repository provider. Currently only `"github"` is supported. */
  type: "github";
  /** GitHub repository slug in `"owner/repo"` format. */
  repo: string;
  /** Optional subdirectory inside the repository containing the plugin root. */
  subdir?: string;
}

/**
 * Declarative metadata and capability manifest loaded from `manifest.json`.
 */
export interface PluginManifest {
  /** Optional JSON Schema URI reference for editor validation. */
  $schema?: string;
  /** Manifest schema version. Must be `1`. */
  manifestVersion: 1;
  /** Unique plugin slug matching `^[a-z0-9][a-z0-9-]{0,63}$`. */
  id: string;
  /** SemVer 2.0.0 version string (e.g. `"1.0.0"`). */
  version: string;
  /** Optional minimum compatible Firefly host SemVer version (e.g. `"0.1.0"`). */
  minHostVersion?: string;
  /** Canonical non-empty plugin name (typically English). */
  name: string;
  /** Required Chinese display name shown in the Firefly UI and CLI. */
  displayName: string;
  /** Required Chinese description explaining the plugin's purpose in the Firefly UI and CLI. */
  description: string;
  /** Optional author name or organization. */
  author?: string;
  /** Optional search/classification tags. */
  tags?: string[];
  /** Non-empty list of AI API protocols this plugin applies to (`"*"` matches all). */
  protocols: PluginProtocol[];
  /** Optional static HTTP method and path-prefix filter evaluated before entering QuickJS. */
  match?: PluginMatchRule;
  /** Lifecycle hooks implemented by the plugin. Undeclared hooks will not be dispatched. */
  hooks?: PluginHookName[];
  /** Host capability permissions requested by the plugin. */
  permissions?: PluginPermission[];
  /** Optional GitHub repository metadata for plugin updates. */
  repository?: PluginRepository;
  /** JSON Schema object describing the plugin's runtime configuration. Defaults to `{}`. */
  configSchema?: Record<string, unknown>;
  /** Default configuration object deep-merged under global and per-site overrides. Defaults to `{}`. */
  defaultConfig?: Record<string, unknown>;
}

// ============================================================================
// Host Context & Capability Bridge Types
// ============================================================================

/**
 * Sanitized public metadata for the active upstream site.
 *
 * Security guarantee: Raw API keys (`apiKey` / `api_key`) are NEVER exposed to JavaScript.
 * Use `ctx.http.fetch({ useSiteBaseUrl: true, useSiteAuth: true, ... })` with the
 * `"site_auth_delegate"` permission to make authenticated same-origin requests.
 */
export interface SitePublicInfo {
  /** Configured site identifier. */
  readonly id: string;
  /** Human-readable site name. */
  readonly name: string;
  /** Upstream base URL (e.g. `"https://api.example.com"`). */
  readonly baseUrl: string;
  /** Protocols configured on this site. */
  readonly protocols: readonly string[];
  /** `true` if the site has a dedicated outbound proxy configured. */
  readonly hasProxy: boolean;
}

/**
 * Request-scoped metadata passed on `ctx.request` for every hook invocation.
 */
export interface RequestMeta {
  /** Unique Firefly proxy request ID. */
  readonly requestId: string;
  /** Protocol detected from the current upstream path. */
  readonly protocol: DetectedProtocol;
  /** HTTP request method (e.g. `"POST"`). */
  readonly method: string;
  /** Current upstream request path (without query string). */
  readonly path: string;
  /** Raw query string (without leading `?`), or `null` if absent. */
  readonly query: string | null;
  /** 1-based current upstream attempt number. */
  readonly attempt: number;
  /** Map of retry bucket name to retry count consumed so far in this request. */
  readonly bucketRetries: Readonly<Record<string, number>>;
  /** Total retries consumed across all buckets so far in this request. */
  readonly totalRetries: number;
  /** Elapsed milliseconds since Firefly received this request. */
  readonly elapsedMs: number;
}

/**
 * Options for `ctx.http.fetch(...)`. Requires `"upstream_fetch"` permission.
 */
export interface HttpFetchOptions {
  /**
   * Absolute `http://` or `https://` URL, or a relative path when `useSiteBaseUrl: true`.
   * Either `url` or `path` must be provided (unless `useSiteBaseUrl: true` targets the base URL itself).
   */
  url?: string;
  /**
   * Relative path resolved against `ctx.site.baseUrl`.
   * Takes precedence over `url` when `useSiteBaseUrl: true`.
   */
  path?: string;
  /** HTTP method (default `"GET"`). */
  method?: string;
  /** Additional request headers (lowercased internally by the host). */
  headers?: Record<string, string>;
  /**
   * Request body. Strings are sent verbatim; non-null JSON objects/arrays/primitives are
   * serialized via `JSON.stringify`.
   */
  body?: unknown;
  /** If `true`, resolve `path` (or `url`) against `ctx.site.baseUrl`. Default `false`. */
  useSiteBaseUrl?: boolean;
  /**
   * If `true`, the Rust host injects the site's API key header(s) appropriate for the target
   * protocol (`x-api-key` + `Authorization` for Anthropic, `x-goog-api-key` + `Authorization`
   * for Gemini, `Authorization: Bearer ...` for OpenAI/other).
   *
   * Requires `"site_auth_delegate"` permission. Strictly confined to `ctx.site.baseUrl`'s origin
   * and automatically disables redirect following (`followRedirects = false`). Default `false`.
   */
  useSiteAuth?: boolean;
  /** Route request through the site's proxy (or global default proxy). Default `true`. */
  useSiteProxy?: boolean;
  /** Follow HTTP 3xx redirects. Default `true` (forced `false` when `useSiteAuth: true`). */
  followRedirects?: boolean;
  /**
   * Total request + body read timeout in milliseconds.
   * Default `30000`, clamped by the host to `[100, 120000]`.
   */
  timeoutMs?: number;
}

/**
 * Response returned by `ctx.http.fetch(...)`.
 * Transport/timeout/cancellation/size-limit failures return `ok: false, status: 0, error: "..."`
 * rather than throwing (permission/validation errors throw a JS Error).
 */
export interface HttpFetchResponse {
  /** `true` when HTTP status is 2xx. */
  ok: boolean;
  /** HTTP status code, or `0` on transport/timeout/cancellation/size-limit error. */
  status: number;
  /** Lowercased response headers (repeated header names joined with `", "`). */
  headers: Record<string, string>;
  /** UTF-8 (lossy) response body text (capped at 16 MiB by the host). */
  bodyText: string;
  /** Present when the fetch failed before completing (network error, timeout, cancel, or >16 MiB). */
  error?: string;
}

/** Outbound HTTP client capability exposed at `ctx.http`. */
export interface PluginHttp {
  /**
   * Performs an outbound HTTP request executed by the Rust host.
   * Requires `"upstream_fetch"` permission (and `"site_auth_delegate"` if `useSiteAuth: true`).
   */
  fetch(opts: HttpFetchOptions): Promise<HttpFetchResponse>;
}

/**
 * Partial live telemetry update pushed to Firefly's real-time UI/SSE state bus
 * via `ctx.state.report(patch)`.
 */
export interface LiveStatePatch {
  /** Current request phase (e.g. `"proxying"`, `"retrying"`, `"waiting_upstream"`, `"streaming"`, `"plugin_running"`). */
  phase?: string;
  /** Current attempt number. */
  attempt?: number;
  /** Total retries executed so far. */
  retries?: number;
  /** Countdown in milliseconds until the next retry attempt. */
  retryInMs?: number;
  /** If `true`, clears any displayed retry countdown. */
  clearRetryIn?: boolean;
  /** Associated conversation/thread session ID. */
  sessionId?: string;
  /** Human-readable session title. */
  sessionTitle?: string;
  /** Short machine-readable reason code (e.g. `"rate_limit"`, `"web_search_gemini"`). */
  reason?: string;
  /** Rate limit category if applicable. */
  rateLimitKind?: RateLimitKind | (string & {});
  /** Human-readable status message shown in live request diagnostics. */
  message?: string;
}

/** Live state reporting capability exposed at `ctx.state`. */
export interface PluginLiveState {
  /** Updates the live telemetry entry for the current `ctx.request.requestId`. */
  report(patch: LiveStatePatch): void;
}

/**
 * Synchronous SQLite-backed key-value store scoped exclusively to this plugin's ID.
 * Requires `"storage"` permission in `manifest.json`.
 */
export interface PluginStorage {
  /** Reads a stored string value for `key`, or `undefined` / `null` if not set. */
  get(key: string): string | null | undefined;
  /** Persists a value for `key`. Non-string values are serialized with `JSON.stringify`. */
  set(key: string, value: unknown): void;
  /** Deletes `key` and returns `true` if a row existed and was removed. */
  delete(key: string): boolean;
}

/** Options for `ctx.fs.readText(path, opts)`. */
export interface FsReadTextOptions {
  /** Maximum UTF-8 byte length to return (truncated cleanly at a char boundary after `tailBytes`). */
  maxBytes?: number;
  /** Read only the trailing `tailBytes` bytes of the file (aligned to a UTF-8 char boundary). */
  tailBytes?: number;
}

/**
 * Whitelisted read-only filesystem capability exposed at `ctx.fs`.
 * Requires `"fs_read_whitelist"` permission in `manifest.json`.
 *
 * Security & limits enforced by the Rust host:
 * - Supports `~` home expansion; rejects UNC/verbatim paths and symlink/path-traversal escapes.
 * - Canonicalized target MUST reside inside the host's configured whitelist roots (default `[~/.codex]`).
 * - Hard caps: 8 MiB max file size and 250ms read timeout.
 */
export interface PluginFs {
  /** Reads a UTF-8 (lossy) text file from a whitelisted directory. */
  readText(path: string, opts?: FsReadTextOptions): Promise<string>;
}

/** Structured host logger exposed at `ctx.log` (automatically tagged with `plugin_id` and `request_id`). */
export interface PluginLogger {
  debug(message: string, extra?: unknown): void;
  info(message: string, extra?: unknown): void;
  warn(message: string, extra?: unknown): void;
  error(message: string, extra?: unknown): void;
}

/** Plugin telemetry counter capability exposed at `ctx.metrics`. */
export interface PluginMetrics {
  /** Increments named counter by `delta` (default `1`, floored non-negative integer). */
  inc(name: string, delta?: number): void;
}

/** Pure utility helpers exposed at `ctx.utils`. */
export interface PluginUtils {
  /** Generates a random RFC 4122 UUID v4 string. */
  uuid(): string;
  /** Returns current UTC Unix timestamp in milliseconds. */
  nowMs(): number;
  /** Sleeps for `ms` milliseconds (capped at 120000ms), aborting immediately if the request is cancelled. */
  sleep(ms: number): Promise<void>;
  /** Strips ASCII control characters (`0x00-0x08, 0x0B-0x0C, 0x0E-0x1F, 0x7F`), trims, and optionally truncates to `maxLen`. */
  sanitizeText(text: string, maxLen?: number): string;
}

// ============================================================================
// Built-in Protocol Helpers (`ctx.protocols`)
// ============================================================================

/**
 * A synthesized Server-Sent Event frame converted to wire SSE bytes by the Rust host.
 */
export interface SynthesizedSseEvent {
  /** Optional SSE `event:` line (omitted if `null` or `undefined`). */
  event?: string | null;
  /** SSE `data:` payload string. */
  data: string;
}

/** Single web search result entry accepted by `ctx.protocols.anthropic.sse.buildWebSearch*`. */
export interface AnthropicWebSearchResultInput {
  /** Result URL (used if `url` is provided). */
  url?: string;
  /** Alternate URL field (used when `url` is omitted, e.g. Gemini grounding chunks). */
  uri?: string;
  /** Result page title (defaults to `url` if empty). */
  title?: string;
  /** Optional encrypted content payload (defaults to `""`). */
  encrypted_content?: string;
  /** Optional page age metadata. */
  page_age?: string | number | null;
}

/** Normalized `web_search_result` item emitted in Anthropic `web_search_tool_result` blocks. */
export interface AnthropicWebSearchResultBlock {
  type: "web_search_result";
  url: string;
  title: string;
  encrypted_content: string;
  page_age?: string | number | null;
}

/** Options for synthesizing an Anthropic Messages API web-search response (SSE or JSON). */
export interface AnthropicWebSearchOptions {
  /** Model ID echoed in the message envelope (default `"claude-sonnet-4-20250514"`). */
  model?: string;
  /** Search query emitted inside `server_tool_use` input. */
  query?: string;
  /** Stable tool-use ID linking `server_tool_use` and `web_search_tool_result` (default random `"srvtoolu_..."`). */
  toolUseId?: string;
  /** List of search result citations. */
  results?: AnthropicWebSearchResultInput[];
  /** Assistant summary text emitted in the final `text` content block. */
  summaryText?: string;
  /** Anthropic `stop_reason` (default `"end_turn"`). */
  stopReason?: string;
}

/** Non-streaming Anthropic `message` JSON payload returned by `buildWebSearchJson`. */
export interface AnthropicWebSearchMessage {
  id: string;
  type: "message";
  role: "assistant";
  model: string;
  content: [
    {
      type: "server_tool_use";
      id: string;
      name: "web_search";
      input: { query: string };
    },
    {
      type: "web_search_tool_result";
      tool_use_id: string;
      content: AnthropicWebSearchResultBlock[];
    },
    {
      type: "text";
      text: string;
    },
  ];
  stop_reason: string;
  stop_sequence: null;
  usage: {
    input_tokens: number;
    output_tokens: number;
    server_tool_use: { web_search_requests: number };
  };
}

/** Anthropic Messages SSE / JSON synthesis helpers exposed at `ctx.protocols.anthropic.sse`. */
export interface AnthropicSseHelper {
  /**
   * Builds a complete, spec-compliant Anthropic Messages SSE event sequence for a server-side
   * `web_search` response (`message_start` -> `server_tool_use` -> `input_json_delta` ->
   * `web_search_tool_result` -> `text` -> `message_delta` -> `message_stop`).
   */
  buildWebSearchEvents(opts?: AnthropicWebSearchOptions): SynthesizedSseEvent[];
  /** Builds the equivalent non-streaming Anthropic `message` JSON object. */
  buildWebSearchJson(opts?: AnthropicWebSearchOptions): AnthropicWebSearchMessage;
}

/** Alias for {@link AnthropicSseHelper}. */
export type AnthropicSseBuilder = AnthropicSseHelper;

/** OpenAI Responses API helpers exposed at `ctx.protocols.openai.responses`. */
export interface OpenAiResponsesHelper {
  /**
   * Constructs a `response.failed` SSE event with a sanitized string `error.code` and stripped
   * `detail.type: "error"` field.
   */
  failedSseEvent(
    error?: unknown,
    upstreamResponse?: Record<string, unknown> | null,
  ): SynthesizedSseEvent;
  /**
   * Converts a terminal OpenAI Response JSON object (`status` in `"completed" | "failed" | "incomplete"`)
   * into its corresponding `response.<status>` SSE event, or returns `null` if not terminal.
   */
  terminalResponseEvent(
    payload: Record<string, unknown> | null | undefined,
  ): SynthesizedSseEvent | null;
  /**
   * Normalizes JSON error bodies by coercing numeric `code` / `error.code` values to strings
   * and removing invalid `detail.type === "error"` fields. Returns the input unchanged if not JSON
   * or no normalization is needed.
   */
  normalizeErrorBody(text: string): string;
}

/** Extracted web grounding citation from a Gemini `generateContent` response. */
export interface GeminiGroundingChunk {
  title: string;
  uri: string;
}

/** Gemini response extraction helpers exposed at `ctx.protocols.gemini`. */
export interface GeminiHelper {
  /** Extracts `{ title, uri }` items from `candidates[0].groundingMetadata.groundingChunks`. */
  extractGroundingChunks(payload: unknown): GeminiGroundingChunk[];
  /** Concatenates all text parts from `candidates[0].content.parts`. */
  extractText(payload: unknown): string;
}

/** Deep-frozen built-in protocol helper namespace exposed at `ctx.protocols`. */
export interface ProtocolsHelper {
  readonly anthropic: {
    readonly sse: AnthropicSseHelper;
  };
  readonly openai: {
    readonly responses: OpenAiResponsesHelper;
  };
  readonly gemini: GeminiHelper;
  /**
   * Parses an HTTP `Retry-After` header (case-insensitive, delta-seconds or HTTP-date)
   * into milliseconds, or returns `null` if absent/invalid.
   */
  parseRetryAfter(
    headers: Record<string, string | number | undefined> | null | undefined,
  ): number | null;
  /**
   * Heuristically classifies a rate-limit error JSON object or text snippet into
   * `"quota" | "concurrency" | "tokens" | "requests" | "unknown"`.
   */
  classifyRateLimitKind(payloadOrText: unknown): RateLimitKind;
}

/**
 * Per-invocation sandboxed host context passed as the second argument to every plugin hook.
 */
export interface HostContext<TConfig = Record<string, unknown>> {
  /** Host bridge API version string (currently `"1.0"`). */
  readonly apiVersion: "1.0";
  /** Returns `true` if the host runtime provides the named capability. */
  hasCapability(name: HostCapability | (string & {})): boolean;
  /** Merged plugin configuration (`defaultConfig` < global plugin config < per-site config). */
  readonly config: TConfig;
  /** Sanitized active site metadata (never contains API keys). */
  readonly site: SitePublicInfo;
  /** Metadata about the current proxied HTTP request and retry counters. */
  readonly request: RequestMeta;
  /** Outbound HTTP fetch capability (requires `"upstream_fetch"`). */
  readonly http: PluginHttp;
  /** Deep-frozen protocol helpers for Anthropic, OpenAI Responses, Gemini, and rate limits. */
  readonly protocols: ProtocolsHelper;
  /** Live UI/SSE state reporting capability. */
  readonly state: PluginLiveState;
  /** Per-plugin synchronous SQLite KV storage (requires `"storage"`). */
  readonly storage: PluginStorage;
  /** Whitelisted read-only filesystem reader (requires `"fs_read_whitelist"`). */
  readonly fs: PluginFs;
  /** Structured logger forwarded to Firefly's tracing pipeline. */
  readonly log: PluginLogger;
  /** Named counter metrics. */
  readonly metrics: PluginMetrics;
  /** Utility helpers (`uuid`, `nowMs`, `sleep`, `sanitizeText`). */
  readonly utils: PluginUtils;
}

// ============================================================================
// Hook 1: onRequest
// ============================================================================

/** Input payload passed to `onRequest`. */
export interface RequestHookInput {
  /** HTTP method (e.g. `"POST"`). */
  method: string;
  /** Normalized upstream path (without query string). */
  path: string;
  /** Query string without leading `?`, or `null`. */
  query: string | null;
  /** Lowercased request headers. */
  headers: Record<string, string>;
  /** UTF-8 (lossy) request body text. */
  bodyText: string;
  /** Parsed JSON body if uncompressed valid JSON, otherwise `null`. */
  bodyJson: unknown;
  /** `true` if the incoming request body has a non-identity `content-encoding`. */
  bodyIsCompressed: boolean;
}

/** Pass request through unchanged to the next plugin / upstream. */
export interface RequestPassResult {
  action: "pass";
}

/**
 * Rewrite parts of the outgoing upstream request and continue down the plugin chain.
 * Only provided fields are modified; omitted fields retain their previous values.
 */
export interface RequestRewriteResult {
  action: "rewrite";
  /** Replacement upstream path (also re-runs protocol detection). */
  path?: string;
  /** Replacement query string (`null` or `""` clears the query string). */
  query?: string | null;
  /** Headers to merge/override on the upstream request (lowercased by host). */
  headers?: Record<string, string>;
  /** Replacement JSON body (serialized with `JSON.stringify`, marks body uncompressed). */
  bodyJson?: unknown;
  /** Replacement UTF-8 text body (marks body uncompressed). */
  bodyText?: string;
  /** Replacement body (string sent verbatim; non-null object/array serialized as JSON). */
  body?: unknown;
}

/**
 * Short-circuit the request and return a synthesized response directly to the client
 * without calling the upstream server.
 */
export interface RequestRespondResult {
  action: "respond";
  /** HTTP status code (default `200`). */
  status?: number;
  /** Response headers (lowercased by host; `content-type: application/json` auto-added for JSON body). */
  headers?: Record<string, string>;
  /** JSON response body (serialized with `JSON.stringify`). */
  bodyJson?: unknown;
  /** Raw UTF-8 text response body. */
  bodyText?: string;
  /** Response body (string sent verbatim; non-null object/array serialized as JSON). */
  body?: unknown;
  /** Synthesized SSE events streamed directly to the client. */
  sseEvents?: SynthesizedSseEvent[];
}

/** Union of valid return actions for `onRequest`. Returning `void`/`null`/`undefined` equals `pass`. */
export type RequestHookResult =
  | RequestPassResult
  | RequestRewriteResult
  | RequestRespondResult;

// ============================================================================
// Hook 2: classifyAttempt
// ============================================================================

/** Stage of an upstream attempt where a failure or retryable condition was detected. */
export type AttemptFailureStage =
  | "connect"
  | "headers"
  | "sse_probe"
  | "response_body"
  | "idle_timeout"
  | (string & {});

/** Parsed SSE frame exposed inside `classifyAttempt` (`attempt.sseEvent`). */
export interface SseFramePayload {
  /** SSE `event:` line if present, otherwise `null`. */
  event: string | null;
  /** Alias of `event` (`SseFrame.event_type`). */
  eventType: string | null;
  /** Raw SSE `data:` string. */
  data: string;
  /** Parsed JSON object if `data` is valid JSON, otherwise `null`. */
  json: unknown;
}

/** Failure details passed to `classifyAttempt`. */
export interface AttemptFailureInput {
  /** Pipeline stage where the failure occurred. */
  stage: AttemptFailureStage;
  /** HTTP response status code if headers were received, otherwise `null`. */
  status: number | null;
  /** Lowercased upstream response headers (empty if failure occurred before headers). */
  headers: Record<string, string>;
  /** Error response body text if buffered, otherwise `null`. */
  bodyText: string | null;
  /** Parsed JSON from `bodyText` if valid JSON, otherwise `null`. */
  bodyJson: unknown;
  /** Failing SSE frame when `stage === "sse_probe"`, otherwise `null`. */
  sseEvent: SseFramePayload | null;
  /** Transport/connect error code when `stage === "connect"`, otherwise `null`. */
  connectErrorCode: string | null;
  /** `true` if the failure happened before establishing an upstream connection/response. */
  isPreConnect: boolean;
  /** Number of consecutive pre-connect failures observed so far. */
  consecutiveConnectRetries: number;
  /** `true` if model output has already been committed to the client (retries are unsafe). */
  outputCommitted: boolean;
  /** `true` if any response payload has already been observed. */
  hasResponseOutput: boolean;
}

/** Alias for {@link AttemptFailureInput}. */
export type AttemptInfo = AttemptFailureInput;

/** Defer classification to subsequent plugins (or fall back to non-retryable failure). */
export interface AttemptPassResult {
  action: "pass";
}

/** Instruct Firefly's retry engine to schedule another upstream attempt. */
export interface AttemptRetryResult {
  action: "retry";
  /** Independent retry counter bucket name (default `"default"`). */
  bucket?: string;
  /** Delay before the next attempt in milliseconds (default `1000`). */
  delayMs?: number;
  /** Optional cap on retries within this `bucket` (`undefined` = unlimited bucket retries). */
  maxBucketRetries?: number;
  /** Optional cap on total retries across all buckets for this request. */
  maxTotalRetries?: number;
  /** Machine-readable retry reason (default `"retry"`). */
  reason?: string;
  /** Classified rate-limit kind for telemetry and UI badges. */
  rateLimitKind?: RateLimitKind | (string & {});
  /** Human-readable status message for live telemetry. */
  message?: string;
  /** Optional override for SSE keepalive heartbeat interval (ms) while retrying. */
  heartbeatIntervalMs?: number;
  /** Optional override for upstream idle timeout (ms) on subsequent attempt. */
  upstreamIdleTimeoutMs?: number;
}

/** Immediately stop retrying and surface the upstream failure to the client. */
export interface AttemptFailResult {
  action: "fail";
  /** Machine-readable reason why retries stopped (e.g. `"max_retries_exceeded"`, `"non_retryable"`). */
  stopReason?: string;
  /** Classified rate-limit kind if applicable. */
  rateLimitKind?: RateLimitKind | (string & {});
  /** Diagnostic error code recorded in request logs. */
  errorCode?: string;
  /** Diagnostic error type recorded in request logs. */
  errorType?: string;
}

/** Union of valid return actions for `classifyAttempt`. Returning `void`/`null`/`undefined` equals `pass`. */
export type AttemptDecisionResult =
  | AttemptPassResult
  | AttemptRetryResult
  | AttemptFailResult;

/** Alias for {@link AttemptDecisionResult}. */
export type RetryDecision = AttemptDecisionResult;

// ============================================================================
// Hook 3: onResponseHeaders
// ============================================================================

/** Input payload passed to `onResponseHeaders`. */
export interface ResponseHeadersInput {
  /** Upstream HTTP response status code. */
  status: number;
  /** Lowercased upstream response headers. */
  headers: Record<string, string>;
}

/** Leave response headers unmodified. */
export interface ResponseHeadersPassResult {
  action: "pass";
}

/** Override or add headers on the downstream response. */
export interface ResponseHeadersModifyResult {
  action: "modify_headers" | "modifyHeaders";
  /** Map of header names to values to set on the response. */
  headers: Record<string, string>;
}

/** Reject an invalid upstream response (e.g. HTML error page returned with HTTP 200) as a protocol error. */
export interface ResponseHeadersProtocolErrorResult {
  action: "protocol_error" | "protocolError";
  /** HTTP status code returned to the client (default `502`). */
  status?: number;
  /** Machine-readable error code (default `"protocol_error"`). */
  code?: string;
  /** Alias for `code`. */
  errorCode?: string;
  /** Human-readable error message (default `"Upstream protocol error"`). */
  message?: string;
}

/** Union of valid return actions for `onResponseHeaders`. Returning `void`/`null`/`undefined` equals `pass`. */
export type ResponseHeadersResult =
  | ResponseHeadersPassResult
  | ResponseHeadersModifyResult
  | ResponseHeadersProtocolErrorResult;

// ============================================================================
// Hook 4: onSseEvent
// ============================================================================

/** Input payload passed to `onSseEvent` for each parsed upstream SSE frame. */
export interface SseEventInput {
  /** SSE `event:` line if present, otherwise `null`. */
  event: string | null;
  /** Alias of `event` (`SseFrame.event_type`). */
  eventType: string | null;
  /** Raw SSE `data:` string. */
  data: string;
  /** Parsed JSON object if `data` is valid JSON, otherwise `null`. */
  json: unknown;
  /** `true` if Firefly already opened the downstream SSE stream with a keepalive heartbeat. */
  heartbeatOpened: boolean;
}

/** Alias for {@link SseEventInput}. */
export type SseFrameInput = SseEventInput;

/** Forward the original SSE frame untouched. */
export interface SseEventPassResult {
  action: "pass";
}

/** Silently drop this SSE frame from the downstream stream. */
export interface SseEventDropResult {
  action: "drop";
}

/**
 * Replace the incoming SSE frame with one or more synthesized events or raw SSE chunks.
 * Provide `events` (or `sseEvents`), OR `raw`, OR a single inline `event`/`data` pair.
 */
export interface SseEventReplaceResult {
  action: "replace";
  /** Replacement structured events or raw wire SSE strings. */
  events?: Array<SynthesizedSseEvent | string>;
  /** Alias for `events`. */
  sseEvents?: Array<SynthesizedSseEvent | string>;
  /** Single raw wire SSE chunk string (e.g. `"event: ping\ndata: {}\n\n"`). */
  raw?: string;
  /** Shorthand single replacement event name (used when `events` and `raw` are omitted). */
  event?: string | null;
  /** Alias for shorthand `event`. */
  eventType?: string | null;
  /** Shorthand single replacement event `data:` payload (string or JSON-serializable value). */
  data?: unknown;
}

/** Union of valid return actions for `onSseEvent`. Returning `void`/`null`/`undefined` equals `pass`. */
export type SseEventResult =
  | SseEventPassResult
  | SseEventDropResult
  | SseEventReplaceResult;

// ============================================================================
// Hook 5: onResponseBody
// ============================================================================

/** Input payload passed to `onResponseBody` for buffered non-SSE responses. */
export interface ResponseBodyInput {
  /** Upstream HTTP status code. */
  status: number;
  /** Upstream `content-type` header value (empty string if absent). */
  contentType: string;
  /** UTF-8 (lossy) response body text. */
  bodyText: string;
  /** Parsed JSON body if valid JSON, otherwise `null`. */
  bodyJson: unknown;
  /** `true` if Firefly already opened a downstream SSE heartbeat stream before receiving this JSON body. */
  heartbeatOpened: boolean;
}

/** Forward the response body unmodified. */
export interface ResponseBodyPassResult {
  action: "pass";
}

/** Replace the buffered response body with new text or JSON. */
export interface ResponseBodyReplaceResult {
  action: "replace";
  /** Replacement JSON payload (serialized with `JSON.stringify`). */
  bodyJson?: unknown;
  /** Replacement UTF-8 text payload. */
  bodyText?: string;
  /** Replacement body (string sent verbatim; non-null object/array serialized as JSON). */
  body?: unknown;
}

/**
 * Convert a buffered response body (e.g. a terminal JSON Response arriving after SSE heartbeat)
 * into a sequence of downstream SSE events.
 */
export interface ResponseBodySseEventsResult {
  action: "sse_events" | "sseEvents";
  /** Ordered SSE events to emit to the client. */
  events?: SynthesizedSseEvent[];
  /** Alias for `events`. */
  sseEvents?: SynthesizedSseEvent[];
}

/** Union of valid return actions for `onResponseBody`. Returning `void`/`null`/`undefined` equals `pass`. */
export type ResponseBodyResult =
  | ResponseBodyPassResult
  | ResponseBodyReplaceResult
  | ResponseBodySseEventsResult;

// ============================================================================
// Hook 6: onEnrichDiagnostics
// ============================================================================

/** Input payload passed to `onEnrichDiagnostics` to attach sanitized telemetry to request logs. */
export interface DiagnosticsInput {
  /** Lowercased client request headers. */
  requestHeaders: Record<string, string>;
  /** UTF-8 (lossy) request body text if captured, otherwise `null`. */
  requestBodyText: string | null;
  /** Parsed JSON request body if valid JSON, otherwise `null`. */
  requestBodyJson: unknown;
  /** Lowercased sanitized headers from the last received upstream response, if any. */
  responseHeaders?: Record<string, string>;
  /** Final HTTP status code returned to the client, or `null`. */
  status: number | null;
  /** Protocol-level response status (e.g. `"completed"`, `"failed"`), or `null`. */
  responseStatus: string | null;
  /** Total upstream attempts made. */
  attempts: number;
  /** Total retries executed. */
  retries: number;
  /** Recorded error code, or `null`. */
  errorCode: string | null;
  /** Recorded error type, or `null`. */
  errorType: string | null;
}

/**
 * Sanitized diagnostic metadata merged into the request's persisted log & live telemetry.
 * Never include raw prompts, API keys, or encrypted reasoning ciphertext.
 */
export interface DiagnosticsEnrichmentResult {
  /** Extracted conversation/thread/session identifier. */
  sessionId?: string | null;
  /** Sanitized human-readable session title. */
  sessionTitle?: string | null;
  /** Additional sanitized key-value diagnostic fields (merged across plugins). */
  extra?: Record<string, unknown>;
}

// ============================================================================
// Plugin Definition & Global Helper
// ============================================================================

/**
 * Firefly plugin definition object passed to `definePlugin(...)`.
 * Implement only the hooks declared in your plugin's `manifest.json#hooks`.
 */
export interface FireflyPlugin<TConfig = Record<string, unknown>> {
  /** Inspect, rewrite, or short-circuit incoming proxy requests before upstream dispatch. */
  onRequest?(
    req: RequestHookInput,
    ctx: HostContext<TConfig>,
  ): MaybePromise<RequestHookResult | null | undefined | void>;

  /** Classify failed upstream attempts before output is committed to decide retry vs fail. */
  classifyAttempt?(
    attempt: AttemptFailureInput,
    ctx: HostContext<TConfig>,
  ): MaybePromise<AttemptDecisionResult | null | undefined | void>;

  /** Inspect or modify upstream response headers, or raise a protocol error. */
  onResponseHeaders?(
    res: ResponseHeadersInput,
    ctx: HostContext<TConfig>,
  ): MaybePromise<ResponseHeadersResult | null | undefined | void>;

  /** Inspect, drop, or rewrite individual SSE frames during streaming responses. */
  onSseEvent?(
    event: SseEventInput,
    ctx: HostContext<TConfig>,
  ): MaybePromise<SseEventResult | null | undefined | void>;

  /** Inspect or rewrite buffered non-SSE response bodies, or convert them into SSE events. */
  onResponseBody?(
    res: ResponseBodyInput,
    ctx: HostContext<TConfig>,
  ): MaybePromise<ResponseBodyResult | null | undefined | void>;

  /** Attach sanitized session IDs, session titles, and structured counters to request diagnostics. */
  onEnrichDiagnostics?(
    diag: DiagnosticsInput,
    ctx: HostContext<TConfig>,
  ): MaybePromise<DiagnosticsEnrichmentResult | null | undefined | void>;
}

/** Alias for {@link FireflyPlugin}. */
export type PluginHooks<TConfig = Record<string, unknown>> = FireflyPlugin<TConfig>;

/**
 * Type-safe identity helper for defining a Firefly plugin.
 * Available both as a named export from `"@firefly/plugin-sdk"` and as a QuickJS host global.
 */
export declare function definePlugin<TConfig = Record<string, unknown>>(
  plugin: FireflyPlugin<TConfig>,
): FireflyPlugin<TConfig>;

declare global {
  /**
   * Global identity helper injected by Firefly's QuickJS plugin bootstrap (`protocols_js.rs`).
   */
  function definePlugin<TConfig = Record<string, unknown>>(
    plugin: FireflyPlugin<TConfig>,
  ): FireflyPlugin<TConfig>;
}
