import {
  definePlugin,
  type AttemptDecisionResult,
  type AttemptFailureInput,
  type AttemptRetryResult,
  type DiagnosticsEnrichmentResult,
  type DiagnosticsInput,
  type HostContext,
  type RequestHookInput,
  type RequestHookResult,
  type ResponseBodyInput,
  type ResponseBodyResult,
  type ResponseHeadersInput,
  type ResponseHeadersResult,
  type SseEventInput,
  type SseEventResult,
  type SynthesizedSseEvent,
} from "@firefly/plugin-sdk";

export interface CodexCompatConfig {
  rewriteResponsesPath: boolean;
  maxEncryptedContentRetries: number;
  retryDelayMs: number;
  maxRetries: number | null;
  heartbeatIntervalMs: number;
  upstreamIdleTimeoutMs: number;
  rejectHtmlOn200: boolean;
  normalizeNumericErrorCode: boolean;
  convertSseErrorsToResponseFailed: boolean;
  resolveSessionTitles: boolean;
  sessionIndexPath: string;
}

const DEFAULT_SESSION_INDEX_PATH = "~/.codex/session_index.jsonl";
const SESSION_CACHE_TTL_MS = 1000;
const MAX_SESSION_CACHE_PATHS = 32;
const MAX_REQUEST_SCRATCH_ENTRIES = 256;

const FAILURE_EVENTS = new Set(["error", "response.failed", "response.incomplete"]);
const TERMINAL_RESPONSE_EVENT_TYPES = new Set([
  "response.completed",
  "response.failed",
  "response.incomplete",
]);
const NON_RETRYABLE_ENCRYPTED_STATUSES = new Set([401, 403, 407]);

const RESPONSES_ROUTE_RE = /^\/(?:v1\/)?responses(?:\/|$)/;
const RESPONSES_CREATE_ROUTE_RE = /^\/(?:v1\/)?responses\/?$/;
const INPUT_ITEM_PATH_RE = /^input(?:\[(\d+)\]|\.(\d+))(?:\.encrypted_content)?$/;
const SAFE_ERROR_PARAM_RE = /^input(?:\[\d{1,9}\]|\.\d{1,9})(?:\.encrypted_content)?$/;
const SAFE_REQUEST_ID_RE = /^[\w.:-]{8,128}$/;
const REQUEST_ID_IN_MESSAGE_RE = /\brequest[ _-]id\s*:\s*([\w.:-]{8,128})(?=[\s)]|$)/i;
const SESSION_UUID_RE =
  /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i;

const ENCRYPTED_CONTENT_FAILURE_RE =
  /\bencrypted[ _-]content\b[^;\n]*?\b(?:could not|cannot|can't)\s+be\s+(?:verified|decrypted)\b/i;
const ENCRYPTED_VERIFICATION_FAILURE_RE =
  /\b(?:could not|cannot|can't|unable to|failed to)\s+(?:verify|decrypt)\s+(?:the\s+)?encrypted[ _-]content\b|\binvalid\s+encrypted[ _-]content\b|\bencrypted[ _-]content\s+(?:verification|decryption)\s+failed\b/i;
const INVALID_PARAM_MESSAGE_RE = /^invalid (?:value|encrypted[ _-]content)(?:[.:]|$)/i;

// VT/ANSI escape sequence & control/bidi stripping patterns (equivalent to Node stripVTControlCharacters + diagnostics.mjs).
const ANSI_OSC_RE = /\u001b\][^\u0007\u001b]*(?:\u0007|\u001b\\)/g;
const ANSI_DCS_ETC_RE = /\u001b[PX^_][^\u001b]*\u001b\\/g;
const ANSI_CSI_RE = /\u001b\[[0-?]*[ -/]*[@-~]/g;
const C1_CSI_RE = /\u009b[0-?]*[ -/]*[@-~]/g;
const ANSI_ESC_TWO_RE = /\u001b[@-Z\\-_]/g;
const CONTROL_AND_BIDI_RE =
  /[\u0000-\u001f\u007f-\u009f\u{202a}-\u{202e}\u{2066}-\u{2069}]/gu;

interface SessionTitleCacheEntry {
  titles: Map<string, string>;
  nextRefreshAt: number;
}

interface RequestDiagnosticsScratch {
  upstreamRequestId?: string;
  errorParam?: string;
}

const sessionTitleCache = new Map<string, SessionTitleCacheEntry>();
const requestDiagnosticsScratch = new Map<string, RequestDiagnosticsScratch>();

function isRecord(value: unknown): value is Record<string, unknown> {
  return value !== null && typeof value === "object" && !Array.isArray(value);
}

function toFiniteNonNegInt(value: unknown, fallback: number): number {
  if (typeof value === "number" && Number.isFinite(value) && value >= 0) {
    return Math.floor(value);
  }
  return fallback;
}

function normalizeConfig(raw: Partial<CodexCompatConfig> | undefined): CodexCompatConfig {
  const cfg = raw ?? {};

  let maxRetries: number | null = null;
  if (cfg.maxRetries === null || cfg.maxRetries === undefined) {
    maxRetries = null;
  } else if (typeof cfg.maxRetries === "number" && Number.isFinite(cfg.maxRetries)) {
    maxRetries = Math.max(0, Math.floor(cfg.maxRetries));
  }

  const sessionIndexPath =
    typeof cfg.sessionIndexPath === "string" && cfg.sessionIndexPath.trim().length > 0
      ? cfg.sessionIndexPath.trim()
      : DEFAULT_SESSION_INDEX_PATH;

  return {
    rewriteResponsesPath: cfg.rewriteResponsesPath !== false,
    maxEncryptedContentRetries: toFiniteNonNegInt(cfg.maxEncryptedContentRetries, 2),
    retryDelayMs: toFiniteNonNegInt(cfg.retryDelayMs, 3000),
    maxRetries,
    heartbeatIntervalMs: toFiniteNonNegInt(cfg.heartbeatIntervalMs, 15000),
    upstreamIdleTimeoutMs: toFiniteNonNegInt(cfg.upstreamIdleTimeoutMs, 300000),
    rejectHtmlOn200: cfg.rejectHtmlOn200 !== false,
    normalizeNumericErrorCode: cfg.normalizeNumericErrorCode !== false,
    convertSseErrorsToResponseFailed: cfg.convertSseErrorsToResponseFailed !== false,
    resolveSessionTitles: cfg.resolveSessionTitles !== false,
    sessionIndexPath,
  };
}

function normalizePathOnly(path: string): string {
  const idx = path.search(/[?#]/);
  return idx === -1 ? path : path.slice(0, idx);
}

function isResponsesRoute(path: string): boolean {
  return RESPONSES_ROUTE_RE.test(normalizePathOnly(path));
}

function isResponsesCreateRoute(path: string): boolean {
  return RESPONSES_CREATE_ROUTE_RE.test(normalizePathOnly(path));
}

function extractMediaType(contentType: string | undefined): string {
  if (typeof contentType !== "string") return "";
  return contentType.split(";", 1)[0].trim().toLowerCase();
}

function safeSessionId(value: unknown): string | undefined {
  return typeof value === "string" && SESSION_UUID_RE.test(value)
    ? value.toLowerCase()
    : undefined;
}

function safeRequestId(value: unknown): string | undefined {
  return typeof value === "string" && SAFE_REQUEST_ID_RE.test(value) ? value : undefined;
}

function safeErrorParam(value: unknown): string | undefined {
  return typeof value === "string" && SAFE_ERROR_PARAM_RE.test(value) ? value : undefined;
}

function sanitizeSessionTitle(
  value: unknown,
  ctx: HostContext<CodexCompatConfig>,
): string | undefined {
  if (typeof value !== "string") return undefined;
  const stripped = value
    .replace(ANSI_OSC_RE, "")
    .replace(ANSI_DCS_ETC_RE, "")
    .replace(ANSI_CSI_RE, "")
    .replace(C1_CSI_RE, "")
    .replace(ANSI_ESC_TWO_RE, "")
    .replace(CONTROL_AND_BIDI_RE, " ")
    .replace(/\s+/g, " ")
    .trim();
  const base = ctx.utils.sanitizeText(stripped);
  if (!base) return undefined;
  const chars = Array.from(base);
  return chars.length > 200 ? `${chars.slice(0, 199).join("")}…` : base;
}

function getHeaderCaseInsensitive(
  headers: Record<string, unknown> | null | undefined,
  name: string,
): string | undefined {
  if (!headers) return undefined;
  const direct = headers[name];
  if (typeof direct === "string") return direct;
  const lower = name.toLowerCase();
  for (const key of Object.keys(headers)) {
    if (key.toLowerCase() === lower) {
      const val = headers[key];
      if (typeof val === "string") return val;
    }
  }
  return undefined;
}

function recordScratchDiagnostics(
  requestId: string,
  patch: RequestDiagnosticsScratch,
): void {
  if (!patch.upstreamRequestId && !patch.errorParam) return;
  if (
    !requestDiagnosticsScratch.has(requestId) &&
    requestDiagnosticsScratch.size >= MAX_REQUEST_SCRATCH_ENTRIES
  ) {
    const oldest = requestDiagnosticsScratch.keys().next().value;
    if (oldest !== undefined) {
      requestDiagnosticsScratch.delete(oldest);
    }
  }
  const existing = requestDiagnosticsScratch.get(requestId) ?? {};
  if (patch.upstreamRequestId) {
    existing.upstreamRequestId = patch.upstreamRequestId;
  }
  if (patch.errorParam) {
    existing.errorParam = patch.errorParam;
  }
  requestDiagnosticsScratch.set(requestId, existing);
}

function extractErrorDiagnosticsFromEnvelope(
  error: Record<string, unknown> | null,
): RequestDiagnosticsScratch {
  const msg = error && typeof error.message === "string" ? error.message : "";
  const upstreamRequestId = msg
    ? safeRequestId(REQUEST_ID_IN_MESSAGE_RE.exec(msg)?.[1])
    : undefined;
  const errorParam = error ? safeErrorParam(error.param) : undefined;
  return {
    ...(upstreamRequestId ? { upstreamRequestId } : {}),
    ...(errorParam ? { errorParam } : {}),
  };
}

/**
 * Inspect structured error envelopes only: model output may quote these same errors as ordinary text.
 * Ported directly from `codex-api-compat/encrypted-context.mjs`.
 */
function encryptedContentFailure(
  payload: unknown,
  eventType = "",
): Record<string, unknown> | null {
  if (!isRecord(payload)) return null;
  const type = eventType || (typeof payload.type === "string" ? payload.type : "");
  if (type && !FAILURE_EVENTS.has(type)) return null;
  if (
    typeof payload.status === "string" &&
    payload.status.length > 0 &&
    payload.status !== "failed" &&
    payload.status !== "incomplete"
  ) {
    return null;
  }
  const responseObj = isRecord(payload.response) ? payload.response : null;
  const error =
    (isRecord(payload.error) ? payload.error : null) ??
    (responseObj && isRecord(responseObj.error) ? responseObj.error : null) ??
    (type === "error" ? payload : null);
  if (!error) return null;

  if (
    error.code === "invalid_encrypted_content" ||
    error.type === "invalid_encrypted_content"
  ) {
    return error;
  }

  const message = typeof error.message === "string" ? error.message : "";
  if (
    ENCRYPTED_CONTENT_FAILURE_RE.test(message) ||
    ENCRYPTED_VERIFICATION_FAILURE_RE.test(message)
  ) {
    return error;
  }

  if (
    typeof error.param === "string" &&
    INPUT_ITEM_PATH_RE.test(error.param) &&
    error.param.endsWith(".encrypted_content") &&
    INVALID_PARAM_MESSAGE_RE.test(message.trim())
  ) {
    return error;
  }

  return null;
}

function payloadHasResponseOutput(payload: unknown): boolean {
  if (!isRecord(payload)) return false;
  if (Array.isArray(payload.output) && payload.output.length > 0) return true;
  if (
    isRecord(payload.response) &&
    Array.isArray(payload.response.output) &&
    payload.response.output.length > 0
  ) {
    return true;
  }
  return false;
}

interface ParsedBufferedSseFailure {
  error: Record<string, unknown> | null;
  payload: unknown;
  hasOutput: boolean;
}

function inspectBufferedSseForEncryptedFailure(bodyText: string): ParsedBufferedSseFailure {
  const frames = bodyText.split(/\r?\n\r?\n/);
  let foundError: Record<string, unknown> | null = null;
  let foundPayload: unknown = null;
  let hasOutput = false;

  for (const rawFrame of frames) {
    if (!rawFrame.trim()) continue;
    let eventType = "";
    const dataLines: string[] = [];
    for (const line of rawFrame.split(/\r\n|\r|\n/)) {
      if (line.startsWith("event:")) {
        eventType = line.slice(6).trim();
      } else if (line.startsWith("data:")) {
        dataLines.push(line.slice(5).replace(/^ /, ""));
      }
    }
    const data = dataLines.join("\n");
    if (!data) continue;
    let parsed: unknown;
    try {
      parsed = JSON.parse(data);
    } catch {
      continue;
    }
    if (payloadHasResponseOutput(parsed)) {
      hasOutput = true;
    }
    if (isRecord(parsed)) {
      const item = isRecord(parsed.item) ? parsed.item : null;
      const part = isRecord(parsed.part) ? parsed.part : null;
      if (
        (item &&
          ((Array.isArray(item.content) && item.content.length > 0) ||
            (Array.isArray(item.summary) && item.summary.length > 0) ||
            (typeof item.encrypted_content === "string" &&
              item.encrypted_content.length > 0))) ||
        (part &&
          ((typeof part.text === "string" && part.text.length > 0) ||
            (typeof part.refusal === "string" && part.refusal.length > 0))) ||
        (typeof parsed.delta === "string" && parsed.delta.length > 0)
      ) {
        hasOutput = true;
      }
    }
    if (!foundError) {
      const err = encryptedContentFailure(parsed, eventType);
      if (err) {
        foundError = err;
        foundPayload = parsed;
      }
    }
  }

  return { error: foundError, payload: foundPayload, hasOutput };
}

interface ExtractedBufferedSseError {
  error: unknown;
  response: Record<string, unknown> | null;
}

function extractBufferedSseError(bodyText: string): ExtractedBufferedSseError | null {
  const frames = bodyText.split(/\r?\n\r?\n/);
  let fallback: ExtractedBufferedSseError | null = null;

  for (const rawFrame of frames) {
    if (!rawFrame.trim()) continue;
    let eventType = "";
    const dataLines: string[] = [];
    for (const line of rawFrame.split(/\r\n|\r|\n/)) {
      if (line.startsWith("event:")) {
        eventType = line.slice(6).trim();
      } else if (line.startsWith("data:")) {
        dataLines.push(line.slice(5).replace(/^ /, ""));
      }
    }
    const data = dataLines.join("\n").trim();
    if (!data || data === "[DONE]") continue;

    let parsed: unknown = null;
    try {
      parsed = JSON.parse(data);
    } catch {
      parsed = null;
    }

    if (isRecord(parsed)) {
      const responseObj = isRecord(parsed.response) ? parsed.response : null;
      const effectiveType =
        eventType || (typeof parsed.type === "string" ? parsed.type : "");
      const hasExplicitError =
        (parsed.error !== undefined && parsed.error !== null) ||
        (responseObj !== null &&
          responseObj.error !== undefined &&
          responseObj.error !== null) ||
        FAILURE_EVENTS.has(effectiveType);

      if (hasExplicitError) {
        const rawErr =
          (parsed.error !== undefined && parsed.error !== null
            ? parsed.error
            : null) ??
          (responseObj && responseObj.error !== undefined && responseObj.error !== null
            ? responseObj.error
            : null) ??
          parsed;
        return { error: rawErr, response: responseObj };
      }

      fallback = { error: parsed, response: responseObj };
    } else if (FAILURE_EVENTS.has(eventType)) {
      return { error: data, response: null };
    } else if (!fallback) {
      fallback = { error: data, response: null };
    }
  }

  return fallback;
}

function stripTopLevelErrorType(err: unknown): unknown {
  if (!isRecord(err)) return err;
  if (err.type !== "error") return err;
  const copy: Record<string, unknown> = { ...err };
  delete copy.type;
  return copy;
}

function normalizeEnvelopeNumericCodes(
  obj: Record<string, unknown>,
): { changed: boolean; normalized: Record<string, unknown> } {
  let changed = false;
  const copy: Record<string, unknown> = { ...obj };

  if (isRecord(copy.response)) {
    const respCopy: Record<string, unknown> = { ...copy.response };
    if (isRecord(respCopy.error) && typeof respCopy.error.code === "number") {
      respCopy.error = { ...respCopy.error, code: String(respCopy.error.code) };
      copy.response = respCopy;
      changed = true;
    }
  }

  if (isRecord(copy.error) && typeof copy.error.code === "number") {
    copy.error = { ...copy.error, code: String(copy.error.code) };
    changed = true;
  }

  return { changed, normalized: copy };
}

function buildTerminalEventFromEnvelope(
  payload: Record<string, unknown>,
  normalizeNumericErrorCode: boolean,
): SynthesizedSseEvent | null {
  const type = typeof payload.type === "string" ? payload.type : "";
  if (TERMINAL_RESPONSE_EVENT_TYPES.has(type) && isRecord(payload.response)) {
    const out = normalizeNumericErrorCode
      ? normalizeEnvelopeNumericCodes(payload).normalized
      : payload;
    return {
      event: type,
      data: JSON.stringify(out),
    };
  }
  return null;
}

async function resolveSessionTitle(
  sessionId: string,
  indexPath: string,
  ctx: HostContext<CodexCompatConfig>,
): Promise<string | undefined> {
  const now = ctx.utils.nowMs();
  let entry = sessionTitleCache.get(indexPath);

  if (!entry || now >= entry.nextRefreshAt) {
    const updated = new Map<string, string>();
    try {
      const contents = await ctx.fs.readText(indexPath);
      const cleaned = contents.replace(/^\u{FEFF}/u, "");
      for (const line of cleaned.split(/\r?\n/)) {
        if (!line.trim()) continue;
        let parsed: unknown;
        try {
          parsed = JSON.parse(line);
        } catch {
          continue;
        }
        if (!isRecord(parsed)) continue;
        const id = safeSessionId(parsed.id);
        if (!id || typeof parsed.thread_name !== "string") continue;
        const title = sanitizeSessionTitle(parsed.thread_name, ctx);
        // Renames are appended to the index; the last name (including a cleared name) wins.
        if (title) {
          updated.set(id, title);
        } else {
          updated.delete(id);
        }
      }
    } catch {
      // Never fail request or diagnostics on missing, unreadable, or non-whitelisted index file.
    }

    if (
      !sessionTitleCache.has(indexPath) &&
      sessionTitleCache.size >= MAX_SESSION_CACHE_PATHS
    ) {
      sessionTitleCache.clear();
    }
    entry = {
      titles: updated,
      nextRefreshAt: now + SESSION_CACHE_TTL_MS,
    };
    sessionTitleCache.set(indexPath, entry);
  }

  return entry.titles.get(sessionId);
}

export default definePlugin<CodexCompatConfig>({
  onRequest(
    req: RequestHookInput,
    ctx: HostContext<CodexCompatConfig>,
  ): RequestHookResult {
    const cfg = normalizeConfig(ctx.config);
    if (
      cfg.rewriteResponsesPath &&
      (req.path === "/responses" || req.path.startsWith("/responses/"))
    ) {
      // Rewrite path ONLY — never touch body bytes (preserves encrypted_content,
      // id, previous_response_id, item_reference, include, and compressed payloads).
      return {
        action: "rewrite",
        path: `/v1${req.path}`,
      };
    }
    return { action: "pass" };
  },

  classifyAttempt(
    attempt: AttemptFailureInput,
    ctx: HostContext<CodexCompatConfig>,
  ): AttemptDecisionResult {
    if (attempt.stage !== "response_body" && attempt.stage !== "sse_probe") {
      return { action: "pass" };
    }

    let payload: unknown = null;
    let eventType = "";
    let bufferedHasOutput = false;

    if (attempt.sseEvent) {
      eventType = attempt.sseEvent.eventType ?? attempt.sseEvent.event ?? "";
      payload = attempt.sseEvent.json;
      if (payload === null && attempt.sseEvent.data) {
        try {
          payload = JSON.parse(attempt.sseEvent.data);
        } catch {
          payload = null;
        }
      }
    } else {
      payload = attempt.bodyJson;
      if (payload === null && attempt.bodyText) {
        try {
          payload = JSON.parse(attempt.bodyText);
        } catch {
          payload = null;
        }
      }
    }

    let matchedError = encryptedContentFailure(payload, eventType);

    // Handle HTTP 4xx/5xx responses whose buffered body is raw SSE frames (e.g. text/event-stream).
    if (!matchedError && !attempt.sseEvent && attempt.bodyText) {
      const mediaType = extractMediaType(
        getHeaderCaseInsensitive(attempt.headers, "content-type"),
      );
      if (
        mediaType === "text/event-stream" ||
        attempt.bodyText.includes("event:") ||
        attempt.bodyText.includes("data:")
      ) {
        const sseCheck = inspectBufferedSseForEncryptedFailure(attempt.bodyText);
        if (sseCheck.error) {
          matchedError = sseCheck.error;
          payload = sseCheck.payload;
          bufferedHasOutput = sseCheck.hasOutput;
        }
      }
    }

    if (!matchedError) {
      // Not an encrypted-content failure: pass so downstream plugins (e.g. auto-retry)
      // can handle normal 429/5xx/rate-limit retries cleanly.
      return { action: "pass" };
    }

    // Record safe error-envelope diagnostic metadata (errorParam / message request ID) for onEnrichDiagnostics.
    recordScratchDiagnostics(
      ctx.request.requestId,
      extractErrorDiagnosticsFromEnvelope(matchedError),
    );

    const cfg = normalizeConfig(ctx.config);

    // Only retry POST /v1/responses or POST /responses (explicitly exclude /responses/compact).
    // Returning `fail` here also ensures a subsequent `auto-retry` plugin will NEVER escalate
    // an encrypted_content error on an unsupported route (e.g. HTTP 429 on /responses/compact).
    if (
      ctx.request.method.toUpperCase() !== "POST" ||
      !isResponsesCreateRoute(ctx.request.path)
    ) {
      return {
        action: "fail",
        stopReason: "unsupported_route",
        errorCode: "invalid_encrypted_content",
      };
    }

    if (
      attempt.status !== null &&
      NON_RETRYABLE_ENCRYPTED_STATUSES.has(attempt.status)
    ) {
      return {
        action: "fail",
        stopReason: "http_status",
        errorCode: "invalid_encrypted_content",
      };
    }

    if (attempt.outputCommitted) {
      return {
        action: "fail",
        stopReason: "after_output",
        errorCode: "invalid_encrypted_content",
      };
    }

    if (
      attempt.hasResponseOutput ||
      bufferedHasOutput ||
      payloadHasResponseOutput(payload)
    ) {
      return {
        action: "fail",
        stopReason: "response_output",
        errorCode: "invalid_encrypted_content",
      };
    }

    if (cfg.maxEncryptedContentRetries <= 0) {
      return {
        action: "fail",
        stopReason: "disabled",
        errorCode: "invalid_encrypted_content",
      };
    }

    if (cfg.maxRetries === 0 || (cfg.maxRetries !== null && ctx.request.totalRetries >= cfg.maxRetries)) {
      return {
        action: "fail",
        stopReason: "total_retry_limit",
        errorCode: "invalid_encrypted_content",
      };
    }

    const prior = ctx.request.bucketRetries.encrypted_content ?? 0;
    if (prior >= cfg.maxEncryptedContentRetries) {
      // CRITICAL: returning `fail` stops subsequent `auto-retry` plugin from escalating an
      // HTTP 429 + invalid_encrypted_content error into infinite rate-limit retries.
      return {
        action: "fail",
        stopReason: "retry_limit",
        errorCode: "invalid_encrypted_content",
      };
    }

    const parsedRetryAfter = ctx.protocols.parseRetryAfter(attempt.headers);
    const delayMs =
      parsedRetryAfter !== null &&
      Number.isFinite(parsedRetryAfter) &&
      parsedRetryAfter > 0
        ? Math.round(parsedRetryAfter)
        : cfg.retryDelayMs;

    const nextBucketRetry = prior + 1;
    const nextTotalRetries = ctx.request.totalRetries + 1;
    const message = `加密内容原样重试 #${nextBucketRetry}/${cfg.maxEncryptedContentRetries}（上下文完整保留）`;

    ctx.state.report({
      phase: "retrying",
      attempt: ctx.request.attempt,
      retries: nextTotalRetries,
      retryInMs: delayMs,
      reason: "encrypted_content",
      message,
    });

    const decision: AttemptRetryResult = {
      action: "retry",
      bucket: "encrypted_content",
      delayMs,
      maxBucketRetries: cfg.maxEncryptedContentRetries,
      reason: "encrypted_content",
      message,
      heartbeatIntervalMs: cfg.heartbeatIntervalMs,
      upstreamIdleTimeoutMs: cfg.upstreamIdleTimeoutMs,
    };
    if (cfg.maxRetries !== null) {
      decision.maxTotalRetries = cfg.maxRetries;
    }
    return decision;
  },

  onResponseHeaders(
    res: ResponseHeadersInput,
    ctx: HostContext<CodexCompatConfig>,
  ): ResponseHeadersResult {
    const cfg = normalizeConfig(ctx.config);
    if (
      cfg.rejectHtmlOn200 &&
      res.status >= 200 &&
      res.status < 300 &&
      res.status !== 204 &&
      ctx.request.method.toUpperCase() !== "HEAD" &&
      isResponsesRoute(ctx.request.path)
    ) {
      const mediaType = extractMediaType(
        getHeaderCaseInsensitive(res.headers, "content-type"),
      );
      if (mediaType === "text/html" || mediaType === "application/xhtml+xml") {
        return {
          action: "protocol_error",
          status: 502,
          code: "upstream_protocol_error",
          message: `Upstream returned HTML instead of a Responses API payload (HTTP ${res.status})`,
        };
      }
    }

    return { action: "pass" };
  },

  onSseEvent(
    event: SseEventInput,
    ctx: HostContext<CodexCompatConfig>,
  ): SseEventResult {
    if (!isResponsesRoute(ctx.request.path)) {
      return { action: "pass" };
    }

    const cfg = normalizeConfig(ctx.config);
    const payload = isRecord(event.json) ? event.json : null;
    const responseObj = payload && isRecord(payload.response) ? payload.response : null;
    const eventType = event.eventType ?? event.event ?? "";

    // Capture safe error diagnostics if present on error/failure frames.
    if (payload) {
      const errObj =
        (isRecord(payload.error) ? payload.error : null) ??
        (responseObj && isRecord(responseObj.error) ? responseObj.error : null);
      if (errObj) {
        recordScratchDiagnostics(
          ctx.request.requestId,
          extractErrorDiagnosticsFromEnvelope(errObj),
        );
      }
    }

    if (cfg.convertSseErrorsToResponseFailed) {
      const isSseErrorEvent =
        eventType === "error" ||
        (!eventType && payload !== null && payload.type === "error") ||
        (!eventType &&
          payload !== null &&
          payload.error !== undefined &&
          payload.error !== null &&
          !payload.type);

      if (isSseErrorEvent) {
        const rawErr =
          (payload && payload.error !== undefined && payload.error !== null
            ? payload.error
            : null) ??
          (responseObj && responseObj.error !== undefined && responseObj.error !== null
            ? responseObj.error
            : null) ??
          payload ??
          event.data;
        const failedEvent = ctx.protocols.openai.responses.failedSseEvent(
          stripTopLevelErrorType(rawErr),
          responseObj,
        );
        return {
          action: "replace",
          events: [failedEvent],
        };
      }
    }

    if (cfg.normalizeNumericErrorCode && payload) {
      const effectiveType =
        eventType || (typeof payload.type === "string" ? payload.type : "");
      if (
        effectiveType === "response.failed" ||
        effectiveType === "response.incomplete"
      ) {
        const { changed, normalized } = normalizeEnvelopeNumericCodes(payload);
        if (changed) {
          return {
            action: "replace",
            events: [
              {
                event: eventType || effectiveType,
                data: JSON.stringify(normalized),
              },
            ],
          };
        }
      }
    }

    return { action: "pass" };
  },

  onResponseBody(
    res: ResponseBodyInput,
    ctx: HostContext<CodexCompatConfig>,
  ): ResponseBodyResult {
    const cfg = normalizeConfig(ctx.config);

    let parsed: unknown = res.bodyJson ?? null;
    if (parsed === null && res.bodyText) {
      try {
        parsed = JSON.parse(res.bodyText);
      } catch {
        parsed = null;
      }
    }

    if (isRecord(parsed)) {
      const responseObj = isRecord(parsed.response) ? parsed.response : null;
      const errObj =
        (isRecord(parsed.error) ? parsed.error : null) ??
        (responseObj && isRecord(responseObj.error) ? responseObj.error : null);
      if (errObj) {
        recordScratchDiagnostics(
          ctx.request.requestId,
          extractErrorDiagnosticsFromEnvelope(errObj),
        );
      }
    }

    if (res.heartbeatOpened && isResponsesRoute(ctx.request.path)) {
      if (isRecord(parsed)) {
        const alreadyEnvelope = buildTerminalEventFromEnvelope(
          parsed,
          cfg.normalizeNumericErrorCode,
        );
        if (alreadyEnvelope) {
          return {
            action: "sse_events",
            events: [alreadyEnvelope],
          };
        }

        const terminalEvt = ctx.protocols.openai.responses.terminalResponseEvent(parsed);
        if (terminalEvt) {
          return {
            action: "sse_events",
            events: [terminalEvt],
          };
        }

        const responseObj = isRecord(parsed.response) ? parsed.response : null;
        if (
          res.status >= 400 ||
          (parsed.error !== undefined && parsed.error !== null) ||
          (responseObj !== null &&
            responseObj.error !== undefined &&
            responseObj.error !== null)
        ) {
          const errVal =
            (parsed.error !== undefined && parsed.error !== null ? parsed.error : null) ??
            (responseObj && responseObj.error !== undefined && responseObj.error !== null
              ? responseObj.error
              : null) ??
            parsed;
          const failedEvt = ctx.protocols.openai.responses.failedSseEvent(
            stripTopLevelErrorType(errVal),
            responseObj,
          );
          return {
            action: "sse_events",
            events: [failedEvt],
          };
        }
      } else if (res.status >= 400) {
        const mediaType = extractMediaType(res.contentType);
        if (
          parsed === null &&
          res.bodyText &&
          (mediaType === "text/event-stream" ||
            /(?:^|\r?\n)data:/.test(res.bodyText))
        ) {
          const sseError = extractBufferedSseError(res.bodyText);
          if (sseError) {
            if (isRecord(sseError.error)) {
              recordScratchDiagnostics(
                ctx.request.requestId,
                extractErrorDiagnosticsFromEnvelope(sseError.error),
              );
            }
            const failedEvt = ctx.protocols.openai.responses.failedSseEvent(
              stripTopLevelErrorType(sseError.error),
              sseError.response,
            );
            return {
              action: "sse_events",
              events: [failedEvt],
            };
          }
        }

        const failedEvt = ctx.protocols.openai.responses.failedSseEvent(
          res.bodyText.trim().length > 0
            ? res.bodyText
            : `The upstream returned HTTP ${res.status}.`,
          null,
        );
        return {
          action: "sse_events",
          events: [failedEvt],
        };
      }

      return { action: "pass" };
    }

    if (cfg.normalizeNumericErrorCode && res.bodyText) {
      const mediaType = extractMediaType(res.contentType);
      if (mediaType === "application/json" || mediaType.endsWith("+json")) {
        const normalized = ctx.protocols.openai.responses.normalizeErrorBody(res.bodyText);
        if (normalized !== res.bodyText) {
          return {
            action: "replace",
            bodyText: normalized,
          };
        }
      }
    }

    return { action: "pass" };
  },

  async onEnrichDiagnostics(
    diag: DiagnosticsInput,
    ctx: HostContext<CodexCompatConfig>,
  ): Promise<DiagnosticsEnrichmentResult> {
    const cfg = normalizeConfig(ctx.config);
    const extra: Record<string, unknown> = {};
    const result: DiagnosticsEnrichmentResult = {};

    // 1. Session ID extraction in exact order: thread-id -> session-id -> session_id
    let sessionId: string | undefined;
    for (const source of ["thread-id", "session-id", "session_id"] as const) {
      const candidate = safeSessionId(
        getHeaderCaseInsensitive(diag.requestHeaders, source),
      );
      if (candidate) {
        sessionId = candidate;
        result.sessionId = candidate;
        extra.sessionIdSource = source;
        break;
      }
    }

    // 2. Session title resolution from whitelisted local Codex session_index.jsonl (1s TTL cache)
    if (sessionId && cfg.resolveSessionTitles) {
      const title = await resolveSessionTitle(sessionId, cfg.sessionIndexPath, ctx);
      if (title) {
        result.sessionTitle = title;
        extra.sessionTitleSource = "session_index";
      }
    }

    // 3. Request context metadata (counts ONLY — never log prompts or ciphertext)
    if (isRecord(diag.requestBodyJson) && Array.isArray(diag.requestBodyJson.input)) {
      const input = diag.requestBodyJson.input;
      const hasEncrypted = (item: unknown): boolean =>
        isRecord(item) &&
        typeof item.encrypted_content === "string" &&
        item.encrypted_content.length > 0;

      let encryptedReasoningItems = 0;
      let compactionItems = 0;
      let otherEncryptedItems = 0;

      for (const item of input) {
        if (!isRecord(item)) continue;
        if (item.type === "reasoning") {
          if (hasEncrypted(item)) encryptedReasoningItems += 1;
        } else if (item.type === "compaction") {
          compactionItems += 1;
        } else if (hasEncrypted(item)) {
          otherEncryptedItems += 1;
        }
      }

      extra.requestContext = {
        inputItems: input.length,
        encryptedReasoningItems,
        compactionItems,
        otherEncryptedItems,
        hasPreviousResponseId:
          typeof diag.requestBodyJson.previous_response_id === "string" &&
          diag.requestBodyJson.previous_response_id.length > 0,
      };
    }

    // 4. Safe upstreamRequestId (directly from diag.responseHeaders) & optional errorParam fallback
    const scratch = requestDiagnosticsScratch.get(ctx.request.requestId);
    requestDiagnosticsScratch.delete(ctx.request.requestId);

    const upstreamRequestId =
      safeRequestId(getHeaderCaseInsensitive(diag.responseHeaders, "x-request-id")) ??
      safeRequestId(getHeaderCaseInsensitive(diag.responseHeaders, "request-id")) ??
      scratch?.upstreamRequestId;
    if (upstreamRequestId) {
      extra.upstreamRequestId = upstreamRequestId;
    }

    const errorParam = scratch?.errorParam;
    if (errorParam) {
      extra.errorParam = errorParam;
    }

    if (Object.keys(extra).length > 0) {
      result.extra = extra;
    }

    return result;
  },
});
