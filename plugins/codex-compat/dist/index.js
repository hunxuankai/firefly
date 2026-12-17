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

  // plugins/codex-compat/src/index.ts
  var index_exports = {};
  __export(index_exports, {
    default: () => index_default
  });

  // firefly-sdk-ns:@firefly/plugin-sdk
  function definePlugin(plugin) {
    return plugin;
  }

  // plugins/codex-compat/src/index.ts
  var DEFAULT_SESSION_INDEX_PATH = "~/.codex/session_index.jsonl";
  var SESSION_CACHE_TTL_MS = 1e3;
  var MAX_SESSION_CACHE_PATHS = 32;
  var MAX_REQUEST_SCRATCH_ENTRIES = 256;
  var FAILURE_EVENTS = /* @__PURE__ */ new Set(["error", "response.failed", "response.incomplete"]);
  var TERMINAL_RESPONSE_EVENT_TYPES = /* @__PURE__ */ new Set([
    "response.completed",
    "response.failed",
    "response.incomplete"
  ]);
  var NON_RETRYABLE_ENCRYPTED_STATUSES = /* @__PURE__ */ new Set([401, 403, 407]);
  var RESPONSES_ROUTE_RE = /^\/(?:v1\/)?responses(?:\/|$)/;
  var RESPONSES_CREATE_ROUTE_RE = /^\/(?:v1\/)?responses\/?$/;
  var INPUT_ITEM_PATH_RE = /^input(?:\[(\d+)\]|\.(\d+))(?:\.encrypted_content)?$/;
  var SAFE_ERROR_PARAM_RE = /^input(?:\[\d{1,9}\]|\.\d{1,9})(?:\.encrypted_content)?$/;
  var SAFE_REQUEST_ID_RE = /^[\w.:-]{8,128}$/;
  var REQUEST_ID_IN_MESSAGE_RE = /\brequest[ _-]id\s*:\s*([\w.:-]{8,128})(?=[\s)]|$)/i;
  var SESSION_UUID_RE = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i;
  var ENCRYPTED_CONTENT_FAILURE_RE = /\bencrypted[ _-]content\b[^;\n]*?\b(?:could not|cannot|can't)\s+be\s+(?:verified|decrypted)\b/i;
  var ENCRYPTED_VERIFICATION_FAILURE_RE = /\b(?:could not|cannot|can't|unable to|failed to)\s+(?:verify|decrypt)\s+(?:the\s+)?encrypted[ _-]content\b|\binvalid\s+encrypted[ _-]content\b|\bencrypted[ _-]content\s+(?:verification|decryption)\s+failed\b/i;
  var INVALID_PARAM_MESSAGE_RE = /^invalid (?:value|encrypted[ _-]content)(?:[.:]|$)/i;
  var ANSI_OSC_RE = /\u001b\][^\u0007\u001b]*(?:\u0007|\u001b\\)/g;
  var ANSI_DCS_ETC_RE = /\u001b[PX^_][^\u001b]*\u001b\\/g;
  var ANSI_CSI_RE = /\u001b\[[0-?]*[ -/]*[@-~]/g;
  var C1_CSI_RE = /\u009b[0-?]*[ -/]*[@-~]/g;
  var ANSI_ESC_TWO_RE = /\u001b[@-Z\\-_]/g;
  var CONTROL_AND_BIDI_RE = /[\u0000-\u001f\u007f-\u009f\u{202a}-\u{202e}\u{2066}-\u{2069}]/gu;
  var sessionTitleCache = /* @__PURE__ */ new Map();
  var requestDiagnosticsScratch = /* @__PURE__ */ new Map();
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
    let maxRetries = null;
    if (cfg.maxRetries === null || cfg.maxRetries === void 0) {
      maxRetries = null;
    } else if (typeof cfg.maxRetries === "number" && Number.isFinite(cfg.maxRetries)) {
      maxRetries = Math.max(0, Math.floor(cfg.maxRetries));
    }
    const sessionIndexPath = typeof cfg.sessionIndexPath === "string" && cfg.sessionIndexPath.trim().length > 0 ? cfg.sessionIndexPath.trim() : DEFAULT_SESSION_INDEX_PATH;
    return {
      rewriteResponsesPath: cfg.rewriteResponsesPath !== false,
      maxEncryptedContentRetries: toFiniteNonNegInt(cfg.maxEncryptedContentRetries, 2),
      retryDelayMs: toFiniteNonNegInt(cfg.retryDelayMs, 3e3),
      maxRetries,
      heartbeatIntervalMs: toFiniteNonNegInt(cfg.heartbeatIntervalMs, 15e3),
      upstreamIdleTimeoutMs: toFiniteNonNegInt(cfg.upstreamIdleTimeoutMs, 3e5),
      rejectHtmlOn200: cfg.rejectHtmlOn200 !== false,
      normalizeNumericErrorCode: cfg.normalizeNumericErrorCode !== false,
      convertSseErrorsToResponseFailed: cfg.convertSseErrorsToResponseFailed !== false,
      resolveSessionTitles: cfg.resolveSessionTitles !== false,
      sessionIndexPath
    };
  }
  function normalizePathOnly(path) {
    const idx = path.search(/[?#]/);
    return idx === -1 ? path : path.slice(0, idx);
  }
  function isResponsesRoute(path) {
    return RESPONSES_ROUTE_RE.test(normalizePathOnly(path));
  }
  function isResponsesCreateRoute(path) {
    return RESPONSES_CREATE_ROUTE_RE.test(normalizePathOnly(path));
  }
  function extractMediaType(contentType) {
    if (typeof contentType !== "string") return "";
    return contentType.split(";", 1)[0].trim().toLowerCase();
  }
  function safeSessionId(value) {
    return typeof value === "string" && SESSION_UUID_RE.test(value) ? value.toLowerCase() : void 0;
  }
  function safeRequestId(value) {
    return typeof value === "string" && SAFE_REQUEST_ID_RE.test(value) ? value : void 0;
  }
  function safeErrorParam(value) {
    return typeof value === "string" && SAFE_ERROR_PARAM_RE.test(value) ? value : void 0;
  }
  function sanitizeSessionTitle(value, ctx) {
    if (typeof value !== "string") return void 0;
    const stripped = value.replace(ANSI_OSC_RE, "").replace(ANSI_DCS_ETC_RE, "").replace(ANSI_CSI_RE, "").replace(C1_CSI_RE, "").replace(ANSI_ESC_TWO_RE, "").replace(CONTROL_AND_BIDI_RE, " ").replace(/\s+/g, " ").trim();
    const base = ctx.utils.sanitizeText(stripped);
    if (!base) return void 0;
    const chars = Array.from(base);
    return chars.length > 200 ? `${chars.slice(0, 199).join("")}…` : base;
  }
  function getHeaderCaseInsensitive(headers, name) {
    if (!headers) return void 0;
    const direct = headers[name];
    if (typeof direct === "string") return direct;
    const lower = name.toLowerCase();
    for (const key of Object.keys(headers)) {
      if (key.toLowerCase() === lower) {
        const val = headers[key];
        if (typeof val === "string") return val;
      }
    }
    return void 0;
  }
  function recordScratchDiagnostics(requestId, patch) {
    if (!patch.upstreamRequestId && !patch.errorParam) return;
    if (!requestDiagnosticsScratch.has(requestId) && requestDiagnosticsScratch.size >= MAX_REQUEST_SCRATCH_ENTRIES) {
      const oldest = requestDiagnosticsScratch.keys().next().value;
      if (oldest !== void 0) {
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
  function extractErrorDiagnosticsFromEnvelope(error) {
    const msg = error && typeof error.message === "string" ? error.message : "";
    const upstreamRequestId = msg ? safeRequestId(REQUEST_ID_IN_MESSAGE_RE.exec(msg)?.[1]) : void 0;
    const errorParam = error ? safeErrorParam(error.param) : void 0;
    return {
      ...upstreamRequestId ? { upstreamRequestId } : {},
      ...errorParam ? { errorParam } : {}
    };
  }
  function encryptedContentFailure(payload, eventType = "") {
    if (!isRecord(payload)) return null;
    const type = eventType || (typeof payload.type === "string" ? payload.type : "");
    if (type && !FAILURE_EVENTS.has(type)) return null;
    if (typeof payload.status === "string" && payload.status.length > 0 && payload.status !== "failed" && payload.status !== "incomplete") {
      return null;
    }
    const responseObj = isRecord(payload.response) ? payload.response : null;
    const error = (isRecord(payload.error) ? payload.error : null) ?? (responseObj && isRecord(responseObj.error) ? responseObj.error : null) ?? (type === "error" ? payload : null);
    if (!error) return null;
    if (error.code === "invalid_encrypted_content" || error.type === "invalid_encrypted_content") {
      return error;
    }
    const message = typeof error.message === "string" ? error.message : "";
    if (ENCRYPTED_CONTENT_FAILURE_RE.test(message) || ENCRYPTED_VERIFICATION_FAILURE_RE.test(message)) {
      return error;
    }
    if (typeof error.param === "string" && INPUT_ITEM_PATH_RE.test(error.param) && error.param.endsWith(".encrypted_content") && INVALID_PARAM_MESSAGE_RE.test(message.trim())) {
      return error;
    }
    return null;
  }
  function payloadHasResponseOutput(payload) {
    if (!isRecord(payload)) return false;
    if (Array.isArray(payload.output) && payload.output.length > 0) return true;
    if (isRecord(payload.response) && Array.isArray(payload.response.output) && payload.response.output.length > 0) {
      return true;
    }
    return false;
  }
  function inspectBufferedSseForEncryptedFailure(bodyText) {
    const frames = bodyText.split(/\r?\n\r?\n/);
    let foundError = null;
    let foundPayload = null;
    let hasOutput = false;
    for (const rawFrame of frames) {
      if (!rawFrame.trim()) continue;
      let eventType = "";
      const dataLines = [];
      for (const line of rawFrame.split(/\r\n|\r|\n/)) {
        if (line.startsWith("event:")) {
          eventType = line.slice(6).trim();
        } else if (line.startsWith("data:")) {
          dataLines.push(line.slice(5).replace(/^ /, ""));
        }
      }
      const data = dataLines.join("\n");
      if (!data) continue;
      let parsed;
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
        if (item && (Array.isArray(item.content) && item.content.length > 0 || Array.isArray(item.summary) && item.summary.length > 0 || typeof item.encrypted_content === "string" && item.encrypted_content.length > 0) || part && (typeof part.text === "string" && part.text.length > 0 || typeof part.refusal === "string" && part.refusal.length > 0) || typeof parsed.delta === "string" && parsed.delta.length > 0) {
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
  function extractBufferedSseError(bodyText) {
    const frames = bodyText.split(/\r?\n\r?\n/);
    let fallback = null;
    for (const rawFrame of frames) {
      if (!rawFrame.trim()) continue;
      let eventType = "";
      const dataLines = [];
      for (const line of rawFrame.split(/\r\n|\r|\n/)) {
        if (line.startsWith("event:")) {
          eventType = line.slice(6).trim();
        } else if (line.startsWith("data:")) {
          dataLines.push(line.slice(5).replace(/^ /, ""));
        }
      }
      const data = dataLines.join("\n").trim();
      if (!data || data === "[DONE]") continue;
      let parsed = null;
      try {
        parsed = JSON.parse(data);
      } catch {
        parsed = null;
      }
      if (isRecord(parsed)) {
        const responseObj = isRecord(parsed.response) ? parsed.response : null;
        const effectiveType = eventType || (typeof parsed.type === "string" ? parsed.type : "");
        const hasExplicitError = parsed.error !== void 0 && parsed.error !== null || responseObj !== null && responseObj.error !== void 0 && responseObj.error !== null || FAILURE_EVENTS.has(effectiveType);
        if (hasExplicitError) {
          const rawErr = (parsed.error !== void 0 && parsed.error !== null ? parsed.error : null) ?? (responseObj && responseObj.error !== void 0 && responseObj.error !== null ? responseObj.error : null) ?? parsed;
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
  function stripTopLevelErrorType(err) {
    if (!isRecord(err)) return err;
    if (err.type !== "error") return err;
    const copy = { ...err };
    delete copy.type;
    return copy;
  }
  function normalizeEnvelopeNumericCodes(obj) {
    let changed = false;
    const copy = { ...obj };
    if (isRecord(copy.response)) {
      const respCopy = { ...copy.response };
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
  function buildTerminalEventFromEnvelope(payload, normalizeNumericErrorCode) {
    const type = typeof payload.type === "string" ? payload.type : "";
    if (TERMINAL_RESPONSE_EVENT_TYPES.has(type) && isRecord(payload.response)) {
      const out = normalizeNumericErrorCode ? normalizeEnvelopeNumericCodes(payload).normalized : payload;
      return {
        event: type,
        data: JSON.stringify(out)
      };
    }
    return null;
  }
  async function resolveSessionTitle(sessionId, indexPath, ctx) {
    const now = ctx.utils.nowMs();
    let entry = sessionTitleCache.get(indexPath);
    if (!entry || now >= entry.nextRefreshAt) {
      const updated = /* @__PURE__ */ new Map();
      try {
        const contents = await ctx.fs.readText(indexPath);
        const cleaned = contents.replace(/^\u{FEFF}/u, "");
        for (const line of cleaned.split(/\r?\n/)) {
          if (!line.trim()) continue;
          let parsed;
          try {
            parsed = JSON.parse(line);
          } catch {
            continue;
          }
          if (!isRecord(parsed)) continue;
          const id = safeSessionId(parsed.id);
          if (!id || typeof parsed.thread_name !== "string") continue;
          const title = sanitizeSessionTitle(parsed.thread_name, ctx);
          if (title) {
            updated.set(id, title);
          } else {
            updated.delete(id);
          }
        }
      } catch {
      }
      if (!sessionTitleCache.has(indexPath) && sessionTitleCache.size >= MAX_SESSION_CACHE_PATHS) {
        sessionTitleCache.clear();
      }
      entry = {
        titles: updated,
        nextRefreshAt: now + SESSION_CACHE_TTL_MS
      };
      sessionTitleCache.set(indexPath, entry);
    }
    return entry.titles.get(sessionId);
  }
  var index_default = definePlugin({
    onRequest(req, ctx) {
      const cfg = normalizeConfig(ctx.config);
      if (cfg.rewriteResponsesPath && (req.path === "/responses" || req.path.startsWith("/responses/"))) {
        return {
          action: "rewrite",
          path: `/v1${req.path}`
        };
      }
      return { action: "pass" };
    },
    classifyAttempt(attempt, ctx) {
      if (attempt.stage !== "response_body" && attempt.stage !== "sse_probe") {
        return { action: "pass" };
      }
      let payload = null;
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
      if (!matchedError && !attempt.sseEvent && attempt.bodyText) {
        const mediaType = extractMediaType(
          getHeaderCaseInsensitive(attempt.headers, "content-type")
        );
        if (mediaType === "text/event-stream" || attempt.bodyText.includes("event:") || attempt.bodyText.includes("data:")) {
          const sseCheck = inspectBufferedSseForEncryptedFailure(attempt.bodyText);
          if (sseCheck.error) {
            matchedError = sseCheck.error;
            payload = sseCheck.payload;
            bufferedHasOutput = sseCheck.hasOutput;
          }
        }
      }
      if (!matchedError) {
        return { action: "pass" };
      }
      recordScratchDiagnostics(
        ctx.request.requestId,
        extractErrorDiagnosticsFromEnvelope(matchedError)
      );
      const cfg = normalizeConfig(ctx.config);
      if (ctx.request.method.toUpperCase() !== "POST" || !isResponsesCreateRoute(ctx.request.path)) {
        return {
          action: "fail",
          stopReason: "unsupported_route",
          errorCode: "invalid_encrypted_content"
        };
      }
      if (attempt.status !== null && NON_RETRYABLE_ENCRYPTED_STATUSES.has(attempt.status)) {
        return {
          action: "fail",
          stopReason: "http_status",
          errorCode: "invalid_encrypted_content"
        };
      }
      if (attempt.outputCommitted) {
        return {
          action: "fail",
          stopReason: "after_output",
          errorCode: "invalid_encrypted_content"
        };
      }
      if (attempt.hasResponseOutput || bufferedHasOutput || payloadHasResponseOutput(payload)) {
        return {
          action: "fail",
          stopReason: "response_output",
          errorCode: "invalid_encrypted_content"
        };
      }
      if (cfg.maxEncryptedContentRetries <= 0) {
        return {
          action: "fail",
          stopReason: "disabled",
          errorCode: "invalid_encrypted_content"
        };
      }
      if (cfg.maxRetries === 0 || cfg.maxRetries !== null && ctx.request.totalRetries >= cfg.maxRetries) {
        return {
          action: "fail",
          stopReason: "total_retry_limit",
          errorCode: "invalid_encrypted_content"
        };
      }
      const prior = ctx.request.bucketRetries.encrypted_content ?? 0;
      if (prior >= cfg.maxEncryptedContentRetries) {
        return {
          action: "fail",
          stopReason: "retry_limit",
          errorCode: "invalid_encrypted_content"
        };
      }
      const parsedRetryAfter = ctx.protocols.parseRetryAfter(attempt.headers);
      const delayMs = parsedRetryAfter !== null && Number.isFinite(parsedRetryAfter) && parsedRetryAfter > 0 ? Math.round(parsedRetryAfter) : cfg.retryDelayMs;
      const nextBucketRetry = prior + 1;
      const nextTotalRetries = ctx.request.totalRetries + 1;
      const message = `加密内容原样重试 #${nextBucketRetry}/${cfg.maxEncryptedContentRetries}（上下文完整保留）`;
      ctx.state.report({
        phase: "retrying",
        attempt: ctx.request.attempt,
        retries: nextTotalRetries,
        retryInMs: delayMs,
        reason: "encrypted_content",
        message
      });
      const decision = {
        action: "retry",
        bucket: "encrypted_content",
        delayMs,
        maxBucketRetries: cfg.maxEncryptedContentRetries,
        reason: "encrypted_content",
        message,
        heartbeatIntervalMs: cfg.heartbeatIntervalMs,
        upstreamIdleTimeoutMs: cfg.upstreamIdleTimeoutMs
      };
      if (cfg.maxRetries !== null) {
        decision.maxTotalRetries = cfg.maxRetries;
      }
      return decision;
    },
    onResponseHeaders(res, ctx) {
      const cfg = normalizeConfig(ctx.config);
      if (cfg.rejectHtmlOn200 && res.status >= 200 && res.status < 300 && res.status !== 204 && ctx.request.method.toUpperCase() !== "HEAD" && isResponsesRoute(ctx.request.path)) {
        const mediaType = extractMediaType(
          getHeaderCaseInsensitive(res.headers, "content-type")
        );
        if (mediaType === "text/html" || mediaType === "application/xhtml+xml") {
          return {
            action: "protocol_error",
            status: 502,
            code: "upstream_protocol_error",
            message: `Upstream returned HTML instead of a Responses API payload (HTTP ${res.status})`
          };
        }
      }
      return { action: "pass" };
    },
    onSseEvent(event, ctx) {
      if (!isResponsesRoute(ctx.request.path)) {
        return { action: "pass" };
      }
      const cfg = normalizeConfig(ctx.config);
      const payload = isRecord(event.json) ? event.json : null;
      const responseObj = payload && isRecord(payload.response) ? payload.response : null;
      const eventType = event.eventType ?? event.event ?? "";
      if (payload) {
        const errObj = (isRecord(payload.error) ? payload.error : null) ?? (responseObj && isRecord(responseObj.error) ? responseObj.error : null);
        if (errObj) {
          recordScratchDiagnostics(
            ctx.request.requestId,
            extractErrorDiagnosticsFromEnvelope(errObj)
          );
        }
      }
      if (cfg.convertSseErrorsToResponseFailed) {
        const isSseErrorEvent = eventType === "error" || !eventType && payload !== null && payload.type === "error" || !eventType && payload !== null && payload.error !== void 0 && payload.error !== null && !payload.type;
        if (isSseErrorEvent) {
          const rawErr = (payload && payload.error !== void 0 && payload.error !== null ? payload.error : null) ?? (responseObj && responseObj.error !== void 0 && responseObj.error !== null ? responseObj.error : null) ?? payload ?? event.data;
          const failedEvent = ctx.protocols.openai.responses.failedSseEvent(
            stripTopLevelErrorType(rawErr),
            responseObj
          );
          return {
            action: "replace",
            events: [failedEvent]
          };
        }
      }
      if (cfg.normalizeNumericErrorCode && payload) {
        const effectiveType = eventType || (typeof payload.type === "string" ? payload.type : "");
        if (effectiveType === "response.failed" || effectiveType === "response.incomplete") {
          const { changed, normalized } = normalizeEnvelopeNumericCodes(payload);
          if (changed) {
            return {
              action: "replace",
              events: [
                {
                  event: eventType || effectiveType,
                  data: JSON.stringify(normalized)
                }
              ]
            };
          }
        }
      }
      return { action: "pass" };
    },
    onResponseBody(res, ctx) {
      const cfg = normalizeConfig(ctx.config);
      let parsed = res.bodyJson ?? null;
      if (parsed === null && res.bodyText) {
        try {
          parsed = JSON.parse(res.bodyText);
        } catch {
          parsed = null;
        }
      }
      if (isRecord(parsed)) {
        const responseObj = isRecord(parsed.response) ? parsed.response : null;
        const errObj = (isRecord(parsed.error) ? parsed.error : null) ?? (responseObj && isRecord(responseObj.error) ? responseObj.error : null);
        if (errObj) {
          recordScratchDiagnostics(
            ctx.request.requestId,
            extractErrorDiagnosticsFromEnvelope(errObj)
          );
        }
      }
      if (res.heartbeatOpened && isResponsesRoute(ctx.request.path)) {
        if (isRecord(parsed)) {
          const alreadyEnvelope = buildTerminalEventFromEnvelope(
            parsed,
            cfg.normalizeNumericErrorCode
          );
          if (alreadyEnvelope) {
            return {
              action: "sse_events",
              events: [alreadyEnvelope]
            };
          }
          const terminalEvt = ctx.protocols.openai.responses.terminalResponseEvent(parsed);
          if (terminalEvt) {
            return {
              action: "sse_events",
              events: [terminalEvt]
            };
          }
          const responseObj = isRecord(parsed.response) ? parsed.response : null;
          if (res.status >= 400 || parsed.error !== void 0 && parsed.error !== null || responseObj !== null && responseObj.error !== void 0 && responseObj.error !== null) {
            const errVal = (parsed.error !== void 0 && parsed.error !== null ? parsed.error : null) ?? (responseObj && responseObj.error !== void 0 && responseObj.error !== null ? responseObj.error : null) ?? parsed;
            const failedEvt = ctx.protocols.openai.responses.failedSseEvent(
              stripTopLevelErrorType(errVal),
              responseObj
            );
            return {
              action: "sse_events",
              events: [failedEvt]
            };
          }
        } else if (res.status >= 400) {
          const mediaType = extractMediaType(res.contentType);
          if (parsed === null && res.bodyText && (mediaType === "text/event-stream" || /(?:^|\r?\n)data:/.test(res.bodyText))) {
            const sseError = extractBufferedSseError(res.bodyText);
            if (sseError) {
              if (isRecord(sseError.error)) {
                recordScratchDiagnostics(
                  ctx.request.requestId,
                  extractErrorDiagnosticsFromEnvelope(sseError.error)
                );
              }
              const failedEvt2 = ctx.protocols.openai.responses.failedSseEvent(
                stripTopLevelErrorType(sseError.error),
                sseError.response
              );
              return {
                action: "sse_events",
                events: [failedEvt2]
              };
            }
          }
          const failedEvt = ctx.protocols.openai.responses.failedSseEvent(
            res.bodyText.trim().length > 0 ? res.bodyText : `The upstream returned HTTP ${res.status}.`,
            null
          );
          return {
            action: "sse_events",
            events: [failedEvt]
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
              bodyText: normalized
            };
          }
        }
      }
      return { action: "pass" };
    },
    async onEnrichDiagnostics(diag, ctx) {
      const cfg = normalizeConfig(ctx.config);
      const extra = {};
      const result = {};
      let sessionId;
      for (const source of ["thread-id", "session-id", "session_id"]) {
        const candidate = safeSessionId(
          getHeaderCaseInsensitive(diag.requestHeaders, source)
        );
        if (candidate) {
          sessionId = candidate;
          result.sessionId = candidate;
          extra.sessionIdSource = source;
          break;
        }
      }
      if (sessionId && cfg.resolveSessionTitles) {
        const title = await resolveSessionTitle(sessionId, cfg.sessionIndexPath, ctx);
        if (title) {
          result.sessionTitle = title;
          extra.sessionTitleSource = "session_index";
        }
      }
      if (isRecord(diag.requestBodyJson) && Array.isArray(diag.requestBodyJson.input)) {
        const input = diag.requestBodyJson.input;
        const hasEncrypted = (item) => isRecord(item) && typeof item.encrypted_content === "string" && item.encrypted_content.length > 0;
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
          hasPreviousResponseId: typeof diag.requestBodyJson.previous_response_id === "string" && diag.requestBodyJson.previous_response_id.length > 0
        };
      }
      const scratch = requestDiagnosticsScratch.get(ctx.request.requestId);
      requestDiagnosticsScratch.delete(ctx.request.requestId);
      const upstreamRequestId = safeRequestId(getHeaderCaseInsensitive(diag.responseHeaders, "x-request-id")) ?? safeRequestId(getHeaderCaseInsensitive(diag.responseHeaders, "request-id")) ?? scratch?.upstreamRequestId;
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
    }
  });
  return __toCommonJS(index_exports);
})();
if (typeof __fireflyPlugin !== 'undefined' && __fireflyPlugin && __fireflyPlugin.default) { globalThis.__fireflyPlugin = __fireflyPlugin.default; } else if (typeof __fireflyPlugin !== 'undefined') { globalThis.__fireflyPlugin = __fireflyPlugin; }
