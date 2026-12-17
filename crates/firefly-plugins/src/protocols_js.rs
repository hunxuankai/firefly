//! Embedded JavaScript protocol helpers and plugin bootstrap evaluated once per QuickJS plugin context.

/// JavaScript bootstrap evaluated once inside every freshly created per-plugin QuickJS context.
///
/// Attaches non-writable, non-configurable bindings:
/// - `globalThis.definePlugin`
/// - `globalThis.__fireflyLoadPlugin` (supports IIFE `globalThis.__fireflyPlugin`, CommonJS `module.exports`, and `export default`)
/// - `globalThis.__fireflyInvokeHook` (constructs the per-invocation sandboxed `ctx` with deep-frozen `protocols` helpers and invokes the hook)
pub const PROTOCOLS_JS_BOOTSTRAP: &str = r#"
(function () {
  "use strict";

  function definePlugin(plugin) {
    return plugin;
  }

  function deepFreeze(obj) {
    if (!obj || (typeof obj !== "object" && typeof obj !== "function")) {
      return obj;
    }
    if (Object.isFrozen(obj)) {
      return obj;
    }
    Object.freeze(obj);
    if (typeof obj === "function") {
      return obj;
    }
    var keys = Object.getOwnPropertyNames(obj);
    for (var i = 0; i < keys.length; i++) {
      var val = obj[keys[i]];
      if (val && (typeof val === "object" || typeof val === "function")) {
        deepFreeze(val);
      }
    }
    return obj;
  }

  Object.defineProperty(globalThis, "definePlugin", {
    value: definePlugin,
    writable: false,
    configurable: false,
    enumerable: true
  });

  function randomId(prefix) {
    var s = Math.random().toString(36).slice(2, 14) + Math.random().toString(36).slice(2, 6);
    return prefix + "_" + s;
  }

  function normalizeWebSearchResults(results) {
    if (!Array.isArray(results)) {
      return [];
    }
    var out = [];
    for (var i = 0; i < results.length; i++) {
      var item = results[i];
      if (!item || typeof item !== "object") {
        continue;
      }
      var url = typeof item.url === "string" ? item.url : (typeof item.uri === "string" ? item.uri : "");
      var title = typeof item.title === "string" && item.title.length > 0 ? item.title : url;
      var entry = {
        type: "web_search_result",
        url: url,
        title: title,
        encrypted_content: typeof item.encrypted_content === "string" ? item.encrypted_content : ""
      };
      if (item.page_age !== undefined) {
        entry.page_age = item.page_age;
      }
      out.push(entry);
    }
    return out;
  }

  function estimateTokens(text) {
    if (typeof text !== "string" || text.length === 0) {
      return 1;
    }
    return Math.max(1, Math.ceil(text.length / 4));
  }

  function buildWebSearchEvents(opts) {
    var o = opts && typeof opts === "object" ? opts : {};
    var model = typeof o.model === "string" && o.model.length > 0 ? o.model : "claude-sonnet-4-20250514";
    var query = typeof o.query === "string" ? o.query : "";
    var toolUseId = typeof o.toolUseId === "string" && o.toolUseId.length > 0 ? o.toolUseId : randomId("srvtoolu");
    var results = normalizeWebSearchResults(o.results);
    var summaryText = typeof o.summaryText === "string" ? o.summaryText : "";
    var stopReason = typeof o.stopReason === "string" && o.stopReason.length > 0 ? o.stopReason : "end_turn";
    var msgId = randomId("msg");
    var outputTokens = estimateTokens(summaryText);

    return [
      {
        event: "message_start",
        data: JSON.stringify({
          type: "message_start",
          message: {
            id: msgId,
            type: "message",
            role: "assistant",
            content: [],
            model: model,
            stop_reason: null,
            stop_sequence: null,
            usage: {
              input_tokens: 0,
              output_tokens: 0,
              server_tool_use: { web_search_requests: 1 }
            }
          }
        })
      },
      {
        event: "content_block_start",
        data: JSON.stringify({
          type: "content_block_start",
          index: 0,
          content_block: {
            type: "server_tool_use",
            id: toolUseId,
            name: "web_search",
            input: {}
          }
        })
      },
      {
        event: "content_block_delta",
        data: JSON.stringify({
          type: "content_block_delta",
          index: 0,
          delta: {
            type: "input_json_delta",
            partial_json: JSON.stringify({ query: query })
          }
        })
      },
      {
        event: "content_block_stop",
        data: JSON.stringify({
          type: "content_block_stop",
          index: 0
        })
      },
      {
        event: "content_block_start",
        data: JSON.stringify({
          type: "content_block_start",
          index: 1,
          content_block: {
            type: "web_search_tool_result",
            tool_use_id: toolUseId,
            content: results
          }
        })
      },
      {
        event: "content_block_stop",
        data: JSON.stringify({
          type: "content_block_stop",
          index: 1
        })
      },
      {
        event: "content_block_start",
        data: JSON.stringify({
          type: "content_block_start",
          index: 2,
          content_block: {
            type: "text",
            text: ""
          }
        })
      },
      {
        event: "content_block_delta",
        data: JSON.stringify({
          type: "content_block_delta",
          index: 2,
          delta: {
            type: "text_delta",
            text: summaryText
          }
        })
      },
      {
        event: "content_block_stop",
        data: JSON.stringify({
          type: "content_block_stop",
          index: 2
        })
      },
      {
        event: "message_delta",
        data: JSON.stringify({
          type: "message_delta",
          delta: {
            stop_reason: stopReason,
            stop_sequence: null
          },
          usage: {
            output_tokens: outputTokens
          }
        })
      },
      {
        event: "message_stop",
        data: JSON.stringify({
          type: "message_stop"
        })
      }
    ];
  }

  function buildWebSearchJson(opts) {
    var o = opts && typeof opts === "object" ? opts : {};
    var model = typeof o.model === "string" && o.model.length > 0 ? o.model : "claude-sonnet-4-20250514";
    var query = typeof o.query === "string" ? o.query : "";
    var toolUseId = typeof o.toolUseId === "string" && o.toolUseId.length > 0 ? o.toolUseId : randomId("srvtoolu");
    var results = normalizeWebSearchResults(o.results);
    var summaryText = typeof o.summaryText === "string" ? o.summaryText : "";
    var stopReason = typeof o.stopReason === "string" && o.stopReason.length > 0 ? o.stopReason : "end_turn";

    return {
      id: randomId("msg"),
      type: "message",
      role: "assistant",
      model: model,
      content: [
        {
          type: "server_tool_use",
          id: toolUseId,
          name: "web_search",
          input: { query: query }
        },
        {
          type: "web_search_tool_result",
          tool_use_id: toolUseId,
          content: results
        },
        {
          type: "text",
          text: summaryText
        }
      ],
      stop_reason: stopReason,
      stop_sequence: null,
      usage: {
        input_tokens: 0,
        output_tokens: estimateTokens(summaryText),
        server_tool_use: { web_search_requests: 1 }
      }
    };
  }

  function sanitizeErrorObject(err) {
    if (!err || typeof err !== "object") {
      return {
        code: "upstream_error",
        message: typeof err === "string" ? err : "Upstream request failed"
      };
    }
    var copy = Object.assign({}, err);
    if (typeof copy.code === "number") {
      copy.code = String(copy.code);
    } else if (copy.code === undefined || copy.code === null || copy.code === "") {
      if (typeof copy.status === "number") {
        copy.code = String(copy.status);
      } else {
        copy.code = "upstream_error";
      }
    }
    if (typeof copy.message !== "string") {
      copy.message = copy.message !== undefined && copy.message !== null ? String(copy.message) : "Upstream request failed";
    }
    if (copy.detail && typeof copy.detail === "object") {
      var detailCopy = Object.assign({}, copy.detail);
      if (detailCopy.type === "error") {
        delete detailCopy.type;
      }
      copy.detail = detailCopy;
    }
    return copy;
  }

  function failedSseEvent(error, upstreamResponse) {
    var base = upstreamResponse && typeof upstreamResponse === "object"
      ? Object.assign({}, upstreamResponse)
      : {};
    if (!base.id) {
      base.id = randomId("resp");
    }
    if (!base.object) {
      base.object = "response";
    }
    base.status = "failed";
    base.error = sanitizeErrorObject(error || base.error);
    if (base.detail && typeof base.detail === "object" && base.detail.type === "error") {
      base.detail = Object.assign({}, base.detail);
      delete base.detail.type;
    }
    return {
      event: "response.failed",
      data: JSON.stringify({
        type: "response.failed",
        response: base
      })
    };
  }

  function terminalResponseEvent(payload) {
    if (!payload || typeof payload !== "object") {
      return null;
    }
    var status = payload.status;
    if (status !== "completed" && status !== "failed" && status !== "incomplete") {
      return null;
    }
    var copy = Object.assign({}, payload);
    if (copy.error && typeof copy.error === "object") {
      copy.error = sanitizeErrorObject(copy.error);
    }
    var eventName = "response." + status;
    return {
      event: eventName,
      data: JSON.stringify({
        type: eventName,
        response: copy
      })
    };
  }

  function normalizeErrorBody(text) {
    if (typeof text !== "string" || text.trim().length === 0) {
      return text;
    }
    try {
      var parsed = JSON.parse(text);
      if (!parsed || typeof parsed !== "object") {
        return text;
      }
      var changed = false;
      if (typeof parsed.code === "number") {
        parsed.code = String(parsed.code);
        changed = true;
      }
      if (parsed.error && typeof parsed.error === "object") {
        if (typeof parsed.error.code === "number") {
          parsed.error.code = String(parsed.error.code);
          changed = true;
        }
        if (parsed.error.detail && typeof parsed.error.detail === "object" && parsed.error.detail.type === "error") {
          delete parsed.error.detail.type;
          changed = true;
        }
      }
      if (parsed.detail && typeof parsed.detail === "object" && parsed.detail.type === "error") {
        delete parsed.detail.type;
        changed = true;
      }
      return changed ? JSON.stringify(parsed) : text;
    } catch (_) {
      return text;
    }
  }

  function extractGroundingChunks(payload) {
    if (!payload || typeof payload !== "object") {
      return [];
    }
    var candidates = payload.candidates;
    if (!Array.isArray(candidates) || candidates.length === 0) {
      return [];
    }
    var first = candidates[0];
    var gm = first && first.groundingMetadata;
    var chunks = gm && gm.groundingChunks;
    if (!Array.isArray(chunks)) {
      return [];
    }
    var out = [];
    for (var i = 0; i < chunks.length; i++) {
      var c = chunks[i];
      if (!c || typeof c !== "object") {
        continue;
      }
      var src = c.web && typeof c.web === "object" ? c.web : c;
      var uri = typeof src.uri === "string" ? src.uri : (typeof src.url === "string" ? src.url : "");
      if (!uri) {
        continue;
      }
      var title = typeof src.title === "string" && src.title.length > 0 ? src.title : uri;
      out.push({ title: title, uri: uri });
    }
    return out;
  }

  function extractText(payload) {
    if (!payload || typeof payload !== "object") {
      return "";
    }
    var candidates = payload.candidates;
    if (!Array.isArray(candidates) || candidates.length === 0) {
      return "";
    }
    var content = candidates[0] && candidates[0].content;
    var parts = content && content.parts;
    if (!Array.isArray(parts)) {
      return "";
    }
    var texts = [];
    for (var i = 0; i < parts.length; i++) {
      if (parts[i] && typeof parts[i].text === "string") {
        texts.push(parts[i].text);
      }
    }
    return texts.join("");
  }

  function parseRetryAfter(headers) {
    if (!headers || typeof headers !== "object") {
      return null;
    }
    var raw = null;
    var keys = Object.keys(headers);
    for (var i = 0; i < keys.length; i++) {
      var k = keys[i].toLowerCase();
      if (k === "retry-after") {
        raw = headers[keys[i]];
        break;
      }
    }
    if (raw === null || raw === undefined) {
      return null;
    }
    var str = String(raw).trim();
    if (!str) {
      return null;
    }
    var numeric = Number(str);
    if (isFinite(numeric) && numeric >= 0) {
      return Math.round(numeric * 1000);
    }
    var parsedDate = Date.parse(str);
    if (isFinite(parsedDate)) {
      return Math.max(0, parsedDate - Date.now());
    }
    return null;
  }

  function classifyRateLimitKind(payloadOrText) {
    var text = "";
    var param = "";
    if (typeof payloadOrText === "string") {
      text = payloadOrText;
      var trimmed = text.trim();
      if (trimmed.charAt(0) === "{") {
        try {
          var parsedObj = JSON.parse(trimmed);
          if (parsedObj && typeof parsedObj === "object") {
            if (typeof parsedObj.param === "string") {
              param = parsedObj.param.toLowerCase();
            } else if (
              parsedObj.error &&
              typeof parsedObj.error === "object" &&
              typeof parsedObj.error.param === "string"
            ) {
              param = parsedObj.error.param.toLowerCase();
            }
          }
        } catch (_) {}
      }
    } else if (payloadOrText && typeof payloadOrText === "object") {
      if (typeof payloadOrText.param === "string") {
        param = payloadOrText.param.toLowerCase();
      } else if (
        payloadOrText.error &&
        typeof payloadOrText.error === "object" &&
        typeof payloadOrText.error.param === "string"
      ) {
        param = payloadOrText.error.param.toLowerCase();
      }
      try {
        text = JSON.stringify(payloadOrText);
      } catch (_) {
        text = String(payloadOrText);
      }
    }
    var lower = text.toLowerCase();
    if (!lower && !param) {
      return "unknown";
    }
    if (
      lower.indexOf("insufficient_quota") !== -1 ||
      lower.indexOf("exceeded your current quota") !== -1 ||
      lower.indexOf("quota") !== -1 ||
      lower.indexOf("billing") !== -1 ||
      lower.indexOf("credit") !== -1 ||
      lower.indexOf("balance") !== -1 ||
      lower.indexOf("usage_limit") !== -1 ||
      lower.indexOf("usage limit") !== -1 ||
      lower.indexOf("hard limit") !== -1
    ) {
      return "quota";
    }
    if (
      lower.indexOf("concurrency") !== -1 ||
      lower.indexOf("concurrent") !== -1 ||
      lower.indexOf("in-flight") !== -1 ||
      lower.indexOf("too many active") !== -1 ||
      lower.indexOf("simultaneous") !== -1 ||
      lower.indexOf("parallel") !== -1
    ) {
      return "concurrency";
    }
    if (
      param === "tokens" ||
      lower.indexOf("token rate limit") !== -1 ||
      lower.indexOf("tokens per min") !== -1 ||
      lower.indexOf("tokens per sec") !== -1 ||
      lower.indexOf("tokens per day") !== -1 ||
      lower.indexOf("tokens_per") !== -1 ||
      lower.indexOf("token_limit") !== -1 ||
      lower.indexOf("input_tokens") !== -1 ||
      lower.indexOf("output_tokens") !== -1 ||
      /\btpm\b/.test(lower) ||
      /\btpd\b/.test(lower)
    ) {
      return "tokens";
    }
    if (
      lower.indexOf("requests per min") !== -1 ||
      lower.indexOf("requests per sec") !== -1 ||
      lower.indexOf("requests per day") !== -1 ||
      lower.indexOf("requests_per") !== -1 ||
      lower.indexOf("request_limit") !== -1 ||
      lower.indexOf("too many requests") !== -1 ||
      lower.indexOf("rate_limit") !== -1 ||
      lower.indexOf("rate limit") !== -1 ||
      /\brpm\b/.test(lower) ||
      /\brpd\b/.test(lower)
    ) {
      return "requests";
    }
    return "unknown";
  }

  var protocols = deepFreeze({
    anthropic: {
      sse: {
        buildWebSearchEvents: buildWebSearchEvents,
        buildWebSearchJson: buildWebSearchJson
      }
    },
    openai: {
      responses: {
        failedSseEvent: failedSseEvent,
        terminalResponseEvent: terminalResponseEvent,
        normalizeErrorBody: normalizeErrorBody
      }
    },
    gemini: {
      extractGroundingChunks: extractGroundingChunks,
      extractText: extractText
    },
    parseRetryAfter: parseRetryAfter,
    classifyRateLimitKind: classifyRateLimitKind
  });

  var loadedPlugins = Object.create(null);

  function loadPlugin(pluginId, source) {
    delete globalThis.__fireflyPlugin;
    var initialExports = {};
    var module = { exports: initialExports };
    var exports = initialExports;
    var transformed = String(source).replace(/^\s*export\s+default\s+/m, "module.exports = ");
    var fn = new Function("module", "exports", "definePlugin", transformed);
    var returned = fn(module, exports, definePlugin);
    var plugin;
    if (globalThis.__fireflyPlugin !== undefined) {
      plugin = globalThis.__fireflyPlugin;
    } else if (module.exports !== initialExports) {
      plugin =
        module.exports &&
        typeof module.exports === "object" &&
        module.exports.default !== undefined
          ? module.exports.default
          : module.exports;
    } else if (exports && exports.default !== undefined) {
      plugin = exports.default;
    } else if (Object.keys(initialExports).length > 0) {
      plugin = initialExports;
    } else {
      plugin = returned;
    }
    delete globalThis.__fireflyPlugin;
    if (!plugin || typeof plugin !== "object" || Array.isArray(plugin)) {
      throw new Error("Plugin '" + pluginId + "' did not export a valid plugin object");
    }
    loadedPlugins[pluginId] = plugin;
    return true;
  }

  var HOST_CAPABILITIES = Object.freeze([
    "http.fetch",
    "protocols.anthropic",
    "protocols.openai",
    "protocols.gemini",
    "state.report",
    "storage",
    "fs.readText",
    "log",
    "metrics",
    "utils"
  ]);

  async function invokeHook(
    pluginId,
    hookName,
    inputJson,
    metaJson,
    host
  ) {
    var plugin = loadedPlugins[pluginId];
    if (!plugin || typeof plugin[hookName] !== "function") {
      return null;
    }
    var input = JSON.parse(inputJson);
    var meta = JSON.parse(metaJson);

    var ctx = {
      apiVersion: "1.0",
      hasCapability: function (name) {
        return HOST_CAPABILITIES.indexOf(String(name)) !== -1;
      },
      config: meta.config || {},
      site: meta.site,
      request: meta.request,
      http: {
        fetch: async function (opts) {
          var raw = await host.httpFetch(JSON.stringify(opts || {}));
          return JSON.parse(raw);
        }
      },
      protocols: protocols,
      state: {
        report: function (patch) {
          host.stateReport(JSON.stringify(patch || {}));
        }
      },
      storage: {
        get: function (key) {
          return host.kvGet(String(key));
        },
        set: function (key, val) {
          var s = typeof val === "string" ? val : JSON.stringify(val);
          host.kvSet(String(key), s);
        },
        delete: function (key) {
          return host.kvDelete(String(key));
        }
      },
      fs: {
        readText: async function (path, opts) {
          return await host.fsReadText(String(path), JSON.stringify(opts || {}));
        }
      },
      log: {
        debug: function (msg, extra) {
          host.log("debug", String(msg), extra === undefined ? "" : JSON.stringify(extra));
        },
        info: function (msg, extra) {
          host.log("info", String(msg), extra === undefined ? "" : JSON.stringify(extra));
        },
        warn: function (msg, extra) {
          host.log("warn", String(msg), extra === undefined ? "" : JSON.stringify(extra));
        },
        error: function (msg, extra) {
          host.log("error", String(msg), extra === undefined ? "" : JSON.stringify(extra));
        }
      },
      metrics: {
        inc: function (name, delta) {
          host.metricsInc(String(name), Number.isFinite(delta) && delta >= 0 ? Math.floor(delta) : 1);
        }
      },
      utils: {
        uuid: function () {
          return host.uuid();
        },
        nowMs: function () {
          return host.nowMs();
        },
        sleep: async function (ms) {
          var n = Number(ms);
          if (!isFinite(n) || n <= 0) {
            return;
          }
          await host.sleep(n);
        },
        sanitizeText: function (text, maxLen) {
          if (typeof text !== "string") {
            return "";
          }
          var cleaned = text.replace(/[\x00-\x08\x0B\x0C\x0E-\x1F\x7F]/g, "").trim();
          if (typeof maxLen === "number" && maxLen > 0 && cleaned.length > maxLen) {
            return cleaned.slice(0, maxLen);
          }
          return cleaned;
        }
      }
    };

    var result = await plugin[hookName](input, ctx);
    if (result === undefined || result === null) {
      return null;
    }
    return JSON.stringify(result);
  }

  Object.defineProperty(globalThis, "__fireflyLoadPlugin", {
    value: loadPlugin,
    writable: false,
    configurable: false,
    enumerable: false
  });

  Object.defineProperty(globalThis, "__fireflyInvokeHook", {
    value: invokeHook,
    writable: false,
    configurable: false,
    enumerable: false
  });
})();
"#;
