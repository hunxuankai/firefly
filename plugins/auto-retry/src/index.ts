import {
  definePlugin,
  type AttemptDecisionResult,
  type AttemptFailureInput,
  type AttemptFailResult,
  type AttemptRetryResult,
  type HostContext,
  type RateLimitKind,
} from "@firefly/plugin-sdk";

export interface AutoRetryConfig {
  retryStatuses: number[];
  customErrorPatterns: string[];
  backoffMode: "fixed" | "exponential";
  baseDelayMs: number;
  backoffMultiplier: number;
  maxDelayMs: number;
  jitter: boolean;
  respectRetryAfter: boolean;
  maxRetries: number | null;
  maxConnectionRetries: number;
  heartbeatIntervalMs: number;
  upstreamIdleTimeoutMs: number;
}

const DEFAULT_RETRY_STATUSES = [429, 502, 503, 504, 529];

const TRANSIENT_CONNECT_CODES = new Set([
  "ECONNRESET",
  "ECONNREFUSED",
  "ETIMEDOUT",
  "EAI_AGAIN",
  "ENETUNREACH",
  "EHOSTUNREACH",
  "UPSTREAM_CONNECT_ERROR",
  "UPSTREAM_CONNECT_TIMEOUT",
]);

const RETRYABLE_ERROR_CODES = new Set([
  "429",
  "rate_limit",
  "rate_limit_error",
  "rate_limit_exceeded",
  "too_many_requests",
  "overloaded_error",
  "overloaded",
  "session_concurrency_limit",
  "server_error",
  "service_unavailable",
  "resource_exhausted",
]);

const RATE_LIMIT_ERROR_CODES = new Set([
  "429",
  "rate_limit",
  "rate_limit_error",
  "rate_limit_exceeded",
  "too_many_requests",
  "session_concurrency_limit",
  "resource_exhausted",
]);

const BUILTIN_MESSAGE_PATTERNS: readonly string[] = [
  "rate limit exceeded",
  "token rate limit",
  "too many requests",
  "currently experiencing high demand",
  "overloaded",
  "concurrent session limit",
  "channel concurrent",
  "temporarily unavailable",
];

const RATE_LIMIT_MESSAGE_PATTERNS: readonly string[] = [
  "rate limit exceeded",
  "token rate limit",
  "too many requests",
  "concurrent session limit",
  "channel concurrent",
];

const RATE_LIMIT_KIND_LABELS: Readonly<Record<string, string>> = {
  quota: "配额限制",
  concurrency: "并发限制",
  tokens: "Token 限流",
  requests: "请求限流",
  unknown: "触发限流",
};

function isRecord(value: unknown): value is Record<string, unknown> {
  return value !== null && typeof value === "object" && !Array.isArray(value);
}

function toFiniteNonNegInt(value: unknown, fallback: number): number {
  if (typeof value === "number" && Number.isFinite(value) && value >= 0) {
    return Math.floor(value);
  }
  return fallback;
}

function normalizeConfig(raw: Partial<AutoRetryConfig> | undefined): AutoRetryConfig {
  const cfg = raw ?? {};

  const retryStatuses = Array.isArray(cfg.retryStatuses)
    ? cfg.retryStatuses.filter(
        (s): s is number => typeof s === "number" && Number.isInteger(s) && s >= 100 && s <= 599,
      )
    : DEFAULT_RETRY_STATUSES;

  const customErrorPatterns = Array.isArray(cfg.customErrorPatterns)
    ? cfg.customErrorPatterns.filter((p): p is string => typeof p === "string" && p.trim().length > 0)
    : [];

  const backoffMode: "fixed" | "exponential" =
    cfg.backoffMode === "exponential" ? "exponential" : "fixed";

  const baseDelayMs = toFiniteNonNegInt(cfg.baseDelayMs, 3000);
  const backoffMultiplier =
    typeof cfg.backoffMultiplier === "number" &&
    Number.isFinite(cfg.backoffMultiplier) &&
    cfg.backoffMultiplier >= 1
      ? cfg.backoffMultiplier
      : 2;
  const maxDelayMs = toFiniteNonNegInt(cfg.maxDelayMs, 30000);
  const jitter = cfg.jitter === true;
  const respectRetryAfter = cfg.respectRetryAfter !== false;

  let maxRetries: number | null = null;
  if (cfg.maxRetries === null || cfg.maxRetries === undefined) {
    maxRetries = null;
  } else if (typeof cfg.maxRetries === "number" && Number.isFinite(cfg.maxRetries)) {
    maxRetries = Math.max(0, Math.floor(cfg.maxRetries));
  }

  const maxConnectionRetries = toFiniteNonNegInt(cfg.maxConnectionRetries, 2);
  const heartbeatIntervalMs = toFiniteNonNegInt(cfg.heartbeatIntervalMs, 15000);
  const upstreamIdleTimeoutMs = toFiniteNonNegInt(cfg.upstreamIdleTimeoutMs, 300000);

  return {
    retryStatuses,
    customErrorPatterns,
    backoffMode,
    baseDelayMs,
    backoffMultiplier,
    maxDelayMs,
    jitter,
    respectRetryAfter,
    maxRetries,
    maxConnectionRetries,
    heartbeatIntervalMs,
    upstreamIdleTimeoutMs,
  };
}

interface ExtractedErrorSignals {
  codes: string[];
  searchableText: string;
  primaryCode?: string;
  primaryType?: string;
  classificationPayload: unknown;
}

function collectErrorFromObject(
  obj: unknown,
  codes: string[],
  messages: string[],
  meta: { primaryCode?: string; primaryType?: string },
): void {
  if (!isRecord(obj)) {
    return;
  }

  const pushCode = (val: unknown, kind: "code" | "type"): void => {
    if (typeof val === "string") {
      const trimmed = val.trim();
      if (trimmed.length > 0) {
        codes.push(trimmed.toLowerCase());
        if (kind === "code" && !meta.primaryCode) {
          meta.primaryCode = trimmed;
        } else if (kind === "type" && !meta.primaryType) {
          meta.primaryType = trimmed;
        }
      }
    } else if (typeof val === "number" && Number.isFinite(val)) {
      const str = String(val);
      codes.push(str);
      if (kind === "code" && !meta.primaryCode) {
        meta.primaryCode = str;
      }
    }
  };

  const pushMessage = (val: unknown): void => {
    if (typeof val === "string" && val.trim().length > 0) {
      messages.push(val);
    }
  };

  const inspectErrorNode = (node: Record<string, unknown>): void => {
    pushCode(node.code, "code");
    pushCode(node.type, "type");
    pushCode(node.status, "code");
    pushMessage(node.message);
    if (isRecord(node.detail)) {
      pushCode(node.detail.code, "code");
      pushCode(node.detail.type, "type");
      pushMessage(node.detail.message);
    }
  };

  if (isRecord(obj.error)) {
    inspectErrorNode(obj.error);
  }
  if (isRecord(obj.response) && isRecord(obj.response.error)) {
    inspectErrorNode(obj.response.error);
  }
  inspectErrorNode(obj);
}

function extractErrorSignals(attempt: AttemptFailureInput): ExtractedErrorSignals {
  const codes: string[] = [];
  const messages: string[] = [];
  const meta: { primaryCode?: string; primaryType?: string } = {};

  if (attempt.sseEvent) {
    if (attempt.sseEvent.json !== null && attempt.sseEvent.json !== undefined) {
      collectErrorFromObject(attempt.sseEvent.json, codes, messages, meta);
    }
    if (attempt.sseEvent.data) {
      messages.push(attempt.sseEvent.data);
    }
  }

  if (attempt.bodyJson !== null && attempt.bodyJson !== undefined) {
    collectErrorFromObject(attempt.bodyJson, codes, messages, meta);
  }

  if (attempt.bodyText) {
    messages.push(attempt.bodyText);
  }

  const searchableText = messages.join("\n");
  const classificationPayload =
    attempt.sseEvent?.json ?? attempt.bodyJson ?? searchableText;

  return {
    codes,
    searchableText,
    primaryCode: meta.primaryCode,
    primaryType: meta.primaryType,
    classificationPayload,
  };
}

function computeDelayMs(
  cfg: AutoRetryConfig,
  priorRetries: number,
  headers: Record<string, string> | null,
  ctx: HostContext<AutoRetryConfig>,
): number {
  if (cfg.respectRetryAfter && headers) {
    const retryAfterMs = ctx.protocols.parseRetryAfter(headers);
    if (retryAfterMs !== null && Number.isFinite(retryAfterMs) && retryAfterMs > 0) {
      return Math.round(retryAfterMs);
    }
  }

  let delay = cfg.baseDelayMs;
  if (cfg.backoffMode === "exponential") {
    const exponent = Math.max(0, priorRetries);
    const rawDelay = cfg.baseDelayMs * Math.pow(cfg.backoffMultiplier, exponent);
    delay = Number.isFinite(rawDelay) ? Math.min(rawDelay, cfg.maxDelayMs) : cfg.maxDelayMs;
  }

  if (cfg.jitter && delay > 0) {
    // Apply ±20% jitter
    const factor = 0.8 + Math.random() * 0.4;
    delay = delay * factor;
  }

  return Math.max(0, Math.round(delay));
}

function formatWaitDuration(delayMs: number): string {
  if (delayMs > 0 && delayMs < 1000 && delayMs % 100 !== 0) {
    return `${delayMs}ms`;
  }
  return `${(delayMs / 1000).toFixed(1)}s`;
}

function formatRetryMessage(
  nextRetries: number,
  delayMs: number,
  detail: string,
): string {
  return `第 ${nextRetries} 次重试 · ${formatWaitDuration(delayMs)} 后重试（${detail}）`;
}

function matchesCustomPattern(
  patterns: readonly string[],
  text: string,
  ctx: HostContext<AutoRetryConfig>,
): boolean {
  if (patterns.length === 0 || text.length === 0) {
    return false;
  }
  for (const pattern of patterns) {
    try {
      const re = new RegExp(pattern, "i");
      if (re.test(text)) {
        return true;
      }
    } catch (err) {
      ctx.log.warn("Invalid regex in customErrorPatterns; skipping", {
        pattern,
        error: err instanceof Error ? err.message : String(err),
      });
    }
  }
  return false;
}

function isTransientConnectFailure(attempt: AttemptFailureInput): boolean {
  if (!attempt.isPreConnect) {
    return false;
  }
  if (!attempt.connectErrorCode) {
    return true;
  }
  const upper = attempt.connectErrorCode.trim().toUpperCase();
  if (TRANSIENT_CONNECT_CODES.has(upper)) {
    return true;
  }
  // Generic pre-connect network failure reported by the host transport.
  return attempt.isPreConnect;
}

export default definePlugin<AutoRetryConfig>({
  classifyAttempt(
    attempt: AttemptFailureInput,
    ctx: HostContext<AutoRetryConfig>,
  ): AttemptDecisionResult {
    // Safety boundary: never replay once model output has been observed or committed.
    if (attempt.outputCommitted || attempt.hasResponseOutput) {
      return {
        action: "fail",
        stopReason: attempt.outputCommitted ? "after_output" : "response_output",
      };
    }

    const cfg = normalizeConfig(ctx.config);

    // Explicitly disabled when maxRetries === 0.
    if (cfg.maxRetries === 0) {
      return {
        action: "fail",
        stopReason: "disabled",
      };
    }

    // 1. Pre-connect transient network errors.
    if (attempt.stage === "connect" && attempt.isPreConnect) {
      if (!isTransientConnectFailure(attempt)) {
        return { action: "pass" };
      }

      const connectCode = attempt.connectErrorCode || "upstream_connect_error";
      if (cfg.maxConnectionRetries <= 0) {
        return {
          action: "fail",
          stopReason: "disabled",
          errorCode: connectCode,
          errorType: "connect_error",
        };
      }

      const priorConnectRetries = ctx.request.bucketRetries.connect ?? 0;
      if (priorConnectRetries >= cfg.maxConnectionRetries) {
        return {
          action: "fail",
          stopReason: "max_connection_retries_exceeded",
          errorCode: connectCode,
          errorType: "connect_error",
        };
      }

      if (cfg.maxRetries !== null && ctx.request.totalRetries >= cfg.maxRetries) {
        return {
          action: "fail",
          stopReason: "max_retries_exceeded",
          errorCode: connectCode,
          errorType: "connect_error",
        };
      }

      const delayMs = computeDelayMs(cfg, priorConnectRetries, null, ctx);
      const nextRetries = ctx.request.totalRetries + 1;
      const message = formatRetryMessage(
        nextRetries,
        delayMs,
        `连接异常 · ${connectCode}`,
      );

      ctx.state.report({
        phase: "retrying",
        attempt: ctx.request.attempt,
        retries: nextRetries,
        retryInMs: delayMs,
        reason: "upstream_connect_error",
        message,
      });

      const decision: AttemptRetryResult = {
        action: "retry",
        bucket: "connect",
        delayMs,
        maxBucketRetries: cfg.maxConnectionRetries,
        reason: "upstream_connect_error",
        message,
        heartbeatIntervalMs: cfg.heartbeatIntervalMs,
        upstreamIdleTimeoutMs: cfg.upstreamIdleTimeoutMs,
      };
      if (cfg.maxRetries !== null) {
        decision.maxTotalRetries = cfg.maxRetries;
      }
      return decision;
    }

    // 2. Non-SSE HTTP error (response_body / headers) or pre-output SSE error (sse_probe).
    if (
      attempt.stage !== "response_body" &&
      attempt.stage !== "headers" &&
      attempt.stage !== "sse_probe"
    ) {
      return { action: "pass" };
    }

    const signals = extractErrorSignals(attempt);
    const searchableLower = signals.searchableText.toLowerCase();

    const statusMatched =
      attempt.status !== null && cfg.retryStatuses.includes(attempt.status);
    const codeMatched = signals.codes.some((c) => RETRYABLE_ERROR_CODES.has(c));
    const messageMatched = BUILTIN_MESSAGE_PATTERNS.some((p) =>
      searchableLower.includes(p),
    );
    const customMatched = matchesCustomPattern(
      cfg.customErrorPatterns,
      signals.searchableText,
      ctx,
    );

    if (!statusMatched && !codeMatched && !messageMatched && !customMatched) {
      return { action: "pass" };
    }

    const isRateLimit =
      attempt.status === 429 ||
      signals.codes.some((c) => RATE_LIMIT_ERROR_CODES.has(c)) ||
      RATE_LIMIT_MESSAGE_PATTERNS.some((p) => searchableLower.includes(p));

    let rateLimitKind: RateLimitKind | undefined;
    if (isRateLimit) {
      rateLimitKind = ctx.protocols.classifyRateLimitKind(
        signals.classificationPayload,
      );
    }

    const isOverloaded =
      attempt.status === 529 ||
      signals.codes.includes("overloaded") ||
      signals.codes.includes("overloaded_error") ||
      searchableLower.includes("overloaded") ||
      searchableLower.includes("currently experiencing high demand");

    let reason: string;
    if (isRateLimit) {
      reason = "rate_limit";
    } else if (isOverloaded) {
      reason = "overloaded";
    } else if (customMatched && !statusMatched && !codeMatched && !messageMatched) {
      reason = "custom_error_pattern";
    } else if (attempt.stage === "sse_probe") {
      reason = "sse_error";
    } else if (attempt.status !== null) {
      reason = `http_${attempt.status}`;
    } else {
      reason = "temporary_error";
    }

    // Stop cleanly once total retry budget is exhausted without emitting a spurious retrying patch.
    if (cfg.maxRetries !== null && ctx.request.totalRetries >= cfg.maxRetries) {
      const failDecision: AttemptFailResult = {
        action: "fail",
        stopReason: "max_retries_exceeded",
      };
      if (rateLimitKind) {
        failDecision.rateLimitKind = rateLimitKind;
      }
      if (signals.primaryCode) {
        failDecision.errorCode = signals.primaryCode;
      }
      if (signals.primaryType) {
        failDecision.errorType = signals.primaryType;
      }
      return failDecision;
    }

    const priorTempRetries = ctx.request.bucketRetries.temporary ?? 0;
    const delayMs = computeDelayMs(cfg, priorTempRetries, attempt.headers, ctx);
    const nextRetries = ctx.request.totalRetries + 1;

    const statusLabel =
      attempt.stage === "sse_probe"
        ? "SSE 错误"
        : attempt.status !== null
          ? String(attempt.status)
          : "上游错误";

    let detail: string;
    if (rateLimitKind) {
      const rlLabel = RATE_LIMIT_KIND_LABELS[rateLimitKind] ?? "触发限流";
      detail = `${statusLabel} · ${rlLabel}`;
    } else if (isOverloaded) {
      detail = `${statusLabel} · 服务过载`;
    } else if (reason === "custom_error_pattern") {
      detail = `${statusLabel} · 匹配自定义规则`;
    } else {
      detail = attempt.stage === "sse_probe" ? "SSE 错误 · 临时异常" : `HTTP ${statusLabel}`;
    }

    const message = formatRetryMessage(nextRetries, delayMs, detail);

    ctx.state.report({
      phase: "retrying",
      attempt: ctx.request.attempt,
      retries: nextRetries,
      retryInMs: delayMs,
      reason,
      ...(rateLimitKind ? { rateLimitKind } : {}),
      message,
    });

    const decision: AttemptRetryResult = {
      action: "retry",
      bucket: "temporary",
      delayMs,
      reason,
      message,
      heartbeatIntervalMs: cfg.heartbeatIntervalMs,
      upstreamIdleTimeoutMs: cfg.upstreamIdleTimeoutMs,
    };
    if (cfg.maxRetries !== null) {
      decision.maxTotalRetries = cfg.maxRetries;
    }
    if (rateLimitKind) {
      decision.rateLimitKind = rateLimitKind;
    }
    return decision;
  },
});
