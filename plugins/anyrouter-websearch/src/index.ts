import {
  definePlugin,
  type AnthropicWebSearchResultInput,
  type HostContext,
  type HttpFetchResponse,
  type RequestHookInput,
  type RequestHookResult,
} from "@firefly/plugin-sdk";

interface AnyRouterWebSearchConfig {
  geminiModel?: string;
  disableThinking?: boolean;
  resolveRedirects?: boolean;
  redirectTimeoutMs?: number;
  maxRedirectConcurrency?: number;
  maxSearchRetries?: number;
  retryDelayMs?: number;
  searchTimeoutMs?: number;
}

interface NormalizedConfig {
  geminiModel: string;
  disableThinking: boolean;
  resolveRedirects: boolean;
  redirectTimeoutMs: number;
  maxRedirectConcurrency: number;
  maxSearchRetries: number;
  retryDelayMs: number;
  searchTimeoutMs: number;
}

const DEFAULT_CONFIG: NormalizedConfig = {
  geminiModel: "gemini-4-neon",
  disableThinking: true,
  resolveRedirects: true,
  redirectTimeoutMs: 3000,
  maxRedirectConcurrency: 6,
  maxSearchRetries: 3,
  retryDelayMs: 2000,
  searchTimeoutMs: 60000,
};

const RETRYABLE_STATUSES = new Set([429, 502, 503, 504]);
const MAX_RETRY_WAIT_MS = 60_000;
const CLAUDE_SEARCH_PREFIX_RE = /^perform\s+a\s+web\s+search\s+for\s+the\s+query:\s*/i;

function isRecord(value: unknown): value is Record<string, unknown> {
  return value !== null && typeof value === "object" && !Array.isArray(value);
}

function clampInt(
  value: unknown,
  min: number,
  max: number,
  fallback: number,
): number {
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

function normalizeConfig(raw: AnyRouterWebSearchConfig | undefined): NormalizedConfig {
  const cfg = raw ?? {};
  const model =
    typeof cfg.geminiModel === "string" && cfg.geminiModel.trim().length > 0
      ? cfg.geminiModel.trim()
      : DEFAULT_CONFIG.geminiModel;

  return {
    geminiModel: model,
    disableThinking:
      typeof cfg.disableThinking === "boolean"
        ? cfg.disableThinking
        : DEFAULT_CONFIG.disableThinking,
    resolveRedirects:
      typeof cfg.resolveRedirects === "boolean"
        ? cfg.resolveRedirects
        : DEFAULT_CONFIG.resolveRedirects,
    redirectTimeoutMs: clampInt(
      cfg.redirectTimeoutMs,
      500,
      15000,
      DEFAULT_CONFIG.redirectTimeoutMs,
    ),
    maxRedirectConcurrency: clampInt(
      cfg.maxRedirectConcurrency,
      1,
      16,
      DEFAULT_CONFIG.maxRedirectConcurrency,
    ),
    maxSearchRetries: clampInt(
      cfg.maxSearchRetries,
      0,
      10,
      DEFAULT_CONFIG.maxSearchRetries,
    ),
    retryDelayMs: clampInt(
      cfg.retryDelayMs,
      0,
      30000,
      DEFAULT_CONFIG.retryDelayMs,
    ),
    searchTimeoutMs: clampInt(
      cfg.searchTimeoutMs,
      5000,
      120000,
      DEFAULT_CONFIG.searchTimeoutMs,
    ),
  };
}

function parseRequestBody(req: RequestHookInput): Record<string, unknown> | null {
  if (isRecord(req.bodyJson)) {
    return req.bodyJson;
  }
  if (!req.bodyIsCompressed && typeof req.bodyText === "string") {
    const trimmed = req.bodyText.trim();
    if (trimmed.startsWith("{")) {
      try {
        const parsed: unknown = JSON.parse(trimmed);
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

function findWebSearchTool(
  body: Record<string, unknown>,
): Record<string, unknown> | null {
  const tools = body.tools;
  if (!Array.isArray(tools) || tools.length === 0) {
    return null;
  }
  for (let i = 0; i < tools.length; i++) {
    const tool = tools[i];
    if (
      isRecord(tool) &&
      typeof tool.type === "string" &&
      tool.type.startsWith("web_search_")
    ) {
      return tool;
    }
  }
  return null;
}

function extractMessageText(content: unknown): string {
  if (typeof content === "string") {
    return content;
  }
  if (!Array.isArray(content)) {
    return "";
  }
  const parts: string[] = [];
  for (let i = 0; i < content.length; i++) {
    const block = content[i];
    if (
      isRecord(block) &&
      block.type === "text" &&
      typeof block.text === "string" &&
      block.text.length > 0
    ) {
      parts.push(block.text);
    }
  }
  return parts.join("\n");
}

function extractQuery(body: Record<string, unknown>): string {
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

function normalizeDomainPattern(raw: unknown): string | null {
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

function extractDomainList(raw: unknown): string[] {
  if (!Array.isArray(raw)) {
    return [];
  }
  const seen = new Set<string>();
  const out: string[] = [];
  for (let i = 0; i < raw.length; i++) {
    const normalized = normalizeDomainPattern(raw[i]);
    if (normalized && !seen.has(normalized)) {
      seen.add(normalized);
      out.push(normalized);
    }
  }
  return out;
}

function extractHostname(rawUrl: string): string | null {
  const match =
    /^https?:\/\/([^/?#:@]+(?::[^/?#@]*)?@)?(\[[^\]]+\]|[^/?#:]+)/i.exec(
      rawUrl.trim(),
    );
  if (!match || !match[2]) {
    return null;
  }
  return match[2].toLowerCase().replace(/\.+$/, "");
}

function extractOrigin(rawUrl: string): string | null {
  const match = /^(https?:\/\/(?:\[[^\]]+\]|[^/?#]+))/i.exec(rawUrl.trim());
  return match && match[1] ? match[1] : null;
}

function matchesDomain(host: string, pattern: string): boolean {
  return host === pattern || host.endsWith("." + pattern);
}

function domainAllowed(
  url: string,
  allowedDomains: string[],
  blockedDomains: string[],
): boolean {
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

function buildSearchPrompt(
  query: string,
  allowedDomains: string[],
  blockedDomains: string[],
): string {
  const lines: string[] = [];
  const searchTerms: string[] = [];
  if (query.length > 0) {
    searchTerms.push(query);
  }
  if (allowedDomains.length > 0) {
    const siteExpr = allowedDomains.map((d) => "site:" + d).join(" OR ");
    searchTerms.push(
      allowedDomains.length > 1 ? "(" + siteExpr + ")" : siteExpr,
    );
  }
  if (blockedDomains.length > 0) {
    searchTerms.push(blockedDomains.map((d) => "-site:" + d).join(" "));
  }

  lines.push(
    "Search the web using Google Search and provide a concise, accurate, factual summary with relevant details and sources.",
  );
  lines.push("Query: " + searchTerms.join(" ").trim());

  if (allowedDomains.length > 0) {
    lines.push(
      "Restrict results to these domains only: " + allowedDomains.join(", "),
    );
  }
  if (blockedDomains.length > 0) {
    lines.push(
      "Exclude results from these domains: " + blockedDomains.join(", "),
    );
  }

  return lines.join("\n");
}

function buildGeminiAuthHeaders(
  reqHeaders: Record<string, string>,
): Record<string, string> {
  const headers: Record<string, string> = {
    "content-type": "application/json",
  };

  const xApiKey = (reqHeaders["x-api-key"] ?? "").trim();
  const authorization = (reqHeaders["authorization"] ?? "").trim();

  if (xApiKey.length > 0) {
    headers["x-goog-api-key"] = xApiKey;
    headers["authorization"] =
      authorization.length > 0 ? authorization : "Bearer " + xApiKey;
  } else if (authorization.length > 0) {
    headers["authorization"] = authorization;
    const bearerMatch = /^bearer\s+(.+)$/i.exec(authorization);
    if (bearerMatch && bearerMatch[1] && bearerMatch[1].trim().length > 0) {
      headers["x-goog-api-key"] = bearerMatch[1].trim();
    }
  }

  return headers;
}

function isGroundingRedirectUrl(uri: string): boolean {
  const trimmed = uri.trim();
  return (
    trimmed.startsWith(
      "https://vertexaisearch.cloud.google.com/grounding-api-redirect/",
    ) || trimmed.includes("/grounding-api-redirect/")
  );
}

function resolveLocationHeader(baseUrl: string, location: string): string {
  const trimmed = location.trim();
  if (!trimmed) {
    return baseUrl;
  }
  if (/^https?:\/\//i.test(trimmed)) {
    return trimmed;
  }
  if (trimmed.startsWith("//")) {
    const scheme = baseUrl.toLowerCase().startsWith("http://")
      ? "http:"
      : "https:";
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

async function resolveSingleRedirect(
  uri: string,
  timeoutMs: number,
  ctx: HostContext<AnyRouterWebSearchConfig>,
): Promise<string> {
  try {
    let res = await ctx.http.fetch({
      url: uri,
      method: "HEAD",
      useSiteBaseUrl: false,
      useSiteAuth: false,
      useSiteProxy: true,
      followRedirects: false,
      timeoutMs,
    });

    if (res.status === 405) {
      res = await ctx.http.fetch({
        url: uri,
        method: "GET",
        useSiteBaseUrl: false,
        useSiteAuth: false,
        useSiteProxy: true,
        followRedirects: false,
        timeoutMs,
      });
    }

    if (res.status >= 300 && res.status < 400) {
      const location = res.headers["location"];
      if (typeof location === "string" && location.trim().length > 0) {
        return resolveLocationHeader(uri, location);
      }
    }
  } catch {
    // Gracefully fall back to the original grounding redirect URI.
  }
  return uri;
}

async function resolveRedirectMap(
  uris: string[],
  concurrency: number,
  timeoutMs: number,
  ctx: HostContext<AnyRouterWebSearchConfig>,
): Promise<Map<string, string>> {
  const resolved = new Map<string, string>();
  const uniqueRedirects: string[] = [];
  const seen = new Set<string>();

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
  const workers: Promise<void>[] = [];

  for (let w = 0; w < workerCount; w++) {
    workers.push(
      (async () => {
        while (nextIndex < uniqueRedirects.length) {
          const current = uniqueRedirects[nextIndex];
          nextIndex++;
          const target = await resolveSingleRedirect(current, timeoutMs, ctx);
          resolved.set(current, target);
        }
      })(),
    );
  }

  await Promise.all(workers);
  return resolved;
}

function isCancellationError(res: HttpFetchResponse): boolean {
  return (
    res.status === 0 &&
    typeof res.error === "string" &&
    res.error.toLowerCase().includes("cancel")
  );
}

function extractUpstreamErrorMessage(res: HttpFetchResponse): string {
  if (typeof res.error === "string" && res.error.trim().length > 0) {
    return res.error.trim();
  }
  const body = (res.bodyText ?? "").trim();
  if (body.startsWith("{")) {
    try {
      const parsed: unknown = JSON.parse(body);
      if (isRecord(parsed)) {
        if (isRecord(parsed.error) && typeof parsed.error.message === "string") {
          return parsed.error.message;
        }
        if (typeof parsed.message === "string") {
          return parsed.message;
        }
      }
    } catch {
      // Ignore parse errors and fall back to truncated text.
    }
  }
  if (body.length > 0) {
    return body.slice(0, 300);
  }
  return "Gemini web search sub-request failed (HTTP " + res.status + ")";
}

function anthropicErrorTypeForStatus(status: number): string {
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

function buildAnthropicErrorResponse(
  status: number,
  message: string,
): RequestHookResult {
  const safeStatus = status >= 400 && status <= 599 ? status : 502;
  return {
    action: "respond",
    status: safeStatus,
    headers: { "content-type": "application/json; charset=utf-8" },
    body: JSON.stringify({
      type: "error",
      error: {
        type: anthropicErrorTypeForStatus(safeStatus),
        message,
      },
    }),
  };
}

export default definePlugin<AnyRouterWebSearchConfig>({
  async onRequest(
    req: RequestHookInput,
    ctx: HostContext<AnyRouterWebSearchConfig>,
  ): Promise<RequestHookResult> {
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
    const model =
      typeof body.model === "string" && body.model.trim().length > 0
        ? body.model.trim()
        : cfg.geminiModel;

    const prompt = buildSearchPrompt(query, allowedDomains, blockedDomains);
    const geminiPayload: Record<string, unknown> = {
      contents: [{ parts: [{ text: prompt }] }],
      tools: [{ google_search: {} }],
    };
    if (cfg.disableThinking) {
      geminiPayload.generationConfig = {
        thinkingConfig: { thinkingBudget: 0 },
      };
    }

    const geminiPath =
      "/v1beta/models/" + encodeURIComponent(cfg.geminiModel) + ":generateContent";
    const searchHeaders = buildGeminiAuthHeaders(req.headers);
    const serializedPayload = JSON.stringify(geminiPayload);

    let geminiJson: unknown = null;
    let lastErrorStatus = 502;
    let lastErrorMessage = "Gemini web search failed";

    for (let attempt = 0; attempt <= cfg.maxSearchRetries; attempt++) {
      ctx.state.report({
        phase: "plugin",
        attempt: attempt + 1,
        retries: attempt,
        clearRetryIn: true,
        reason: "websearch_gemini",
        message: "正在通过 Gemini (" + cfg.geminiModel + ") 执行联网搜索…",
      });

      let res: HttpFetchResponse;
      try {
        res = await ctx.http.fetch({
          path: geminiPath,
          method: "POST",
          useSiteBaseUrl: true,
          useSiteAuth: true,
          useSiteProxy: true,
          headers: searchHeaders,
          body: serializedPayload,
          timeoutMs: cfg.searchTimeoutMs,
        });
      } catch (err) {
        const msg = err instanceof Error ? err.message : String(err);
        ctx.log.error("Gemini websearch fetch threw an error", {
          attempt: attempt + 1,
          error: msg,
        });
        return buildAnthropicErrorResponse(
          502,
          "AnyRouter WebSearch sub-request error: " + msg,
        );
      }

      if (res.ok) {
        try {
          const parsed: unknown = JSON.parse(res.bodyText);
          if (isRecord(parsed)) {
            geminiJson = parsed;
            break;
          }
          lastErrorStatus = 502;
          lastErrorMessage =
            "Gemini web search returned non-object JSON payload";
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
          cfg.retryDelayMs,
        );
        const retryNumber = attempt + 1;

        ctx.state.report({
          phase: "retrying",
          attempt: retryNumber,
          retries: retryNumber,
          retryInMs: delayMs,
          reason: "websearch_gemini_retry",
          rateLimitKind:
            res.status === 429
              ? ctx.protocols.classifyRateLimitKind(res.bodyText)
              : undefined,
          message:
            "搜索子请求重试 #" +
            retryNumber +
            "/" +
            cfg.maxSearchRetries +
            "…",
        });

        ctx.log.warn("Retrying Gemini websearch sub-request", {
          retry: retryNumber,
          maxSearchRetries: cfg.maxSearchRetries,
          status: res.status,
          delayMs,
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
        message: lastErrorMessage,
      });
      return buildAnthropicErrorResponse(
        lastErrorStatus,
        "AnyRouter WebSearch failed: " + lastErrorMessage,
      );
    }

    const rawChunks = ctx.protocols.gemini.extractGroundingChunks(geminiJson);
    const summaryText = ctx.protocols.gemini.extractText(geminiJson);

    let redirectMap = new Map<string, string>();
    if (cfg.resolveRedirects && rawChunks.length > 0) {
      const uris = rawChunks.map((c) => c.uri);
      redirectMap = await resolveRedirectMap(
        uris,
        cfg.maxRedirectConcurrency,
        cfg.redirectTimeoutMs,
        ctx,
      );
    }

    const seenUrls = new Set<string>();
    const results: AnthropicWebSearchResultInput[] = [];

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
        page_age: null,
      });
    }

    ctx.metrics.inc("websearch_revived_total", 1);

    const toolUseId =
      "srvtoolu_" + ctx.utils.uuid().replace(/-/g, "").slice(0, 24);

    if (stream) {
      const events = ctx.protocols.anthropic.sse.buildWebSearchEvents({
        model,
        query,
        toolUseId,
        results,
        summaryText,
      });
      return {
        action: "respond",
        status: 200,
        headers: { "content-type": "text/event-stream; charset=utf-8" },
        sseEvents: events,
      };
    }

    const payload = ctx.protocols.anthropic.sse.buildWebSearchJson({
      model,
      query,
      toolUseId,
      results,
      summaryText,
    });
    return {
      action: "respond",
      status: 200,
      headers: { "content-type": "application/json; charset=utf-8" },
      body: JSON.stringify(payload),
    };
  },
});
