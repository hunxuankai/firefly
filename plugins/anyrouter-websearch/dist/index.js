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

  // plugins/anyrouter-websearch/src/index.ts
  var index_exports = {};
  __export(index_exports, {
    default: () => index_default
  });

  // firefly-sdk-ns:@firefly/plugin-sdk
  function definePlugin(plugin) {
    return plugin;
  }

  // plugins/anyrouter-websearch/src/index.ts
  var DEFAULT_CONFIG = {
    geminiModel: "gemini-4-neon",
    disableThinking: true,
    resolveRedirects: true,
    redirectTimeoutMs: 3e3,
    maxRedirectConcurrency: 6,
    maxSearchRetries: 3,
    retryDelayMs: 2e3,
    searchTimeoutMs: 6e4
  };
  var RETRYABLE_STATUSES = /* @__PURE__ */ new Set([429, 502, 503, 504]);
  var MAX_RETRY_WAIT_MS = 6e4;
  var CLAUDE_SEARCH_PREFIX_RE = /^perform\s+a\s+web\s+search\s+for\s+the\s+query:\s*/i;
  function isRecord(value) {
    return value !== null && typeof value === "object" && !Array.isArray(value);
  }
  function clampInt(value, min, max, fallback) {
    if (typeof value !== "number" || !Number.isFinite(value)) {
      return fallback;
    }
    const rounded = Math.round(value);
    if (rounded < min) {
      return min;
    }
    if (rounded > max) {
      return max;
    }
    return rounded;
  }
  function normalizeConfig(raw) {
    const cfg = raw ?? {};
    const model = typeof cfg.geminiModel === "string" && cfg.geminiModel.trim().length > 0 ? cfg.geminiModel.trim() : DEFAULT_CONFIG.geminiModel;
    return {
      geminiModel: model,
      disableThinking: typeof cfg.disableThinking === "boolean" ? cfg.disableThinking : DEFAULT_CONFIG.disableThinking,
      resolveRedirects: typeof cfg.resolveRedirects === "boolean" ? cfg.resolveRedirects : DEFAULT_CONFIG.resolveRedirects,
      redirectTimeoutMs: clampInt(
        cfg.redirectTimeoutMs,
        500,
        15e3,
        DEFAULT_CONFIG.redirectTimeoutMs
      ),
      maxRedirectConcurrency: clampInt(
        cfg.maxRedirectConcurrency,
        1,
        16,
        DEFAULT_CONFIG.maxRedirectConcurrency
      ),
      maxSearchRetries: clampInt(
        cfg.maxSearchRetries,
        0,
        10,
        DEFAULT_CONFIG.maxSearchRetries
      ),
      retryDelayMs: clampInt(
        cfg.retryDelayMs,
        0,
        3e4,
        DEFAULT_CONFIG.retryDelayMs
      ),
      searchTimeoutMs: clampInt(
        cfg.searchTimeoutMs,
        5e3,
        12e4,
        DEFAULT_CONFIG.searchTimeoutMs
      )
    };
  }
  function parseRequestBody(req) {
    if (isRecord(req.bodyJson)) {
      return req.bodyJson;
    }
    if (!req.bodyIsCompressed && typeof req.bodyText === "string") {
      const trimmed = req.bodyText.trim();
      if (trimmed.startsWith("{")) {
        try {
          const parsed = JSON.parse(trimmed);
          if (isRecord(parsed)) {
            return parsed;
          }
        } catch {
          return null;
        }
      }
    }
    return null;
  }
  function findWebSearchTool(body) {
    const tools = body.tools;
    if (!Array.isArray(tools) || tools.length === 0) {
      return null;
    }
    for (let i = 0; i < tools.length; i++) {
      const tool = tools[i];
      if (isRecord(tool) && typeof tool.type === "string" && tool.type.startsWith("web_search_")) {
        return tool;
      }
    }
    return null;
  }
  function extractMessageText(content) {
    if (typeof content === "string") {
      return content;
    }
    if (!Array.isArray(content)) {
      return "";
    }
    const parts = [];
    for (let i = 0; i < content.length; i++) {
      const block = content[i];
      if (isRecord(block) && block.type === "text" && typeof block.text === "string" && block.text.length > 0) {
        parts.push(block.text);
      }
    }
    return parts.join("\n");
  }
  function extractQuery(body) {
    const messages = body.messages;
    if (!Array.isArray(messages)) {
      return "";
    }
    for (let i = messages.length - 1; i >= 0; i--) {
      const msg = messages[i];
      if (!isRecord(msg) || msg.role !== "user") {
        continue;
      }
      const raw = extractMessageText(msg.content).trim();
      if (raw.length > 0) {
        return raw.replace(CLAUDE_SEARCH_PREFIX_RE, "").trim();
      }
    }
    return "";
  }
  function normalizeDomainPattern(raw) {
    if (typeof raw !== "string") {
      return null;
    }
    let s = raw.trim().toLowerCase();
    if (!s) {
      return null;
    }
    s = s.replace(/^https?:\/\//, "");
    s = (s.split(/[/?#]/, 1)[0] ?? "").trim();
    s = (s.split(":", 1)[0] ?? "").trim();
    s = s.replace(/^\*+\./, "").replace(/^\.+/, "").replace(/\.+$/, "");
    return s.length > 0 ? s : null;
  }
  function extractDomainList(raw) {
    if (!Array.isArray(raw)) {
      return [];
    }
    const seen = /* @__PURE__ */ new Set();
    const out = [];
    for (let i = 0; i < raw.length; i++) {
      const normalized = normalizeDomainPattern(raw[i]);
      if (normalized && !seen.has(normalized)) {
        seen.add(normalized);
        out.push(normalized);
      }
    }
    return out;
  }
  function extractHostname(rawUrl) {
    const match = /^https?:\/\/([^/?#:@]+(?::[^/?#@]*)?@)?(\[[^\]]+\]|[^/?#:]+)/i.exec(
      rawUrl.trim()
    );
    if (!match || !match[2]) {
      return null;
    }
    return match[2].toLowerCase().replace(/\.+$/, "");
  }
  function extractOrigin(rawUrl) {
    const match = /^(https?:\/\/(?:\[[^\]]+\]|[^/?#]+))/i.exec(rawUrl.trim());
    return match && match[1] ? match[1] : null;
  }
  function matchesDomain(host, pattern) {
    return host === pattern || host.endsWith("." + pattern);
  }
  function domainAllowed(url, allowedDomains, blockedDomains) {
    if (allowedDomains.length === 0 && blockedDomains.length === 0) {
      return true;
    }
    const host = extractHostname(url);
    if (!host) {
      return allowedDomains.length === 0;
    }
    if (allowedDomains.length > 0) {
      let matched = false;
      for (let i = 0; i < allowedDomains.length; i++) {
        if (matchesDomain(host, allowedDomains[i])) {
          matched = true;
          break;
        }
      }
      if (!matched) {
        return false;
      }
    }
    for (let i = 0; i < blockedDomains.length; i++) {
      if (matchesDomain(host, blockedDomains[i])) {
        return false;
      }
    }
    return true;
  }
  function buildSearchPrompt(query, allowedDomains, blockedDomains) {
    const lines = [];
    const searchTerms = [];
    if (query.length > 0) {
      searchTerms.push(query);
    }
    if (allowedDomains.length > 0) {
      const siteExpr = allowedDomains.map((d) => "site:" + d).join(" OR ");
      searchTerms.push(
        allowedDomains.length > 1 ? "(" + siteExpr + ")" : siteExpr
      );
    }
    if (blockedDomains.length > 0) {
      searchTerms.push(blockedDomains.map((d) => "-site:" + d).join(" "));
    }
    lines.push(
      "Search the web using Google Search and provide a concise, accurate, factual summary with relevant details and sources."
    );
    lines.push("Query: " + searchTerms.join(" ").trim());
    if (allowedDomains.length > 0) {
      lines.push(
        "Restrict results to these domains only: " + allowedDomains.join(", ")
      );
    }
    if (blockedDomains.length > 0) {
      lines.push(
        "Exclude results from these domains: " + blockedDomains.join(", ")
      );
    }
    return lines.join("\n");
  }
  function buildGeminiAuthHeaders(reqHeaders) {
    const headers = {
      "content-type": "application/json"
    };
    const xApiKey = (reqHeaders["x-api-key"] ?? "").trim();
    const authorization = (reqHeaders["authorization"] ?? "").trim();
    if (xApiKey.length > 0) {
      headers["x-goog-api-key"] = xApiKey;
      headers["authorization"] = authorization.length > 0 ? authorization : "Bearer " + xApiKey;
    } else if (authorization.length > 0) {
      headers["authorization"] = authorization;
      const bearerMatch = /^bearer\s+(.+)$/i.exec(authorization);
      if (bearerMatch && bearerMatch[1] && bearerMatch[1].trim().length > 0) {
        headers["x-goog-api-key"] = bearerMatch[1].trim();
      }
    }
    return headers;
  }
  function isGroundingRedirectUrl(uri) {
    const trimmed = uri.trim();
    return trimmed.startsWith(
      "https://vertexaisearch.cloud.google.com/grounding-api-redirect/"
    ) || trimmed.includes("/grounding-api-redirect/");
  }
  function resolveLocationHeader(baseUrl, location) {
    const trimmed = location.trim();
    if (!trimmed) {
      return baseUrl;
    }
    if (/^https?:\/\//i.test(trimmed)) {
      return trimmed;
    }
    if (trimmed.startsWith("//")) {
      const scheme = baseUrl.toLowerCase().startsWith("http://") ? "http:" : "https:";
      return scheme + trimmed;
    }
    if (trimmed.startsWith("/")) {
      const origin = extractOrigin(baseUrl);
      if (origin) {
        return origin + trimmed;
      }
    }
    return baseUrl;
  }
  async function resolveSingleRedirect(uri, timeoutMs, ctx) {
    try {
      let res = await ctx.http.fetch({
        url: uri,
        method: "HEAD",
        useSiteBaseUrl: false,
        useSiteAuth: false,
        useSiteProxy: true,
        followRedirects: false,
        timeoutMs
      });
      if (res.status === 405) {
        res = await ctx.http.fetch({
          url: uri,
          method: "GET",
          useSiteBaseUrl: false,
          useSiteAuth: false,
          useSiteProxy: true,
          followRedirects: false,
          timeoutMs
        });
      }
      if (res.status >= 300 && res.status < 400) {
        const location = res.headers["location"];
        if (typeof location === "string" && location.trim().length > 0) {
          return resolveLocationHeader(uri, location);
        }
      }
    } catch {
    }
    return uri;
  }
  async function resolveRedirectMap(uris, concurrency, timeoutMs, ctx) {
    const resolved = /* @__PURE__ */ new Map();
    const uniqueRedirects = [];
    const seen = /* @__PURE__ */ new Set();
    for (let i = 0; i < uris.length; i++) {
      const uri = uris[i];
      if (isGroundingRedirectUrl(uri) && !seen.has(uri)) {
        seen.add(uri);
        uniqueRedirects.push(uri);
      }
    }
    if (uniqueRedirects.length === 0) {
      return resolved;
    }
    let nextIndex = 0;
    const workerCount = Math.min(concurrency, uniqueRedirects.length);
    const workers = [];
    for (let w = 0; w < workerCount; w++) {
      workers.push(
        (async () => {
          while (nextIndex < uniqueRedirects.length) {
            const current = uniqueRedirects[nextIndex];
            nextIndex++;
            const target = await resolveSingleRedirect(current, timeoutMs, ctx);
            resolved.set(current, target);
          }
        })()
      );
    }
    await Promise.all(workers);
    return resolved;
  }
  function isCancellationError(res) {
    return res.status === 0 && typeof res.error === "string" && res.error.toLowerCase().includes("cancel");
  }
  function extractUpstreamErrorMessage(res) {
    if (typeof res.error === "string" && res.error.trim().length > 0) {
      return res.error.trim();
    }
    const body = (res.bodyText ?? "").trim();
    if (body.startsWith("{")) {
      try {
        const parsed = JSON.parse(body);
        if (isRecord(parsed)) {
          if (isRecord(parsed.error) && typeof parsed.error.message === "string") {
            return parsed.error.message;
          }
          if (typeof parsed.message === "string") {
            return parsed.message;
          }
        }
      } catch {
      }
    }
    if (body.length > 0) {
      return body.slice(0, 300);
    }
    return "Gemini web search sub-request failed (HTTP " + res.status + ")";
  }
  function anthropicErrorTypeForStatus(status) {
    if (status === 400) {
      return "invalid_request_error";
    }
    if (status === 401) {
      return "authentication_error";
    }
    if (status === 403) {
      return "permission_error";
    }
    if (status === 404) {
      return "not_found_error";
    }
    if (status === 429) {
      return "rate_limit_error";
    }
    if (status === 529) {
      return "overloaded_error";
    }
    return "api_error";
  }
  function buildAnthropicErrorResponse(status, message) {
    const safeStatus = status >= 400 && status <= 599 ? status : 502;
    return {
      action: "respond",
      status: safeStatus,
      headers: { "content-type": "application/json; charset=utf-8" },
      body: JSON.stringify({
        type: "error",
        error: {
          type: anthropicErrorTypeForStatus(safeStatus),
          message
        }
      })
    };
  }
  var index_default = definePlugin({
    async onRequest(req, ctx) {
      const body = parseRequestBody(req);
      if (!body) {
        return { action: "pass" };
      }
      const webSearchTool = findWebSearchTool(body);
      if (!webSearchTool) {
        return { action: "pass" };
      }
      const cfg = normalizeConfig(ctx.config);
      const query = extractQuery(body);
      const allowedDomains = extractDomainList(webSearchTool.allowed_domains);
      const blockedDomains = extractDomainList(webSearchTool.blocked_domains);
      const stream = body.stream !== false;
      const model = typeof body.model === "string" && body.model.trim().length > 0 ? body.model.trim() : cfg.geminiModel;
      const prompt = buildSearchPrompt(query, allowedDomains, blockedDomains);
      const geminiPayload = {
        contents: [{ parts: [{ text: prompt }] }],
        tools: [{ google_search: {} }]
      };
      if (cfg.disableThinking) {
        geminiPayload.generationConfig = {
          thinkingConfig: { thinkingBudget: 0 }
        };
      }
      const geminiPath = "/v1beta/models/" + encodeURIComponent(cfg.geminiModel) + ":generateContent";
      const searchHeaders = buildGeminiAuthHeaders(req.headers);
      const serializedPayload = JSON.stringify(geminiPayload);
      let geminiJson = null;
      let lastErrorStatus = 502;
      let lastErrorMessage = "Gemini web search failed";
      for (let attempt = 0; attempt <= cfg.maxSearchRetries; attempt++) {
        ctx.state.report({
          phase: "plugin",
          attempt: attempt + 1,
          retries: attempt,
          clearRetryIn: true,
          reason: "websearch_gemini",
          message: "正在通过 Gemini (" + cfg.geminiModel + ") 执行联网搜索…"
        });
        let res;
        try {
          res = await ctx.http.fetch({
            path: geminiPath,
            method: "POST",
            useSiteBaseUrl: true,
            useSiteAuth: true,
            useSiteProxy: true,
            headers: searchHeaders,
            body: serializedPayload,
            timeoutMs: cfg.searchTimeoutMs
          });
        } catch (err) {
          const msg = err instanceof Error ? err.message : String(err);
          ctx.log.error("Gemini websearch fetch threw an error", {
            attempt: attempt + 1,
            error: msg
          });
          return buildAnthropicErrorResponse(
            502,
            "AnyRouter WebSearch sub-request error: " + msg
          );
        }
        if (res.ok) {
          try {
            const parsed = JSON.parse(res.bodyText);
            if (isRecord(parsed)) {
              geminiJson = parsed;
              break;
            }
            lastErrorStatus = 502;
            lastErrorMessage = "Gemini web search returned non-object JSON payload";
          } catch {
            lastErrorStatus = 502;
            lastErrorMessage = "Gemini web search returned invalid JSON";
          }
          break;
        }
        lastErrorStatus = res.status > 0 ? res.status : 502;
        lastErrorMessage = extractUpstreamErrorMessage(res);
        if (isCancellationError(res)) {
          return buildAnthropicErrorResponse(502, lastErrorMessage);
        }
        const retryable = res.status === 0 || RETRYABLE_STATUSES.has(res.status);
        if (retryable && attempt < cfg.maxSearchRetries) {
          const retryAfterMs = ctx.protocols.parseRetryAfter(res.headers);
          const delayMs = clampInt(
            retryAfterMs !== null ? retryAfterMs : cfg.retryDelayMs,
            0,
            MAX_RETRY_WAIT_MS,
            cfg.retryDelayMs
          );
          const retryNumber = attempt + 1;
          ctx.state.report({
            phase: "retrying",
            attempt: retryNumber,
            retries: retryNumber,
            retryInMs: delayMs,
            reason: "websearch_gemini_retry",
            rateLimitKind: res.status === 429 ? ctx.protocols.classifyRateLimitKind(res.bodyText) : void 0,
            message: "搜索子请求重试 #" + retryNumber + "/" + cfg.maxSearchRetries + "…"
          });
          ctx.log.warn("Retrying Gemini websearch sub-request", {
            retry: retryNumber,
            maxSearchRetries: cfg.maxSearchRetries,
            status: res.status,
            delayMs
          });
          if (delayMs > 0) {
            await ctx.utils.sleep(delayMs);
          }
          continue;
        }
        break;
      }
      if (geminiJson === null) {
        ctx.log.error("Gemini websearch sub-request failed", {
          status: lastErrorStatus,
          message: lastErrorMessage
        });
        return buildAnthropicErrorResponse(
          lastErrorStatus,
          "AnyRouter WebSearch failed: " + lastErrorMessage
        );
      }
      const rawChunks = ctx.protocols.gemini.extractGroundingChunks(geminiJson);
      const summaryText = ctx.protocols.gemini.extractText(geminiJson);
      let redirectMap = /* @__PURE__ */ new Map();
      if (cfg.resolveRedirects && rawChunks.length > 0) {
        const uris = rawChunks.map((c) => c.uri);
        redirectMap = await resolveRedirectMap(
          uris,
          cfg.maxRedirectConcurrency,
          cfg.redirectTimeoutMs,
          ctx
        );
      }
      const seenUrls = /* @__PURE__ */ new Set();
      const results = [];
      for (let i = 0; i < rawChunks.length; i++) {
        const chunk = rawChunks[i];
        const finalUrl = redirectMap.get(chunk.uri) ?? chunk.uri;
        if (!finalUrl || seenUrls.has(finalUrl)) {
          continue;
        }
        if (!domainAllowed(finalUrl, allowedDomains, blockedDomains)) {
          continue;
        }
        seenUrls.add(finalUrl);
        results.push({
          url: finalUrl,
          title: chunk.title || finalUrl,
          encrypted_content: "",
          page_age: null
        });
      }
      ctx.metrics.inc("websearch_revived_total", 1);
      const toolUseId = "srvtoolu_" + ctx.utils.uuid().replace(/-/g, "").slice(0, 24);
      if (stream) {
        const events = ctx.protocols.anthropic.sse.buildWebSearchEvents({
          model,
          query,
          toolUseId,
          results,
          summaryText
        });
        return {
          action: "respond",
          status: 200,
          headers: { "content-type": "text/event-stream; charset=utf-8" },
          sseEvents: events
        };
      }
      const payload = ctx.protocols.anthropic.sse.buildWebSearchJson({
        model,
        query,
        toolUseId,
        results,
        summaryText
      });
      return {
        action: "respond",
        status: 200,
        headers: { "content-type": "application/json; charset=utf-8" },
        body: JSON.stringify(payload)
      };
    }
  });
  return __toCommonJS(index_exports);
})();
if (typeof __fireflyPlugin !== 'undefined' && __fireflyPlugin && __fireflyPlugin.default) { globalThis.__fireflyPlugin = __fireflyPlugin.default; } else if (typeof __fireflyPlugin !== 'undefined') { globalThis.__fireflyPlugin = __fireflyPlugin; }
