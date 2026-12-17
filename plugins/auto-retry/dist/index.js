var __fireflyPlugin = (() => {
  var __defProp = Object.defineProperty;
  var __getOwnPropDesc = Object.getOwnPropertyDescriptor;
  var __getOwnPropNames = Object.getOwnPropertyNames;
  var __hasOwnProp = Object.prototype.hasOwnProperty;
  var __export = (target, all) => {
    for (var name in all)
      __defProp(target, name, { get: all[name], enumerable: true });
  };
  var __copyProps = (to, from, except, desc) => {
    if (from && typeof from === "object" || typeof from === "function") {
      for (let key of __getOwnPropNames(from))
        if (!__hasOwnProp.call(to, key) && key !== except)
          __defProp(to, key, { get: () => from[key], enumerable: !(desc = __getOwnPropDesc(from, key)) || desc.enumerable });
    }
    return to;
  };
  var __toCommonJS = (mod) => __copyProps(__defProp({}, "__esModule", { value: true }), mod);

  // plugins/auto-retry/src/index.ts
  var index_exports = {};
  __export(index_exports, {
    default: () => index_default
  });

  // firefly-sdk-ns:@firefly/plugin-sdk
  function definePlugin(plugin) {
    return plugin;
  }

  // plugins/auto-retry/src/index.ts
  var DEFAULT_RETRY_STATUSES = [429, 502, 503, 504, 529];
  var TRANSIENT_CONNECT_CODES = /* @__PURE__ */ new Set([
    "ECONNRESET",
    "ECONNREFUSED",
    "ETIMEDOUT",
    "EAI_AGAIN",
    "ENETUNREACH",
    "EHOSTUNREACH",
    "UPSTREAM_CONNECT_ERROR",
    "UPSTREAM_CONNECT_TIMEOUT"
  ]);
  var RETRYABLE_ERROR_CODES = /* @__PURE__ */ new Set([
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
    "resource_exhausted"
  ]);
  var RATE_LIMIT_ERROR_CODES = /* @__PURE__ */ new Set([
    "429",
    "rate_limit",
    "rate_limit_error",
    "rate_limit_exceeded",
    "too_many_requests",
    "session_concurrency_limit",
    "resource_exhausted"
  ]);
  var BUILTIN_MESSAGE_PATTERNS = [
    "rate limit exceeded",
    "token rate limit",
    "too many requests",
    "currently experiencing high demand",
    "overloaded",
    "concurrent session limit",
    "channel concurrent",
    "temporarily unavailable"
  ];
  var RATE_LIMIT_MESSAGE_PATTERNS = [
    "rate limit exceeded",
    "token rate limit",
    "too many requests",
    "concurrent session limit",
    "channel concurrent"
  ];
  var RATE_LIMIT_KIND_LABELS = {
    quota: "配额限制",
    concurrency: "并发限制",
    tokens: "Token 限流",
    requests: "请求限流",
    unknown: "触发限流"
  };
  function isRecord(value) {
    return value !== null && typeof value === "object" && !Array.isArray(value);
  }
  function toFiniteNonNegInt(value, fallback) {
    if (typeof value === "number" && Number.isFinite(value) && value >= 0) {
      return Math.floor(value);
    }
    return fallback;
  }
  function normalizeConfig(raw) {
    const cfg = raw ?? {};
    const retryStatuses = Array.isArray(cfg.retryStatuses) ? cfg.retryStatuses.filter(
      (s) => typeof s === "number" && Number.isInteger(s) && s >= 100 && s <= 599
    ) : DEFAULT_RETRY_STATUSES;
    const customErrorPatterns = Array.isArray(cfg.customErrorPatterns) ? cfg.customErrorPatterns.filter((p) => typeof p === "string" && p.trim().length > 0) : [];
    const backoffMode = cfg.backoffMode === "exponential" ? "exponential" : "fixed";
    const baseDelayMs = toFiniteNonNegInt(cfg.baseDelayMs, 3e3);
    const backoffMultiplier = typeof cfg.backoffMultiplier === "number" && Number.isFinite(cfg.backoffMultiplier) && cfg.backoffMultiplier >= 1 ? cfg.backoffMultiplier : 2;
    const maxDelayMs = toFiniteNonNegInt(cfg.maxDelayMs, 3e4);
    const jitter = cfg.jitter === true;
    const respectRetryAfter = cfg.respectRetryAfter !== false;
    let maxRetries = null;
    if (cfg.maxRetries === null || cfg.maxRetries === void 0) {
      maxRetries = null;
    } else if (typeof cfg.maxRetries === "number" && Number.isFinite(cfg.maxRetries)) {
      maxRetries = Math.max(0, Math.floor(cfg.maxRetries));
    }
    const maxConnectionRetries = toFiniteNonNegInt(cfg.maxConnectionRetries, 2);
    const heartbeatIntervalMs = toFiniteNonNegInt(cfg.heartbeatIntervalMs, 15e3);
    const upstreamIdleTimeoutMs = toFiniteNonNegInt(cfg.upstreamIdleTimeoutMs, 3e5);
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
      upstreamIdleTimeoutMs
    };
  }
  function collectErrorFromObject(obj, codes, messages, meta) {
    if (!isRecord(obj)) {
      return;
    }
    const pushCode = (val, kind) => {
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
    const pushMessage = (val) => {
      if (typeof val === "string" && val.trim().length > 0) {
        messages.push(val);
      }
    };
    const inspectErrorNode = (node) => {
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
  function extractErrorSignals(attempt) {
    const codes = [];
    const messages = [];
    const meta = {};
    if (attempt.sseEvent) {
      if (attempt.sseEvent.json !== null && attempt.sseEvent.json !== void 0) {
        collectErrorFromObject(attempt.sseEvent.json, codes, messages, meta);
      }
      if (attempt.sseEvent.data) {
        messages.push(attempt.sseEvent.data);
      }
    }
    if (attempt.bodyJson !== null && attempt.bodyJson !== void 0) {
      collectErrorFromObject(attempt.bodyJson, codes, messages, meta);
    }
    if (attempt.bodyText) {
      messages.push(attempt.bodyText);
    }
    const searchableText = messages.join("\n");
    const classificationPayload = attempt.sseEvent?.json ?? attempt.bodyJson ?? searchableText;
    return {
      codes,
      searchableText,
      primaryCode: meta.primaryCode,
      primaryType: meta.primaryType,
      classificationPayload
    };
  }
  function computeDelayMs(cfg, priorRetries, headers, ctx) {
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
      const factor = 0.8 + Math.random() * 0.4;
      delay = delay * factor;
    }
    return Math.max(0, Math.round(delay));
  }
  function formatWaitDuration(delayMs) {
    if (delayMs > 0 && delayMs < 1e3 && delayMs % 100 !== 0) {
      return `${delayMs}ms`;
    }
    return `${(delayMs / 1e3).toFixed(1)}s`;
  }
  function formatRetryMessage(nextRetries, delayMs, detail) {
    return `第 ${nextRetries} 次重试 · ${formatWaitDuration(delayMs)} 后重试（${detail}）`;
  }
  function matchesCustomPattern(patterns, text, ctx) {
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
          error: err instanceof Error ? err.message : String(err)
        });
      }
    }
    return false;
  }
  function isTransientConnectFailure(attempt) {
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
    return attempt.isPreConnect;
  }
  var index_default = definePlugin({
    classifyAttempt(attempt, ctx) {
      if (attempt.outputCommitted || attempt.hasResponseOutput) {
        return {
          action: "fail",
          stopReason: attempt.outputCommitted ? "after_output" : "response_output"
        };
      }
      const cfg = normalizeConfig(ctx.config);
      if (cfg.maxRetries === 0) {
        return {
          action: "fail",
          stopReason: "disabled"
        };
      }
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
            errorType: "connect_error"
          };
        }
        const priorConnectRetries = ctx.request.bucketRetries.connect ?? 0;
        if (priorConnectRetries >= cfg.maxConnectionRetries) {
          return {
            action: "fail",
            stopReason: "max_connection_retries_exceeded",
            errorCode: connectCode,
            errorType: "connect_error"
          };
        }
        if (cfg.maxRetries !== null && ctx.request.totalRetries >= cfg.maxRetries) {
          return {
            action: "fail",
            stopReason: "max_retries_exceeded",
            errorCode: connectCode,
            errorType: "connect_error"
          };
        }
        const delayMs2 = computeDelayMs(cfg, priorConnectRetries, null, ctx);
        const nextRetries2 = ctx.request.totalRetries + 1;
        const message2 = formatRetryMessage(
          nextRetries2,
          delayMs2,
          `连接异常 · ${connectCode}`
        );
        ctx.state.report({
          phase: "retrying",
          attempt: ctx.request.attempt,
          retries: nextRetries2,
          retryInMs: delayMs2,
          reason: "upstream_connect_error",
          message: message2
        });
        const decision2 = {
          action: "retry",
          bucket: "connect",
          delayMs: delayMs2,
          maxBucketRetries: cfg.maxConnectionRetries,
          reason: "upstream_connect_error",
          message: message2,
          heartbeatIntervalMs: cfg.heartbeatIntervalMs,
          upstreamIdleTimeoutMs: cfg.upstreamIdleTimeoutMs
        };
        if (cfg.maxRetries !== null) {
          decision2.maxTotalRetries = cfg.maxRetries;
        }
        return decision2;
      }
      if (attempt.stage !== "response_body" && attempt.stage !== "headers" && attempt.stage !== "sse_probe") {
        return { action: "pass" };
      }
      const signals = extractErrorSignals(attempt);
      const searchableLower = signals.searchableText.toLowerCase();
      const statusMatched = attempt.status !== null && cfg.retryStatuses.includes(attempt.status);
      const codeMatched = signals.codes.some((c) => RETRYABLE_ERROR_CODES.has(c));
      const messageMatched = BUILTIN_MESSAGE_PATTERNS.some(
        (p) => searchableLower.includes(p)
      );
      const customMatched = matchesCustomPattern(
        cfg.customErrorPatterns,
        signals.searchableText,
        ctx
      );
      if (!statusMatched && !codeMatched && !messageMatched && !customMatched) {
        return { action: "pass" };
      }
      const isRateLimit = attempt.status === 429 || signals.codes.some((c) => RATE_LIMIT_ERROR_CODES.has(c)) || RATE_LIMIT_MESSAGE_PATTERNS.some((p) => searchableLower.includes(p));
      let rateLimitKind;
      if (isRateLimit) {
        rateLimitKind = ctx.protocols.classifyRateLimitKind(
          signals.classificationPayload
        );
      }
      const isOverloaded = attempt.status === 529 || signals.codes.includes("overloaded") || signals.codes.includes("overloaded_error") || searchableLower.includes("overloaded") || searchableLower.includes("currently experiencing high demand");
      let reason;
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
      if (cfg.maxRetries !== null && ctx.request.totalRetries >= cfg.maxRetries) {
        const failDecision = {
          action: "fail",
          stopReason: "max_retries_exceeded"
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
      const statusLabel = attempt.stage === "sse_probe" ? "SSE 错误" : attempt.status !== null ? String(attempt.status) : "上游错误";
      let detail;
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
        ...rateLimitKind ? { rateLimitKind } : {},
        message
      });
      const decision = {
        action: "retry",
        bucket: "temporary",
        delayMs,
        reason,
        message,
        heartbeatIntervalMs: cfg.heartbeatIntervalMs,
        upstreamIdleTimeoutMs: cfg.upstreamIdleTimeoutMs
      };
      if (cfg.maxRetries !== null) {
        decision.maxTotalRetries = cfg.maxRetries;
      }
      if (rateLimitKind) {
        decision.rateLimitKind = rateLimitKind;
      }
      return decision;
    }
  });
  return __toCommonJS(index_exports);
})();
if (typeof __fireflyPlugin !== 'undefined' && __fireflyPlugin && __fireflyPlugin.default) { globalThis.__fireflyPlugin = __fireflyPlugin.default; } else if (typeof __fireflyPlugin !== 'undefined') { globalThis.__fireflyPlugin = __fireflyPlugin; }
